//! HTCondor backend contract (#3008 job-farm-prototype): the exact
//! client CLI against fake `condor_submit/q/rm/status` tools (JSON
//! ClassAds, state beside the fake config), with the real wrapper
//! running the real profile between submit and completion. The live
//! pool is `rs/farmd/htcondor-demo.py`; this pins the mapping,
//! idempotency, quarantine, and refusals without one.

// Not on Windows: the HTCondor backend refuses on Windows, which speaks only the reference wire.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);

const FAKE: &str = r#"#!/usr/bin/env python3
import fcntl, json, os, pathlib, re, signal, sys
parent = os.getppid()
cfg = pathlib.Path(os.environ["CONDOR_CONFIG"]); state = cfg.parent / "fake.json"
d = json.loads(state.read_text()) if state.exists() else {"next": 41, "jobs": {}}
name = pathlib.Path(sys.argv[0]).name; args = sys.argv[1:]
def save(): state.write_text(json.dumps(d))
d.setdefault("calls", []).append({"name": name, "args": args})
# Attributes really filter, on both query tools: a typo or a dropped
# field in -attributes must fail a test here, not print verbatim.
def only_attrs(ads):
    assert "-json" in args and "-attributes" in args, args
    attrs = args[args.index("-attributes") + 1].split(",")
    return [{k: v for k, v in a.items() if k in attrs} for a in ads]
if name == "condor_status":
    save(); print(json.dumps(only_attrs(d.get("ads", []))))
elif name == "condor_submit":
    sub = pathlib.Path("job.sub").read_text()
    c = str(d["next"]); d["next"] += 1
    # Narrow recogniser of farmd's emitted retry shape (#3068): a
    # missing or unrecognised line fails the submit, never defaults.
    def one(pat):
        m = re.findall(pat, sub, re.M)
        assert len(m) == 1, (pat, sub)
        return int(m[0])
    assert "job_max_vacate_time = 300" in sub or "backfill" not in sub, sub
    assert "periodic_release" not in sub and "on_exit_remove" not in sub, sub
    jid = re.search(r'FarmdJobId = "([^"]+)"', sub).group(1)
    epoch = one(r"^\+FarmdEpoch = (\d+)$")
    mode = d.get("submit_mode")
    # The coordinator record as it stood when the tool ran, the spool
    # it was handed, and whether the transaction lock was free. A
    # nonblocking flock proves the lock claim without any timing
    # assertion, and the record is what makes a durable epoch a fact
    # here rather than something a later read could have written.
    spool = pathlib.Path(os.getcwd()); coord = spool.parent.parent
    rec_path = coord / "records" / f"{jid}.json"
    lock_free = False
    try:
        with open(coord / "transaction.lock", "a+") as lf:
            try:
                fcntl.flock(lf, fcntl.LOCK_EX | fcntl.LOCK_NB)
                lock_free = True; fcntl.flock(lf, fcntl.LOCK_UN)
            except BlockingIOError:
                pass
    except OSError:
        pass
    d.setdefault("submits", []).append(
        {"id": jid, "epoch": epoch, "mode": mode, "lock_free": lock_free,
         "record": json.loads(rec_path.read_text()) if rec_path.exists() else None,
         "spool": sorted(x.name for x in spool.iterdir())})
    if mode == "refuse":
        d["next"] -= 1; save()
        print("schedd refused the transaction", file=sys.stderr); sys.exit(1)
    if mode == "zero":
        d["next"] -= 1; save(); print("0.0 - 0.0"); sys.exit(0)
    if mode == "garble":
        # Nothing landed, but the answer names no job either: farmd
        # can't tell this from a transaction that did land.
        d["next"] -= 1; save(); print("submitted, probably"); sys.exit(0)
    d["jobs"][c] = {"id": jid, "epoch": epoch,
                    "status": 1, "starts": 0, "spool": os.getcwd(), "proc": 0,
                    # The schedd reports what the submit file asked for,
                    # so a resubmission that drops a recorded reorder
                    # reads back at the class default it rendered.
                    "priority": one(r"^priority = (-?\d+)$"),
                    "max_retries": one(r"^max_retries = (\d+)$"),
                    "success_exit_code": one(r"^success_exit_code = (\d+)$"),
                    "periodic_max": one(r"^periodic_remove = \(NumJobStarts > (\d+)\)$")}
    if mode == "kill-parent":
        # The job landed and farmd died before it could record the
        # answer. One-shot, so the next read is the recovery.
        d.pop("submit_mode", None); save()
        if os.getppid() == parent: os.kill(parent, signal.SIGKILL)
        sys.exit(0)
    save()
    # lose-id: the job landed, the reply never names it (a timeout or
    # an unparsable answer after the schedd accepted).
    print("submitted, probably" if mode == "lose-id" else f"{c}.0 - {c}.0")
elif name in ("condor_hold", "condor_release"):
    constraint = args[args.index("-constraint") + 1]
    c, p, jid, epoch, status = re.search(
        r'ClusterId == (\d+) && ProcId == (\d+) && FarmdJobId == "([^"]+)" && \(FarmdEpoch \?: 0\) == (\d+) && JobStatus == (\d+)', constraint).groups()
    j = d["jobs"][c]
    if d.pop("start_on_control", False): j["status"] = 2
    match = j["id"] == jid and j["epoch"] == int(epoch) and j["proc"] == int(p) and j["status"] == int(status)
    if name == "condor_release":
        assert "HoldReasonCode == 1" in constraint
        match = match and j.get("hold_code") == 1 and j.get("hold_subcode") == 4201 and j.get("hold", "").startswith("Held by farmd queue control")
    if not match: save(); sys.exit(1)
    if name == "condor_hold":
        j.update(status=5, hold=args[args.index("-reason") + 1] + " (by user farmtest)",
                 hold_code=1, hold_subcode=int(args[args.index("-subcode") + 1]))
    else:
        j["status"] = 1
    save()
elif name == "condor_prio":
    p = args.index("-p")
    c, proc = args[p + 2].split(".")
    j = d["jobs"][c]; assert j["proc"] == int(proc)
    j["priority"] = int(args[p + 1])
    save()
elif name == "condor_rm":
    jid = next(a for a in args if re.fullmatch(r"\d+\.\d+", a))
    c, p = jid.split("."); j = d["jobs"].get(c)
    if j and j.get("proc", 0) != int(p): j = None
    # NumJobStarts counts only starts already ended: removing a
    # live start is what counts it (live pool, 26.1.0 and 25.0.15).
    if d.pop("fail_rm", None): save(); print("rm refused", file=sys.stderr); sys.exit(1)
    hook = d.pop("on_rm", None)
    if d.pop("fail_after_rm", None): d["fail_q"] = True
    if hook and j: j.update(hook)
    elif j: j["starts"] += j["status"] in (2, 6, 7); j["status"] = 3
    save(); print(f"Job {jid} marked for removal")
elif name == "condor_q":
    if d.get("fail_q"):
        save(); print("schedd unreachable", file=sys.stderr); sys.exit(1)
    # One batched constraint, narrowly recognised and really applied:
    # member() over the FarmdJobIds, ORed with each recorded
    # cluster.proc. A positional per-job query (the serial shape)
    # asserts here, and so does any constraint drift.
    cons = [args[i + 1] for i, a in enumerate(args) if a == "-constraint"]
    assert len(cons) == 1 and not [a for a in args if re.fullmatch(r"\d+\.\d+", a)], args
    m = re.fullmatch(r'member\(FarmdJobId, \{("[^"]+"(?:, "[^"]+")*)\}\)((?: \|\| \(ClusterId == \d+ && ProcId == \d+\))*)', cons[0])
    assert m, cons
    ids = set(re.findall(r'"([^"]+)"', m.group(1)))
    pairs = {(int(c), int(p)) for c, p in re.findall(r"ClusterId == (\d+) && ProcId == (\d+)", m.group(2))}
    # A record another verb writes while this query is in flight.
    hook = d.pop("on_q", None)
    if hook: pathlib.Path(hook["path"]).write_text(hook["text"])
    ads = []
    for c, j in d["jobs"].items():
        p = j.get("proc", 0)
        if j["id"] not in ids and (int(c), p) not in pairs: continue
        ad = {"ClusterId": int(c), "ProcId": p, "JobStatus": j["status"],
              "NumJobStarts": j["starts"], "FarmdJobId": j["id"],
              "FarmdEpoch": j.get("epoch", 0),
              "ExitCode": j.get("exit", 0)}
        if j["starts"] or j["status"] in (2, 6, 7):
            ad["MachineAttrFarmNode0"] = j.get("node", "ep1")
        if "hold" in j: ad["HoldReason"] = j["hold"]
        if "hold_code" in j: ad["HoldReasonCode"] = j["hold_code"]
        if "hold_subcode" in j: ad["HoldReasonSubCode"] = j["hold_subcode"]
        if "priority" in j: ad["JobPrio"] = j["priority"]
        ads.append(ad)
    save(); print(json.dumps(only_attrs(ads)))
"#;

struct Farm {
    dir: PathBuf,
    backend: PathBuf,
    worker: PathBuf,
}
impl Drop for Farm {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A real launcher for the length of one fixture. The guard kills
/// and waits it however the fixture ends, because a panic that
/// skips an explicit kill leaves the launcher holding cargo's
/// captured stdout open, and the gate spends its timeout on the
/// pipe instead of naming the failure. Declared after the `Farm`,
/// it also drops first, so nothing writes into a directory that's
/// being removed.
struct Launcher(std::process::Child);

impl Drop for Launcher {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Farm {
    fn new(name: &str) -> Farm {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!(
            "farmd-condor-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in [
            "condor_submit",
            "condor_q",
            "condor_rm",
            "condor_status",
            "condor_hold",
            "condor_release",
            "condor_prio",
        ] {
            let f = bin.join(tool);
            std::fs::write(&f, FAKE).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.join("condor_config"), "# fake\n").unwrap();
        std::fs::write(
            dir.join("fake.json"),
            json!({"next": 41, "jobs": {}, "ads": [
                {"Name": "slot1@ep", "FarmNode": "ep1",
                 "FarmProfiles": "check:ci:foreground:none,check:ci:none,check:batch:foreground:none,check:batch:none",
                 "FarmLabels": "linux", "FarmDataTier": "internal", "PartitionableSlot": true, "SlotTypeId": 1,
                 "MyAddress": "<[2001:db8::1]:19620?CCBID=[2001:db8::2]:19618&PrivNet=ep1-private>", "Cpus": 4, "TotalCpus": 4,
                 "Memory": 8192, "TotalMemory": 8192, "Disk": 20000000,
                 "TotalDisk": 20000000, "State": "Unclaimed",
                 "FarmReadyProfiles": "check", "FarmUnreadyProfiles": "",
                 "FarmReadyObserved": now_secs(),
                 "LastHeardFrom": now_secs(), "FarmCapacityObserved": now_secs()},
                // A claim outside the inventory: never shown, never matched.
                {"Name": "slot1@fake", "FarmNode": "fake9",
                 "FarmProfiles": "check:ci:foreground:none", "FarmLabels": "linux",
                 "Cpus": 999, "Memory": 8192, "Disk": 20000000,
                 "State": "Unclaimed", "LastHeardFrom": now_secs(), "FarmCapacityObserved": now_secs()}
            ]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("work.sh"),
            "#!/bin/sh\necho guest-log\nprintf 'hello %s\\n' \"$2\" > \"$1/out.txt\"\n: > \"$1/empty.txt\"\n",
        )
        .unwrap();
        let worker = dir.join("worker.json");
        std::fs::write(
            &worker,
            json!({"state_dir": dir.join("w-state"), "slots": 2, "cpus": 4,
                   "memory_bytes": 8000000000u64, "disk_bytes": 20000000000u64,
                   "labels": ["linux"], "data_tier": "internal",
                   "profiles": {"check": {
                       "argv": ["/bin/sh", dir.join("work.sh"), "{work}", "{job_id}"],
                       "classes": ["ci", "batch"]}}})
            .to_string(),
        )
        .unwrap();
        let backend = dir.join("backend.json");
        std::fs::write(
            &backend,
            json!({"backend": "htcondor", "state_dir": dir.join("state"),
                   "submitter": "me", "condor_config": dir.join("condor_config"),
                   "condor_bin_dir": bin, "inventory": ["ep1"],
                   "upload_quota_bytes": 1048576, "upload_quota_files": 8, "capacity_staleness_secs": 120})
            .to_string(),
        )
        .unwrap();
        Farm {
            dir,
            backend,
            worker,
        }
    }
    fn cli(&self, args: &[&str]) -> (bool, String, String) {
        // The harness pool is internal, so a submit that doesn't name
        // a classification declares internal-only. Cases about the
        // classification itself call `cli_raw` or name one.
        let mut owned: Vec<&str> = args.to_vec();
        if args.first() == Some(&"submit") && !args.contains(&"--classification") {
            owned.extend(["--classification", "internal-only"]);
        }
        self.cli_raw(&owned)
    }
    fn cli_raw(&self, args: &[&str]) -> (bool, String, String) {
        let out = Command::new(BIN)
            .args(args)
            .args(["--backend-config", self.backend.to_str().unwrap()])
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }
    fn ok(&self, args: &[&str]) -> Value {
        let (ok, out, err) = self.cli(args);
        assert!(ok, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap()
    }
    fn fake(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("fake.json")).unwrap()).unwrap()
    }
    fn set_fake(&self, d: &Value) {
        std::fs::write(self.dir.join("fake.json"), d.to_string()).unwrap();
    }
    /// The `condor_q` invocations the fake has seen, arguments and all.
    fn q_calls(&self) -> Vec<Value> {
        self.fake()["calls"]
            .as_array()
            .map(|calls| {
                calls
                    .iter()
                    .filter(|c| c["name"] == "condor_q")
                    .map(|c| c["args"].clone())
                    .collect()
            })
            .unwrap_or_default()
    }
    fn clear_calls(&self) {
        let mut d = self.fake();
        d["calls"] = json!([]);
        self.set_fake(&d);
    }
    fn record(&self, id: &str) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.dir.join("state/records").join(format!("{id}.json")))
                .unwrap(),
        )
        .unwrap()
    }
    fn write_record(&self, id: &str, rec: &Value) {
        std::fs::write(
            self.dir.join("state/records").join(format!("{id}.json")),
            rec.to_string(),
        )
        .unwrap();
    }
    /// Move the schedd job for `id` to a status, as HTCondor would.
    fn schedd(&self, id: &str, status: u64, starts: u64) {
        let mut d = self.fake();
        for (_, j) in d["jobs"].as_object_mut().unwrap() {
            if j["id"] == id {
                j["status"] = json!(status);
                j["starts"] = json!(starts);
            }
        }
        std::fs::write(self.dir.join("fake.json"), d.to_string()).unwrap();
    }
    /// `schedd`, plus the ad's matched node and ExitCode.
    fn schedd_at(&self, id: &str, status: u64, starts: u64, node: &str, exit: u64) {
        self.schedd(id, status, starts);
        let mut d = self.fake();
        for (_, j) in d["jobs"].as_object_mut().unwrap() {
            if j["id"] == id {
                j["node"] = json!(node);
                j["exit"] = json!(exit);
            }
        }
        std::fs::write(self.dir.join("fake.json"), d.to_string()).unwrap();
    }
    /// Run the real wrapper in a fresh scratch, as the starter would,
    /// and transfer its three files back to the spool. `prior` is the
    /// starter .job.ad count of starts already ended: 0 on the first
    /// start, captured live on HTCondor 26.1.0 and 25.0.15 alike.
    fn run_wrapper(&self, id: &str, prior: u64) -> i32 {
        self.run_wrapper_ad(id, Some(&format!("NumJobStarts = {prior}\n")))
    }
    fn run_wrapper_ad(&self, id: &str, ad: Option<&str>) -> i32 {
        self.run_wrapper_path(id, ad, None)
    }
    /// The real wrapper with a `PATH` of the fixture's own, so a
    /// setup shim can land an edit between the config load and the
    /// plan without touching this process's environment.
    fn run_wrapper_path(&self, id: &str, ad: Option<&str>, path: Option<&Path>) -> i32 {
        let child = self.spawn_wrapper_path(id, ad, path);
        self.finish_wrapper(id, child)
    }
    fn spawn_wrapper_path(
        &self,
        id: &str,
        ad: Option<&str>,
        path: Option<&Path>,
    ) -> std::process::Child {
        let spool = self.dir.join("state/spool").join(id);
        let scratch = self.dir.join(format!("scratch-{id}"));
        std::fs::create_dir_all(&scratch).unwrap();
        for f in ["farmd-job.json", "farmd-placeholder", "farmd-input.bundle"] {
            if spool.join(f).exists() {
                std::fs::copy(spool.join(f), scratch.join(f)).unwrap();
            }
        }
        match ad {
            Some(a) => std::fs::write(scratch.join(".job.ad"), a).unwrap(),
            None => {
                let _ = std::fs::remove_file(scratch.join(".job.ad"));
            }
        }
        let mut cmd = Command::new(BIN);
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        cmd.args(["htcondor", "wrapper", "--config"])
            .arg(&self.worker)
            // Trailing HTCondor tokens are ignored unconditionally,
            // even option-shaped ones naming an attacker config.
            .args([
                "--node",
                "ep1",
                "--config",
                "evil.json",
                "--node",
                "evil",
                "./farmd-placeholder",
            ])
            .current_dir(&scratch)
            .envs(
                self.dir
                    .join("disposable-proof")
                    .exists()
                    .then_some(("FARMD_GOVERNED_CONDOR_PROOF", "disposable")),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn finish_wrapper(&self, id: &str, child: std::process::Child) -> i32 {
        let spool = self.dir.join("state/spool").join(id);
        let scratch = self.dir.join(format!("scratch-{id}"));
        let out = child.wait_with_output().unwrap();
        // The retry-bit contract, never loosened (#3068): an
        // ordinary written could_not_run exits 75, a typed giveback
        // or a job that ran or aborted exits 0, and an early error
        // (no result) is
        // nonzero with all three declared files present, so a
        // real schedd retries rather than holding it.
        let code = out.status.code().expect("wrapper killed by a signal");
        let result = std::fs::read_to_string(scratch.join("farmd-result.json"))
            .expect("declared result file missing");
        if result.is_empty() {
            assert_ne!(code, 0, "early wrapper error exited 0");
        } else {
            let r: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(
                code,
                if r["outcome"] == "could_not_run" && r.get("giveback").is_none() {
                    75
                } else {
                    0
                },
                "wrapper exit for {r}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        for f in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
            std::fs::copy(scratch.join(f), spool.join(f)).unwrap();
        }
        code
    }
    /// End the live start as the manual's `max_retries` would: a
    /// non-success exit restarts while restarts remain, otherwise
    /// the job completes. Applies only the fields the fake parsed
    /// out of the emitted `job.sub`, so wiring drift fails here;
    /// HTCondor's own evaluation stays live-pool-unverified.
    /// Declared files must be in the spool -- a missing one holds
    /// a real job, which tests move by hand and name as such.
    fn exit_start(&self, id: &str, code: i32) {
        let spool = self.dir.join("state/spool").join(id);
        for f in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
            assert!(
                spool.join(f).exists(),
                "exit_start without {f}: a real schedd holds"
            );
        }
        let mut d = self.fake();
        for (_, j) in d["jobs"].as_object_mut().unwrap() {
            if j["id"] == id {
                let retries = j["max_retries"].as_u64().unwrap();
                assert_eq!(j["periodic_max"].as_u64().unwrap(), retries + 1, "{j}");
                let starts = j["starts"].as_u64().unwrap() + 1;
                j["starts"] = json!(starts);
                j["exit"] = json!(code);
                j["status"] = json!(if code as i64 != j["success_exit_code"].as_i64().unwrap()
                    && starts <= retries
                {
                    1
                } else {
                    4
                });
            }
        }
        std::fs::write(self.dir.join("fake.json"), d.to_string()).unwrap();
    }
    fn submit_attempts(&self, key: &str, max: &str) -> Value {
        self.ok(&[
            "submit",
            "--idempotency-key",
            key,
            "--profile",
            "check",
            "--class",
            "ci",
            "--max-attempts",
            max,
            "--output",
            "out.txt",
            "--output",
            "empty.txt",
        ])
    }
    /// Point the worker at a veto file (absent until a test makes it).
    fn arm_veto(&self) {
        let mut cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&self.worker).unwrap()).unwrap();
        cfg["veto_file"] = json!(self.dir.join("veto"));
        std::fs::write(&self.worker, cfg.to_string()).unwrap();
    }
    fn set_ads(&self, ads: Value) {
        let mut d = self.fake();
        d["ads"] = ads;
        std::fs::write(self.dir.join("fake.json"), d.to_string()).unwrap();
    }
    /// `None` removes the field, as a config written before it was
    /// required would arrive.
    fn set_inventory(&self, inventory: Option<Value>) {
        let mut cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&self.backend).unwrap()).unwrap();
        match inventory {
            Some(v) => cfg["inventory"] = v,
            None => {
                cfg.as_object_mut().unwrap().remove("inventory");
            }
        }
        std::fs::write(&self.backend, cfg.to_string()).unwrap();
    }
    fn submit(&self, key: &str) -> Value {
        let (ok, out, err) = self.submit_raw(key);
        assert!(ok, "submit {key}: {err}");
        serde_json::from_str(&out).unwrap()
    }
    fn submit_raw(&self, key: &str) -> (bool, String, String) {
        self.cli(&[
            "submit",
            "--idempotency-key",
            key,
            "--profile",
            "check",
            "--class",
            "ci",
            "--cpu-millicores",
            "1500",
            "--memory-bytes",
            "268435456",
            "--require",
            "linux",
            "--output",
            "out.txt",
            "--output",
            "empty.txt",
        ])
    }

    /// A farm whose one box also carries a background startd, with the
    /// worker config admitting background work for the real wrapper.
    fn background(name: &str) -> Farm {
        let farm = Farm::new(name);
        let (fg, bg) = governed_ads("ep1");
        farm.set_ads(json!([fg, bg]));
        let mut cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&farm.worker).unwrap()).unwrap();
        cfg["profiles"]["check"]["placements"] = json!(["foreground", "background"]);
        cfg["governor"] = json!({"preset": "server", "disk_quota": "ext4-image",
            "background": {"memory_cap_bytes": 2500000000u64, "concurrency": 4}});
        std::fs::write(&farm.worker, cfg.to_string()).unwrap();
        std::fs::write(farm.dir.join("disposable-proof"), "").unwrap();
        farm
    }
    fn bg_args(&self, key: &str, max: &str) -> Vec<String> {
        [
            "submit",
            "--idempotency-key",
            key,
            "--profile",
            "check",
            "--class",
            "batch",
            "--placement",
            "background",
            "--memory-bytes",
            "300000000",
            "--disk-bytes",
            "100000000",
            "--max-attempts",
            max,
            "--output",
            "out.txt",
            "--output",
            "empty.txt",
        ]
        .iter()
        .map(|a| a.to_string())
        .collect()
    }
    fn submit_bg_raw(&self, args: &[String]) -> (bool, String, String) {
        self.cli(&args.iter().map(|a| a.as_str()).collect::<Vec<_>>())
    }
    fn submit_bg(&self, key: &str, max: &str) -> String {
        let (ok, out, err) = self.submit_bg_raw(&self.bg_args(key, max));
        assert!(ok, "submit background {key}: {err}");
        serde_json::from_str::<Value>(&out).unwrap()["job"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }
    /// The `condor_submit` invocations the fake recorded, each with
    /// the coordinator record and spool it was handed.
    fn submits(&self) -> Vec<Value> {
        self.fake()["submits"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
    fn cluster(&self, id: &str) -> u64 {
        self.record(id)["cluster"]
            .as_u64()
            .expect("a recorded cluster")
    }
    fn set_submit_mode(&self, mode: Option<&str>) {
        let mut d = self.fake();
        match mode {
            Some(m) => d["submit_mode"] = json!(m),
            None => {
                d.as_object_mut().unwrap().remove("submit_mode");
            }
        }
        self.set_fake(&d);
    }
    /// Cluster-scoped `schedd`: after an eviction one job id sits on
    /// several retained clusters, and moving them all would judge the
    /// new epoch by an old cluster's state.
    fn schedd_cluster(&self, cluster: u64, status: u64, starts: u64) {
        let mut d = self.fake();
        let j = d["jobs"]
            .as_object_mut()
            .unwrap()
            .get_mut(&cluster.to_string())
            .unwrap_or_else(|| panic!("no fake cluster {cluster}"));
        j["status"] = json!(status);
        j["starts"] = json!(starts);
        self.set_fake(&d);
    }
    /// Cluster-scoped `exit_start`, for the same reason.
    fn exit_cluster(&self, id: &str, cluster: u64, code: i32) {
        let spool = self.dir.join("state/spool").join(id);
        for f in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
            assert!(spool.join(f).exists(), "exit_cluster without {f}");
        }
        let mut d = self.fake();
        let j = d["jobs"]
            .as_object_mut()
            .unwrap()
            .get_mut(&cluster.to_string())
            .unwrap();
        let retries = j["max_retries"].as_u64().unwrap();
        assert_eq!(j["periodic_max"].as_u64().unwrap(), retries + 1, "{j}");
        let starts = j["starts"].as_u64().unwrap() + 1;
        j["starts"] = json!(starts);
        j["exit"] = json!(code);
        j["status"] = json!(if code as i64 != j["success_exit_code"].as_i64().unwrap()
            && starts <= retries
        {
            1
        } else {
            4
        });
        self.set_fake(&d);
    }
    /// A reclaim in the exact shape `refuse_scratch` writes for the
    /// launcher: a could-not-run result naming the local start, its
    /// log, and an empty upload, with the cluster completed because
    /// the launcher answers 0 for a reclaimed attempt.
    fn reclaim(&self, id: &str, local: u64) {
        let spool = self.dir.join("state/spool").join(id);
        let reason =
            "background-reclaim: higher work needs this box; the wrapper stopped its container first";
        std::fs::write(
            spool.join("farmd-job.log"),
            format!("[farmd could-not-run] {reason}\n"),
        )
        .unwrap();
        std::fs::write(spool.join("farmd-upload.bin"), "").unwrap();
        std::fs::write(
            spool.join("farmd-result.json"),
            json!({"schema": "farmd/htcondor-result/v1", "job_id": id,
                   "generation": local, "worker": "ep1", "outcome": "could_not_run",
                   "reason": reason, "exit_code": null,
                   "missing_outputs": self.record(id)["job"]["spec"]["outputs"],
                   "upload": null, "log_truncated": false})
            .to_string(),
        )
        .unwrap();
    }
    fn evict(&self, id: &str, local: u64) -> u64 {
        let cluster = self.cluster(id);
        self.reclaim(id, local);
        self.schedd_cluster(cluster, 4, local);
        cluster
    }
    /// A written could-not-run in the spool, with `extra` fields
    /// merged over it, so a case can name exactly the one shape it
    /// moves.
    fn could_not_run(&self, id: &str, local: u64, worker: &str, reason: &str, extra: Value) {
        let spool = self.dir.join("state/spool").join(id);
        std::fs::write(
            spool.join("farmd-job.log"),
            format!("[farmd could-not-run] {reason}\n"),
        )
        .unwrap();
        std::fs::write(spool.join("farmd-upload.bin"), "").unwrap();
        let mut result = json!({"schema": "farmd/htcondor-result/v1", "job_id": id,
               "generation": local, "worker": worker, "outcome": "could_not_run",
               "reason": reason, "exit_code": null,
               "missing_outputs": self.record(id)["job"]["spec"]["outputs"],
               "upload": null, "log_truncated": false});
        for (k, v) in extra.as_object().unwrap() {
            result[k] = v.clone();
        }
        std::fs::write(spool.join("farmd-result.json"), result.to_string()).unwrap();
    }
    /// Pin a job the way only a disposable fixture can today: the
    /// coordinator record and the spool it already wrote, since no
    /// submit path sets a claim. A resubmission has to carry the
    /// pin from the record alone, which is the half a fixture must
    /// never help with.
    fn pin(&self, id: &str, claim: &Value) {
        let mut rec = self.record(id);
        rec["expected_manifest_claim"] = claim.clone();
        self.write_record(id, &rec);
        let spool = self.dir.join("state/spool").join(id).join("farmd-job.json");
        let mut transfer: Value =
            serde_json::from_str(&std::fs::read_to_string(&spool).unwrap()).unwrap();
        transfer["expected_manifest_claim"] = claim.clone();
        std::fs::write(&spool, transfer.to_string()).unwrap();
    }
    /// A foreground pin for the hand-written giveback cases, where
    /// the claim itself isn't the case. Background work takes none,
    /// because a record carrying one doesn't load at all.
    fn ensure_pinned(&self, id: &str) {
        let rec = self.record(id);
        let spec = &rec["job"]["spec"];
        if rec.get("expected_manifest_claim").is_none()
            && spec
                .get("placement")
                .is_none_or(|p| p.as_str() != Some("background"))
            && spec["class"] != "soak"
        {
            self.pin(
                id,
                &json!({"mode": "hermetic", "leased": false,
                        "fingerprint": "c".repeat(64),
                        "image_digest": "d".repeat(64)}),
            );
        }
    }
    fn transfer(&self, id: &str) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.dir.join("state/spool").join(id).join("farmd-job.json"))
                .unwrap(),
        )
        .unwrap()
    }
    fn result(&self, id: &str) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(
                self.dir
                    .join("state/spool")
                    .join(id)
                    .join("farmd-result.json"),
            )
            .unwrap(),
        )
        .unwrap()
    }
    /// A Podman profile over a fake runtime, and the claim `doctor`
    /// derives for it through the production producer. The fake
    /// logs every call, answers info and image inspect (unless
    /// `image-gone` stands in for a deleted image), writes the
    /// declared outputs on `run`, and proves removal on inspect,
    /// so a matching job really runs and a mismatch can show that
    /// no `run` ever happened.
    fn podman_profile(&self) -> Value {
        let fake = self.dir.join("podman");
        std::fs::write(
            &fake,
            format!(
                r#"#!/usr/bin/env python3
import json,pathlib,sys,time
D=pathlib.Path({:?})
a=sys.argv[1:]
while a[:1] in (["--root"],["--runroot"]): a=a[2:]
GONE=(D/"image-gone").exists()
with open(D/"podman.log","a") as f: f.write(" ".join(a)+"\n")
if a[:1]==["info"]:
 print(json.dumps({{"version":{{"Version":"0-fake"}},"host":{{"arch":"amd64","cgroupVersion":"v2","cgroupControllers":["cpuset","cpu","memory","pids"],"security":{{"rootless":True}}}},"store":{{"graphRoot":"/fake","graphDriverName":"overlay"}}}}))
elif a[:2]==["image","inspect"]:
 if GONE: print("Error: no such image",file=sys.stderr); sys.exit(1)
 print(json.dumps([{{"Id":"sha256:"+"b"*64,"Architecture":"amd64","Os":"linux","Digest":"sha256:"+"b"*64,"Config":{{}},"Size":123,"RepoDigests":["localhost/x@sha256:"+"a"*64]}}]))
elif a==["run","--help"]: print("--cgroups split")
elif a[:1]==["run"]:
 open(a[a.index("--cidfile")+1],"w").write("c"*64)
 (D/"ran").write_text(" ".join(a))
 work=[x for x in a if x.endswith(":/work:rw")][0][:-len(":/work:rw")]
 if "/slow/" in work:
  (D/"slow-started").write_text("")
  while not (D/"release").exists(): time.sleep(0.05)
 open(work+"/out.txt","w").write("fake\n"); open(work+"/empty.txt","w").write(""); print("guest-log")
elif a[:2]==["container","inspect"]:
 print("Error: no such container"); sys.exit(1)
elif a[:1] in (["stop"],["kill"],["rm"]): pass
else: sys.exit(9)
"#,
                self.dir.display().to_string()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&self.worker).unwrap()).unwrap();
        cfg["profiles"]["check"] = json!({"argv": ["/guest"], "classes": ["ci", "batch", "backfill"],
            "executor": {"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                "binary": fake.to_string_lossy()}});
        std::fs::write(&self.worker, cfg.to_string()).unwrap();
        let out = Command::new(BIN)
            .args(["doctor", "--config"])
            .arg(&self.worker)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let fingerprint = text
            .split("fingerprint=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or_else(|| panic!("doctor derived no claim:\n{text}"))
            .to_string();
        assert_eq!(fingerprint.len(), 64, "{text}");
        // The cases count the wrapper's own runtime calls, not
        // doctor's.
        let _ = std::fs::remove_file(self.dir.join("podman.log"));
        json!({"mode": "hermetic", "leased": false,
               "fingerprint": fingerprint, "image_digest": "b".repeat(64)})
    }
    fn podman_calls(&self, what: &str) -> usize {
        std::fs::read_to_string(self.dir.join("podman.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with(what))
            .count()
    }
    /// A typed manifest giveback in the shape the wrapper writes:
    /// could-not-run, the claim the box did derive, and the setup
    /// timings measured before the check. The reason deliberately
    /// carries no prefix anybody could classify on, and the job
    /// takes a foreground pin first where it hasn't got one, since
    /// the coordinator won't account a giveback it never pinned.
    fn giveback_result(&self, id: &str, local: u64) {
        self.ensure_pinned(id);
        self.could_not_run(
            id,
            local,
            "ep1",
            "the profile this box has isn't the one its ad promised; nothing spawned",
            json!({"giveback": {"kind": "manifest_claim_mismatch",
                       "observed": {"mode": "hermetic", "leased": false,
                                    "fingerprint": "a".repeat(64),
                                    "image_digest": "b".repeat(64)}},
                   "timings": {"cache": "none", "bundle_bytes": 0, "fetch_ms": 1,
                               "hash_ms": 0, "clone_ms": 0, "checkout_ms": 0,
                               "verify_ms": 0}}),
        );
    }
    /// The cluster completes, because the wrapper answers 0 for a
    /// giveback rather than letting `max_retries` rematch it hot.
    fn give_back(&self, id: &str, local: u64) -> u64 {
        let cluster = self.cluster(id);
        self.giveback_result(id, local);
        self.schedd_cluster(cluster, 4, local);
        cluster
    }
    fn schedd_node(&self, cluster: u64, node: &str) {
        let mut d = self.fake();
        d["jobs"][cluster.to_string()]["node"] = json!(node);
        self.set_fake(&d);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// One startd ad claiming `node`, the harness box's shape; callers
/// mutate the fields their case is about.
fn startd_ad(name: Option<&str>, node: &str) -> Value {
    let mut ad = json!({"FarmNode": node,
        "FarmProfiles": "check:ci:foreground:none,check:ci:none,check:batch:foreground:none,check:batch:none",
        "FarmLabels": "linux", "FarmDataTier": "internal", "PartitionableSlot": true,
        "SlotTypeId": 1, "MyAddress": "<[2001:db8::1]:19620?CCBID=[2001:db8::2]:19618&PrivNet=ep-private>",
        "Cpus": 4, "TotalCpus": 4,
        "Memory": 8192, "TotalMemory": 8192, "Disk": 20000000,
        "TotalDisk": 20000000, "State": "Unclaimed",
        "FarmReadyProfiles": "check", "FarmUnreadyProfiles": "",
        "FarmReadyObserved": now_secs(),
        "LastHeardFrom": now_secs(), "FarmCapacityObserved": now_secs()});
    if let Some(name) = name {
        ad["Name"] = json!(name);
    }
    ad
}

/// The foreground and background capacity ads of one governed node,
/// exactly as the cron publishes them. The fake tool filters by
/// `-attributes`, so a dropped projection entry fails these cases
/// instead of reading a field farmd never asked for. `FarmPresence`
/// is hand-inserted: the cron won't emit it, and the queue must
/// still say `unknown`.
fn governed_ads(node: &str) -> (Value, Value) {
    let mut fg = startd_ad(Some(&format!("slot1@{node}.example")), node);
    fg["FarmProfiles"] = json!("check:ci:foreground:none,check:ci:none,check:batch:foreground:none,check:batch:background:none");
    for (k, v) in [
        ("FarmGoverned", json!(true)),
        ("FarmGovernorSchema", json!(1)),
        ("FarmPreset", json!("server")),
        ("FarmBand", json!("ramping")),
        ("FarmBandSource", json!("governor")),
        ("FarmBandCpuMillicores", json!(7000)),
        ("FarmBandMemoryBytes", json!(7_000_000_000u64)),
        ("FarmBandMaxCpuMillicores", json!(9000)),
        ("FarmBandMaxMemoryBytes", json!(9_000_000_000u64)),
        ("FarmBandObservedAt", json!(now_secs())),
        ("FarmCpuPercent", json!(70)),
        ("FarmMemoryPercent", json!(70)),
        ("FarmForegroundCpuMilli", json!(1250)),
        ("FarmForegroundMemoryMilli", json!(1000)),
        ("FarmBackgroundMemoryMilli", json!(1250)),
        ("FarmBaseCpuMillicores", json!(10000)),
        ("FarmBaseMemoryBytes", json!(10_000_000_000u64)),
        ("FarmBackgroundConcurrency", json!(4)),
        ("FarmDeclaredCpuMillicores", json!(1000)),
        ("FarmDeclaredMemoryBytes", json!(2_000_000_000u64)),
        ("FarmDeclaredBackgroundBytes", json!(1_000_000_000u64)),
        ("FarmDeclaredDiskBytes", json!(1_000_000_000u64)),
        ("FarmEnvelopeDiskBytes", json!(20_000_000_000u64)),
        ("FarmSlots", json!(3)),
        ("FarmMemoryShedding", json!(false)),
        ("FarmExternalCpuPercent", json!(3)),
        ("FarmDiskQuota", json!("ext4-image")),
        ("FarmSoakMemoryCapBytes", json!(2_500_000_000u64)),
        ("FarmVetoed", json!(false)),
        ("FarmPresence", json!("present")),
    ] {
        fg[k] = v;
    }
    let mut bg = fg.clone();
    bg["Name"] = json!(format!("slot1@{node}-bg.example"));
    bg["FarmPlacement"] = json!("background");
    (fg, bg)
}

/// Whether a caller-visible record carries the fake schedd's first
/// backend id (cluster 41, proc 0) as a whole JSON key or value.
/// Structural, never a substring of the serialized record: the
/// epoch-millisecond timestamps contain the digits `41` at ordinary
/// clock times, and a hash in it can too.
fn has_backend_id(value: &Value) -> bool {
    match value {
        Value::Number(n) => matches!(n.to_string().as_str(), "41" | "41.0"),
        Value::String(s) => matches!(s.as_str(), "41" | "41.0"),
        Value::Array(items) => items.iter().any(has_backend_id),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| matches!(key.as_str(), "41" | "41.0") || has_backend_id(value)),
        _ => false,
    }
}

#[test]
fn backend_id_check_is_structural() {
    // The gate failure this replaces: `41` only inside the timestamps.
    assert!(!has_backend_id(&json!({"job": {
        "submitted_ms": 1797184100623u64, "updated_ms": 1797184100623u64,
        "body_sha256": "41a9c7f5", "sequence": 1, "memory_bytes": 268435456}})));
    for leaked in [
        json!({"job": {"cluster": 41}}),
        json!({"job": {"cluster": 41.0}}),
        json!({"job": {"backend_id": "41"}}),
        json!({"job": {"backend_id": "41.0"}}),
        json!({"job": {"attempts": [{"backend_id": "41.0"}]}}),
        json!({"41.0": {}}),
    ] {
        assert!(has_backend_id(&leaked), "{leaked}");
    }
}

#[test]
fn exact_cli_one_upload_and_cas() {
    let f = Farm::new("happy");
    let attrs = Command::new(BIN)
        .args(["htcondor", "attrs", "--config"])
        .arg(&f.worker)
        .args(["--node", "ep1"])
        .output()
        .unwrap();
    let attrs = String::from_utf8(attrs.stdout).unwrap();
    assert!(
        attrs.contains("FarmProfiles = \"check:ci:foreground:none,check:ci:none,check:batch:foreground:none,check:batch:none\""),
        "{attrs}"
    );

    let body = f.submit("run-1");
    assert_eq!(body["job"]["id"], "job-000001");
    assert_eq!(body["job"]["state"], "queued");
    assert_eq!(body["duplicate"], false);
    assert_eq!(
        body["workers_registered"], 1,
        "fake ad outside inventory: {body}"
    );
    // No backend id in a caller-visible record.
    assert!(!has_backend_id(&body), "{body}");
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    for want in [
        "request_cpus = 2", // 1500 millicores, whole partitionable CPUs
        "request_memory = 256",
        "member(\"check:ci:foreground:none\", split(FarmProfiles ?: \"\", \",\"))",
        "member(\"linux\", split(FarmLabels ?: \"\", \",\"))",
        "member(FarmNode, {\"ep1\"})",
        "transfer_output_files = farmd-result.json,farmd-upload.bin,farmd-job.log",
        "leave_in_queue = true",
    ] {
        assert!(sub.contains(want), "{want} not in:\n{sub}");
    }
    assert!(
        !sub.contains("work.sh"),
        "profile argv leaked to the schedd:\n{sub}"
    );

    // Idempotent repeat, and a changed body refuses by the same name.
    assert_eq!(f.submit("run-1")["duplicate"], true);
    let (ok, _, err) = f.cli(&[
        "submit",
        "--idempotency-key",
        "run-1",
        "--profile",
        "check",
        "--output",
        "other.txt",
    ]);
    assert!(!ok && err.contains("idempotency-conflict"), "{err}");
    assert_eq!(f.fake()["jobs"].as_object().unwrap().len(), 1);

    let q = f.ok(&["queue", "--explain"]);
    assert_eq!(q["workers"][0]["id"], "ep1");
    assert_eq!(q["workers"].as_array().unwrap().len(), 1);
    assert_eq!(q["jobs"][0]["job"]["state"], "queued");

    f.schedd("job-000001", 2, 0);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "running");
    assert_eq!(st["job"]["attempts"][0]["worker"], "ep1");
    assert!(
        st["explain"].as_str().unwrap().contains("running on ep1"),
        "{st}"
    );

    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    let done = f.ok(&["wait", "--job", "job-000001", "--timeout-ms", "5000"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(done["job"]["artifacts"].as_array().unwrap().len(), 2);
    assert_eq!(done["job"]["exit_code"], 0);
    // Whole objects in the CAS, a manifest, and a spent ledger.
    let sha = done["job"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["path"] == "out.txt")
        .unwrap()["sha256"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        std::fs::read_to_string(f.dir.join("state/cas/objects").join(&sha)).unwrap(),
        "hello job-000001\n"
    );
    assert!(f
        .dir
        .join("state/cas/manifests/job-000001-g1.json")
        .exists());
    assert!(
        std::fs::read_to_string(f.dir.join("state/upload-ledger.json"))
            .unwrap()
            .contains("job-000001")
    );

    let out = f.dir.join("collected");
    let c = f.ok(&[
        "collect",
        "--job",
        "job-000001",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(c["state"], "succeeded");
    assert_eq!(
        std::fs::read_to_string(out.join("out.txt")).unwrap(),
        "hello job-000001\n"
    );
    assert_eq!(std::fs::read(out.join("empty.txt")).unwrap(), b"");
    assert!(std::fs::read_to_string(out.join("job.log"))
        .unwrap()
        .contains("guest-log"));
    let (ok, _, err) = f.cli(&["cancel", "--job", "job-000001"]);
    assert!(!ok && err.contains("already-terminal"), "{err}");
}

#[test]
fn tampered_upload_rejects_whole_and_cancels_map() {
    let f = Farm::new("negatives");
    // Refusals keep the reference names where the contract has them.
    for (args, want) in [
        (vec!["status", "--job", "job-000099"], "no-such-job"),
        (
            vec!["submit", "--idempotency-key", "x", "--profile", "nope"],
            "no-worker-can-fit",
        ),
        (
            vec![
                "submit",
                "--idempotency-key",
                "y",
                "--profile",
                "check",
                "--exclusive",
            ],
            "backend-unsupported-exclusive",
        ),
        (
            vec![
                "submit",
                "--idempotency-key",
                "z",
                "--profile",
                "check",
                "--class",
                "nope",
            ],
            "bad-class",
        ),
    ] {
        let (ok, _, err) = f.cli(&args);
        assert!(!ok && err.contains(want), "{args:?} want {want}: {err}");
    }

    f.submit("tamper");
    f.run_wrapper("job-000001", 0);
    let bundle = f.dir.join("state/spool/job-000001/farmd-upload.bin");
    let mut bytes = std::fs::read(&bundle).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&bundle, bytes).unwrap();
    f.schedd("job-000001", 4, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "failed", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("quarantine"),
        "{st}"
    );
    assert!(st["job"]["artifacts"].as_array().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(f.dir.join("state/cas/objects"))
            .unwrap()
            .count(),
        0,
        "rejected bytes reached the CAS"
    );

    // Queued cancel ends cancelled; running cancel tombstones, then
    // the schedd removal aborts it.
    f.submit("q-cancel");
    let c = f.ok(&["cancel", "--job", "job-000002"]);
    assert_eq!(c["job"]["state"], "cancelled");
    f.submit("r-cancel");
    f.schedd("job-000003", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000003"])["job"]["state"],
        "running"
    );
    let c = f.ok(&["cancel", "--job", "job-000003"]);
    assert_eq!(c["job"]["state"], "aborted");
    assert_eq!(c["job"]["cancel_requested"], true);
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "aborted", "{st}");

    // A completed job with no wrapper result (wrapper never installed)
    // is could-not-run, and a held job explains itself.
    f.submit("no-wrapper");
    f.schedd("job-000004", 4, 1);
    let st = f.ok(&["status", "--job", "job-000004"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"]["result_reason"]
        .as_str()
        .unwrap()
        .contains("wrapper-result-missing"));
    f.submit("held");
    let mut d = f.fake();
    for (_, j) in d["jobs"].as_object_mut().unwrap() {
        if j["id"] == "job-000005" {
            j["status"] = json!(5);
            j["hold"] = json!("transfer failure");
        }
    }
    std::fs::write(f.dir.join("fake.json"), d.to_string()).unwrap();
    let st = f.ok(&["status", "--job", "job-000005"]);
    assert_eq!(st["job"]["state"], "queued");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("held: transfer failure"),
        "{st}"
    );
}

#[test]
fn wrapper_rechecks_the_box_not_the_ad() {
    let f = Farm::new("wrapper");
    f.submit("veto");
    // Veto the box after matching: the wrapper refuses, by name.
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    cfg["veto_file"] = json!(f.dir.join("veto"));
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("vetoed"),
        "{st}"
    );
}

#[test]
fn device_profile_refuses_in_attrs_and_wrapper() {
    // #3066 farmd-device-profiles: cooperation is assumed, but no
    // device grant is proven in this backend, so it refuses by name
    // on both surfaces, explicitly.
    let f = Farm::new("device");
    f.submit("kvm");
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    // Trusted submitters named, so the scheduler refusal is the one met.
    cfg["allowed_submitters"] = json!(["me"]);
    cfg["profiles"]["check"] = json!({"argv": ["/guest"], "classes": ["ci", "batch"],
        "executor": {"kind": "podman",
            "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
            "devices": [{"path": "/dev/kvm", "access": "rw"}]}});
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    let e = farmd::htcondor::startd_attrs(&f.worker, "ep1").unwrap_err();
    assert!(e.starts_with("device-scheduler-unproven"), "{e}");
    f.run_wrapper("job-000001", 0);
    assert!(
        !f.dir.join("scratch-job-000001/farmd-attempt").exists(),
        "device profile ran where no device grant is proven"
    );
    f.schedd("job-000001", 4, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("device-scheduler-unproven"),
        "{st}"
    );
}

#[test]
fn identity_and_build_mount_refuse_in_attrs_and_wrapper() {
    // #3112 farmd-executor-idmap: a subordinate identity needs the
    // governed worker HTCondor hasn't got, and neither /build nor an
    // empty /test has been proven in its wrapper. The identity and
    // /build refuse by the identity name on both surfaces, the empty
    // mount by its own. The wrapper checks the profile before the
    // governor for exactly this reason, since an identity requires a
    // governor and the other order would report the wrong name.
    for (name, governor, executor, why) in [
        (
            "identity",
            true,
            json!({"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                "identity": {"uid": 0, "gid": 0},
                "capabilities": ["CHOWN", "SETGID", "SETUID"],
                "build_mount": true, "writable_rootfs": true}),
            "identity-scheduler-unproven",
        ),
        (
            "build-mount",
            false,
            json!({"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                    "build_mount": true}),
            "identity-scheduler-unproven",
        ),
        (
            "empty-mount",
            false,
            json!({"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                    "empty_mounts": ["/test"]}),
            "empty-mount-scheduler-unproven",
        ),
        (
            "seccomp",
            false,
            json!({"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                    "seccomp": "unconfined"}),
            "seccomp-scheduler-unproven",
        ),
        (
            "unmask",
            false,
            json!({"kind": "podman",
                "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
                    "unmask_proc": true}),
            "unmask-scheduler-unproven",
        ),
        (
            "systempaths",
            false,
            json!({"kind":"podman","image":format!("localhost/x@sha256:{}", "a".repeat(64)),"systempaths_unconfined":true}),
            "systempaths-scheduler-unproven",
        ),
        (
            // Governed, and naming the seccomp and systempaths grants
            // delegation requires: the delegated name still has to be
            // the answer on both surfaces, not a sibling's and not the
            // governor's.
            "delegated-cgroup",
            true,
            json!({"kind":"podman","image":format!("localhost/x@sha256:{}", "a".repeat(64)),"pids":128,"delegated_cgroup":true,"seccomp":"unconfined","systempaths_unconfined":true}),
            "delegated-cgroup-scheduler-unproven",
        ),
        (
            // #3172: the scheduler's cgroup is this backend's bound,
            // so a profile that gave cgroup limits up has nothing
            // proven to stand on here.
            "wall-timeout-only",
            false,
            json!({"kind":"podman","image":format!("localhost/x@sha256:{}", "a".repeat(64)),"limits":"wall-timeout-only"}),
            "limits-scheduler-unproven",
        ),
    ] {
        let f = Farm::new(name);
        f.submit(name);
        let mut cfg: Value =
            serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
        cfg["allowed_submitters"] = json!(["me"]);
        cfg["slots"] = json!(1);
        if governor {
            cfg["governor"] = json!({"profile": "devserver", "disk_quota": "ext4-image"});
        }
        cfg["profiles"]["check"] =
            json!({"argv": ["/guest"], "classes": ["ci", "batch"], "executor": executor});
        std::fs::write(&f.worker, cfg.to_string()).unwrap();
        let e = farmd::htcondor::startd_attrs(&f.worker, "ep1").unwrap_err();
        assert!(e.starts_with(why), "{name}: {e}");
        f.run_wrapper("job-000001", 0);
        assert!(
            !f.dir.join("scratch-job-000001/farmd-attempt").exists(),
            "{name} ran where that grant is not proven"
        );
        f.schedd("job-000001", 4, 1);
        let st = f.ok(&["status", "--job", "job-000001"]);
        assert_eq!(st["job"]["state"], "could_not_run", "{name}: {st}");
        let reason = st["job"]["result_reason"].as_str().unwrap();
        assert!(reason.contains(why), "{name}: {st}");
        assert!(
            !reason.contains("governor-scheduler-unproven"),
            "{name}: the governor spoke for the identity: {st}"
        );
    }
}

#[test]
fn exhausted_starts_run_nothing_and_verified_upload_recovers() {
    // periodic_remove evaluates periodically: an extra start must run
    // nothing in the wrapper and honour no upload at the coordinator.
    let f = Farm::new("exhausted");
    f.ok(&[
        "submit",
        "--idempotency-key",
        "once",
        "--profile",
        "check",
        "--class",
        "ci",
        "--max-attempts",
        "1",
        "--output",
        "out.txt",
    ]);
    // One start already ended, so this extra start is generation 2.
    f.run_wrapper("job-000001", 1);
    assert!(
        !f.dir.join("scratch-job-000001/farmd-attempt").exists(),
        "extra start ran the profile"
    );
    f.schedd("job-000001", 4, 2);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"]["result_reason"]
        .as_str()
        .unwrap()
        .contains("attempts-exhausted"));
    assert_eq!(
        std::fs::read_dir(f.dir.join("state/cas/objects"))
            .unwrap()
            .count(),
        0
    );

    // Crash between the verified record and the terminal save: the
    // tombstone restores the same upload instead of refusing it as a
    // replay and losing verified bytes.
    let f = Farm::new("recover");
    let (ok, _, err) = f.cli(&["status", "--job", "x", "--server", "127.0.0.1:1"]);
    assert!(!ok && err.contains("bad-backend"), "{err}");
    f.submit("crash");
    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "succeeded"
    );
    let rec_path = f.dir.join("state/records/job-000001.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["job"]["state"] = json!("running");
    rec["job"]["attempts"][0]["outcome"] = Value::Null;
    rec["job"]["attempts"][0]["reason"] = Value::Null;
    // Timings land with the terminal save the crash never made, and an
    // open attempt may not carry them.
    rec["job"]["attempts"][0]
        .as_object_mut()
        .unwrap()
        .remove("timings");
    rec["job"]["artifacts"] = json!([]);
    rec["job"]["missing_outputs"] = json!([]);
    rec["job"]["result_reason"] = Value::Null;
    rec["job"]["exit_code"] = Value::Null;
    rec["upload"]["state"] = json!("verified");
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2);

    // An unconfirmed submission may be a live schedd job, and here it
    // is one: cancel adopts it by FarmdJobId first and then really
    // cancels it, never a terminal "cancelled" hiding it. The
    // zero-match refusal is adoption's own test below.
    f.submit("lost-id");
    let rec_path = f.dir.join("state/records/job-000002.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["cluster"] = Value::Null;
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    assert_eq!(
        f.ok(&["cancel", "--job", "job-000002"])["job"]["state"],
        "cancelled"
    );
    assert!(f.record("job-000002")["cluster"].is_number());
    let removed = f.fake()["jobs"]
        .as_object()
        .unwrap()
        .values()
        .filter(|j| j["id"] == "job-000002" && j["status"] == 3)
        .count();
    assert_eq!(removed, 1, "the adopted job was not removed");
}

#[test]
fn unknown_starts_run_nothing() {
    // B2: a missing, malformed, negative, overflowing or ambiguous
    // NumJobStarts is could-not-run by name, never generation 1.
    // Zero is none of those: it is the proven first start, below.
    // Over the 1 MiB cap the duplicate sits past the truncation point:
    // a capped read alone would see one valid count and run.
    let oversize = format!(
        "NumJobStarts = 1\n{}\nNumJobStarts = 1\n",
        "#".repeat(1 << 20)
    );
    for (name, ad) in [
        ("absent", None),
        ("no-count", Some("JobStatus = 2\nNumShadowStarts = 1\n")),
        ("junk", Some("NumJobStarts = soon\n")),
        ("negative", Some("NumJobStarts = -1\n")),
        ("overflow", Some("NumJobStarts = 18446744073709551615\n")),
        ("twice", Some("NumJobStarts = 1\nNumJobStarts = 1\n")),
        ("oversize", Some(oversize.as_str())),
    ] {
        let f = Farm::new(name);
        f.submit(name);
        f.run_wrapper_ad("job-000001", ad);
        assert!(
            !f.dir.join("scratch-job-000001/farmd-attempt").exists(),
            "{name}: profile ran"
        );
        f.schedd("job-000001", 4, 1);
        let st = f.ok(&["status", "--job", "job-000001"]);
        assert_eq!(st["job"]["state"], "could_not_run", "{name}: {st}");
        assert!(
            st["job"]["result_reason"]
                .as_str()
                .unwrap()
                .contains("job-starts-unknown"),
            "{name}: {st}"
        );
    }
}

#[test]
fn prior_starts_are_the_generation() {
    // Captured live on HTCondor 26.1.0 and 25.0.15 alike, schedd ad
    // and starter .job.ad both: NumJobStarts is 0 throughout the
    // first start, 1 throughout the second, counted only when a
    // start ends (hold, removal, completion). No version changed
    // it; farmd read the prior count as the generation itself, so
    // its fail-closed wrapper refused every first start.
    let f = Farm::new("prior");
    f.submit("restart");
    f.schedd("job-000001", 2, 0);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "running", "{st}");
    assert_eq!(st["job"]["attempts"][0]["generation"], 1, "{st}");
    assert_eq!(st["job"]["attempts"][0]["worker"], "ep1", "{st}");
    // Evicted back to the queue: that start has ended, and is counted.
    f.schedd("job-000001", 1, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(st["job"]["attempts"][0]["outcome"], "lease_expired", "{st}");
    f.schedd("job-000001", 2, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["attempts"][1]["generation"], 2, "{st}");
    f.run_wrapper("job-000001", 1);
    // Output transfer before the schedd counts this start must not
    // close or renumber the live attempt; completion settles it.
    f.schedd("job-000001", 6, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 2, "{st}");
    assert_eq!(st["job"]["attempts"][1]["generation"], 2, "{st}");
    assert_eq!(st["job"]["attempts"][1]["outcome"], Value::Null, "{st}");
    f.schedd("job-000001", 4, 2);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(st["job"]["attempts"][1]["outcome"], "succeeded", "{st}");
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2, "{st}");

    // First seen in transfer with the start already counted: the
    // same generation, never one past it.
    f.submit("transfer");
    f.run_wrapper("job-000002", 0);
    f.schedd("job-000002", 6, 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["attempts"][0]["generation"], 1, "{st}");
    f.schedd("job-000002", 4, 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 1, "{st}");
}

#[test]
fn exiting_window_poll_never_wedges_the_record() {
    // Live on 26.1.0 (farm registry R0): a start's exit is visible
    // for ~2 s as JobStatus=2 with NumJobStarts already incremented
    // and ExitCode set, before idle/completed -- the same ad a live
    // next start presents, stale ExitCode included. The landed
    // mapping opened generation 2 for the exiting box, idle closed
    // it lease_expired, the real generation 2 then had no open
    // attempt, and every later save failed validation: the job
    // succeeded while the record stayed queued [(2, ep2,
    // lease_expired)] for the remaining 240 s. Ended states must
    // roll the phantom back, and that wedged shape must recover.
    let f = Farm::new("exiting");
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.backend).unwrap()).unwrap();
    cfg["inventory"] = json!(["ep1", "ep2"]);
    std::fs::write(&f.backend, cfg.to_string()).unwrap();
    let shapes = |st: &Value| {
        Value::Array(
            st["job"]["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| json!([a["generation"], a["worker"], a["outcome"]]))
                .collect(),
        )
    };
    let status = |id: &str| f.ok(&["status", "--job", id]);

    // The R0 sequence: first poll in the exiting window (the cold
    // box returned 75), requeue, the real second start elsewhere.
    f.submit("retry");
    f.schedd_at("job-000001", 2, 1, "ep2", 75);
    let st = status("job-000001");
    assert_eq!(st["job"]["state"], "running", "{st}");
    f.schedd_at("job-000001", 1, 1, "ep2", 75);
    let st = status("job-000001");
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(shapes(&st), json!([[1, "ep2", "lease_expired"]]), "{st}");
    // Live generation 2 presents the identical starts/ExitCode.
    f.schedd_at("job-000001", 2, 1, "ep1", 75);
    let st = status("job-000001");
    assert_eq!(
        shapes(&st),
        json!([[1, "ep2", "lease_expired"], [2, "ep1", null]]),
        "{st}"
    );
    f.run_wrapper("job-000001", 1);
    f.schedd_at("job-000001", 4, 2, "ep1", 0);
    let st = status("job-000001");
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(
        shapes(&st),
        json!([[1, "ep2", "lease_expired"], [2, "ep1", "succeeded"]]),
        "{st}"
    );
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2, "{st}");

    // Exiting straight to completed, the first start already on
    // record: no phantom generation, no stale-generation failure.
    f.submit("direct");
    f.schedd_at("job-000002", 2, 0, "ep1", 0);
    assert_eq!(status("job-000002")["job"]["state"], "running");
    f.run_wrapper("job-000002", 0);
    f.schedd_at("job-000002", 2, 1, "ep1", 0);
    assert_eq!(status("job-000002")["job"]["state"], "running");
    f.schedd_at("job-000002", 4, 1, "ep1", 0);
    let st = status("job-000002");
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(shapes(&st), json!([[1, "ep1", "succeeded"]]), "{st}");
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2, "{st}");

    // A record already wedged by the landed mapping -- queued
    // [(2, ep2, lease_expired)] -- reopens on the real start, on
    // that start's box, and finishes.
    f.submit("wedged");
    f.schedd_at("job-000003", 2, 0, "ep2", 0);
    assert_eq!(status("job-000003")["job"]["state"], "running");
    let rec_path = f.dir.join("state/records/job-000003.json");
    let mut rec: Value =
        serde_json::from_str(&std::fs::read_to_string(&rec_path).unwrap()).unwrap();
    rec["job"]["state"] = json!("queued");
    rec["job"]["attempts"][0]["generation"] = json!(2);
    rec["job"]["attempts"][0]["outcome"] = json!("lease_expired");
    rec["job"]["attempts"][0]["reason"] =
        json!("attempt ended without a result; the job was rescheduled");
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    f.schedd_at("job-000003", 2, 1, "ep1", 75);
    let st = status("job-000003");
    assert_eq!(st["job"]["state"], "running", "{st}");
    assert_eq!(shapes(&st), json!([[2, "ep1", null]]), "{st}");
    f.run_wrapper("job-000003", 1);
    f.schedd_at("job-000003", 4, 2, "ep1", 0);
    let st = status("job-000003");
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(shapes(&st), json!([[2, "ep1", "succeeded"]]), "{st}");

    // Held and removed settle the phantom the same way.
    f.submit("held-removed");
    f.schedd_at("job-000004", 2, 1, "ep2", 75);
    assert_eq!(status("job-000004")["job"]["state"], "running");
    f.schedd_at("job-000004", 5, 1, "ep2", 75);
    let st = status("job-000004");
    assert_eq!(shapes(&st), json!([[1, "ep2", null]]), "{st}");
    f.schedd_at("job-000004", 3, 1, "ep2", 75);
    let st = status("job-000004");
    assert_eq!(st["job"]["state"], "aborted", "{st}");
    assert_eq!(shapes(&st), json!([[1, "ep2", "aborted"]]), "{st}");
}

#[test]
fn inventory_is_required_and_an_ambiguous_node_is_dropped_and_named() {
    // Live on 26.1.0 (farm registry R0): collector identity is
    // self-asserted, and a hand-inserted ad claiming a listed node
    // with inflated capacity owned `queue` through biggest-ad-wins,
    // while the negotiator skipped it and the real box ran the job.
    // So the view drops a node whose ads do not all share one `Name`
    // root and names it, ambiguity is never an error, and there is
    // no empty-inventory discovery mode to fall back to.
    let inflated = |name: Option<&str>, node: &str| {
        let mut ad = startd_ad(name, node);
        ad["Cpus"] = json!(999);
        ad["TotalCpus"] = json!(999);
        ad
    };

    // Empty and absent both refuse by the inventory's own name, for
    // health as for a client verb: no verb reads a refused config.
    let f = Farm::new("inventory");
    for inventory in [Some(json!([])), None] {
        f.set_inventory(inventory);
        for args in [&["queue"][..], &["health"][..]] {
            let (ok, _, err) = f.cli(args);
            assert!(
                !ok && err.contains("bad-config: inventory is empty"),
                "{args:?}: {err}"
            );
        }
    }

    // The impersonator inside the inventory: no record for ep1, the
    // node named, no root or claimed capacity beside the name, and
    // neither the queue nor a submit held hostage to one inserted
    // ad (the only node ambiguous is the no-veto case).
    let f = Farm::new("ambiguous");
    f.set_ads(json!([
        startd_ad(Some("slot1@ep"), "ep1"),
        inflated(Some("slot1@fake"), "ep1"),
    ]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "{q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "{q}");
    assert!(!q.to_string().contains("slot1@fake"), "{q}");
    let body = f.submit("despite-the-fake");
    assert_eq!(body["workers_registered"], 0, "{body}");
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    assert!(sub.contains("member(FarmNode, {\"ep1\"})"), "{sub}");
    let q = f.ok(&["queue"]);
    assert_eq!(q["jobs"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["jobs"][0]["job"]["state"], "queued", "{q}");
    assert_eq!(q["workers"], json!([]), "{q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "{q}");

    // The honest collapse control, without which the case above
    // passes vacuously if the root parse splits real slots: a
    // partitionable slot and its claimed dynamic slot share a root
    // (the suffix after the last `@`), totals come from the
    // partitionable slot, the claimed slot is counted running, and
    // the empty list is present rather than omitted. The dynamic
    // slot comes last with equal totals and different profiles, so
    // the old biggest-ad tie-break would have let collector order
    // pick it.
    let f = Farm::new("collapse");
    let mut partitionable = startd_ad(Some("slot1@ep"), "ep1");
    partitionable["Cpus"] = json!(2);
    let mut dynamic = startd_ad(Some("slot1_1@ep"), "ep1");
    dynamic["PartitionableSlot"] = json!(false);
    dynamic["State"] = json!("Claimed");
    dynamic["FarmProfiles"] = json!("other:soak:background:host");
    dynamic["FarmLabels"] = json!("other");
    f.set_ads(json!([partitionable, dynamic]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["workers"][0]["id"], "ep1", "{q}");
    assert_eq!(q["workers"][0]["ad"]["cpus"], 4, "{q}");
    assert_eq!(q["workers"][0]["ad"]["memory_bytes"], 8192u64 << 20, "{q}");
    assert_eq!(q["workers"][0]["ad"]["free_cpus"], 2, "{q}");
    assert_eq!(q["workers"][0]["ad"]["running"], 1, "{q}");
    assert_eq!(q["workers"][0]["ad"]["profiles"][0]["name"], "check", "{q}");
    assert_eq!(q["workers"][0]["ad"]["labels"], json!(["linux"]), "{q}");
    assert_eq!(q["ambiguous_nodes"], json!([]), "{q}");
    // The last `@`, not the first.
    let mut nested = startd_ad(Some("slot2@nested@ep"), "ep1");
    nested["PartitionableSlot"] = json!(false);
    f.set_ads(json!([startd_ad(Some("slot1@ep"), "ep1"), nested,]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["ambiguous_nodes"], json!([]), "{q}");

    // A missing or malformed `Name` beside an honest ad counts
    // against the node: ignored, the inflated ad would either win
    // the view or leave the operator hearing nothing about it.
    for name in [
        None,
        Some(json!("")),
        Some(json!("slot1")),
        Some(json!("@ep")),
        Some(json!("slot1@")),
        Some(json!(7)),
    ] {
        let mut bad = inflated(None, "ep1");
        if let Some(name) = &name {
            bad["Name"] = name.clone();
        }
        f.set_ads(json!([startd_ad(Some("slot1@ep"), "ep1"), bad]));
        let q = f.ok(&["queue"]);
        assert_eq!(q["workers"], json!([]), "{name:?}: {q}");
        assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "{name:?}: {q}");
    }

    // Two nodes: ambiguous names sorted whatever order the config
    // and the collector use, and the honest node beside an ambiguous
    // one is still shown and fittable.
    let f = Farm::new("two-nodes");
    f.set_inventory(Some(json!(["ep2", "ep1"])));
    f.set_ads(json!([
        startd_ad(Some("slot1@two"), "ep2"),
        inflated(Some("slot1@fake"), "ep2"),
        startd_ad(Some("slot1@one"), "ep1"),
        inflated(Some("slot1@fake"), "ep1"),
    ]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "{q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1", "ep2"]), "{q}");
    f.set_ads(json!([
        startd_ad(Some("slot1@two"), "ep2"),
        startd_ad(Some("slot1@one"), "ep1"),
        inflated(Some("slot1@fake"), "ep1"),
    ]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["workers"][0]["id"], "ep2", "{q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "{q}");
    assert_eq!(f.submit("fits-elsewhere")["workers_registered"], 1);

    // The blocking case a fittable survivor evades: ep1 is the only
    // node that fits (the honest ad carries `linux`) and one inserted
    // ad makes it ambiguous, while honest ep2 does not fit. Judging
    // fit on the survivors alone refused this `no-worker-can-fit`,
    // so the inserted ad bought exactly the submit denial of service
    // the design rejects. Control first, without which the submit
    // below passes vacuously if ep2 fits after all: ep2 alone, no
    // ambiguity, refuses by name.
    let mut nonfitting = startd_ad(Some("slot1@two"), "ep2");
    nonfitting["FarmLabels"] = json!("other");
    f.set_ads(json!([nonfitting.clone()]));
    let (ok, _, err) = f.submit_raw("nonfitting-alone");
    assert!(!ok && err.contains("no-worker-can-fit"), "{err}");
    f.set_ads(json!([
        nonfitting,
        startd_ad(Some("slot1@one"), "ep1"),
        inflated(Some("slot1@fake"), "ep1"),
    ]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["workers"][0]["id"], "ep2", "{q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "{q}");
    // Health drops the ambiguous node from its counts too, unnamed:
    // one worker, ep2, not two and not the inflated claim. Exit may
    // be degraded (2), so the JSON is read, not the status.
    let (_, out, err) = f.cli(&["health"]);
    let h: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("health: {err} {out}"));
    assert_eq!(h["backend"]["reachable"], true, "{h}");
    assert_eq!(h["workers"]["total"], 1, "{h}");
    assert_eq!(h["workers"]["items"].as_array().unwrap().len(), 1, "{h}");
    assert_eq!(h["workers"]["items"][0]["id"], "ep2", "{h}");
    let body = f.submit("ambiguous-fits-honest-does-not");
    assert_eq!(body["workers_registered"], 1, "{body}");
    assert_eq!(body["job"]["state"], "queued", "{body}");
    // Still bounded by the inventory, never widened by the ambiguity.
    let sub = std::fs::read_to_string(
        f.dir
            .join("state/spool")
            .join(body["job"]["id"].as_str().unwrap())
            .join("job.sub"),
    )
    .unwrap();
    assert!(
        sub.contains("member(FarmNode, {\"ep2\", \"ep1\"})"),
        "{sub}"
    );
}

fn attempt_shapes(st: &Value) -> Value {
    Value::Array(
        st["job"]["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| json!([a["generation"], a["outcome"]]))
            .collect(),
    )
}

#[test]
fn setup_fault_retries_then_succeeds_same_cluster() {
    // #3068 htcondor-setup-retry. The fake applies the manual's
    // max_retries restart count to the fields it parsed from the
    // emitted job.sub; HTCondor's own evaluation is not proven here.
    let f = Farm::new("setup-retry");
    f.arm_veto();
    f.submit("retry");
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    for want in [
        "max_retries = 2\n", // default max_attempts 3, minus the first start
        "success_exit_code = 0\n",
        "periodic_remove = (NumJobStarts > 3)\n",
        "leave_in_queue = true\n",
        "member(FarmNode, {\"ep1\"})",
    ] {
        assert!(sub.contains(want), "{want:?} not in:\n{sub}");
    }
    assert!(
        !sub.contains("periodic_release"),
        "held is operator-owned:\n{sub}"
    );
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.schedd("job-000001", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "running"
    );
    assert_eq!(f.run_wrapper("job-000001", 0), 75);
    f.exit_start("job-000001", 75);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    assert!(
        st["job"]["attempts"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("vetoed"),
        "{st}"
    );
    std::fs::remove_file(f.dir.join("veto")).unwrap();
    f.schedd("job-000001", 2, 1);
    assert_eq!(f.run_wrapper("job-000001", 1), 0);
    f.exit_start("job-000001", 0);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "succeeded"]]),
        "{st}"
    );
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2, "{st}");
    assert_eq!(
        f.fake()["jobs"].as_object().unwrap().len(),
        1,
        "one condor_submit"
    );

    // Missed idle poll: running g1, then running g2 with g1's result
    // still in the spool. The reason survives, no phantom or wedge.
    f.submit("missed-idle");
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.schedd("job-000002", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000002"])["job"]["state"],
        "running"
    );
    f.exit_start("job-000002", f.run_wrapper("job-000002", 0));
    f.schedd("job-000002", 2, 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, null]]),
        "{st}"
    );
    assert!(
        st["job"]["attempts"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("vetoed"),
        "{st}"
    );
    std::fs::remove_file(f.dir.join("veto")).unwrap();
    f.exit_start("job-000002", f.run_wrapper("job-000002", 1));
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 2, "{st}");
}

#[test]
fn setup_exhaustion_and_ran_and_failed_terminal() {
    let f = Farm::new("setup-exhaust");
    f.arm_veto();
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.submit_attempts("twice", "2");
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    assert!(sub.contains("max_retries = 1\n"), "{sub}");
    assert!(
        sub.contains("periodic_remove = (NumJobStarts > 2)\n"),
        "{sub}"
    );
    for prior in [0, 1] {
        f.schedd("job-000001", 2, prior);
        f.exit_start("job-000001", f.run_wrapper("job-000001", prior));
        let _ = f.ok(&["status", "--job", "job-000001"]);
    }
    let j = f.fake()["jobs"]["41"].clone();
    assert_eq!(
        (j["status"].clone(), j["starts"].clone()),
        (json!(4), json!(2)),
        "no third start: {j}"
    );
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "could_not_run"]]),
        "{st}"
    );
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("vetoed"),
        "{st}"
    );

    // Ran and failed, and timed out: wrapper exit 0, one start each,
    // whatever attempts remain.
    std::fs::remove_file(f.dir.join("veto")).unwrap();
    std::fs::write(f.dir.join("work.sh"), "#!/bin/sh\necho ran\nexit 7\n").unwrap();
    f.submit("failed");
    f.schedd("job-000002", 2, 0);
    f.exit_start("job-000002", f.run_wrapper("job-000002", 0));
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "failed", "{st}");
    assert_eq!(st["job"]["exit_code"], 7, "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "failed"]]), "{st}");
    std::fs::write(f.dir.join("work.sh"), "#!/bin/sh\nsleep 10\n").unwrap();
    f.ok(&[
        "submit",
        "--idempotency-key",
        "slow",
        "--profile",
        "check",
        "--class",
        "ci",
        "--timeout-secs",
        "1",
        "--output",
        "out.txt",
    ]);
    f.schedd("job-000003", 2, 0);
    f.exit_start("job-000003", f.run_wrapper("job-000003", 0));
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "failed", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("timeout"),
        "{st}"
    );
    assert_eq!(attempt_shapes(&st), json!([[1, "failed"]]), "{st}");
}

#[test]
fn periodic_remove_race_and_cancel_between_attempts() {
    let f = Farm::new("setup-race");
    f.arm_veto();
    // Removed past the max, nobody cancelled: exhaustion.
    f.submit_attempts("race", "2");
    f.schedd("job-000001", 3, 3);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("attempts-exhausted"),
        "{st}"
    );
    // Removed at the max is an operator condor_rm for all farmd
    // knows; cancel-requested past the max is a cancel. Both aborted.
    f.submit_attempts("at-max", "2");
    f.schedd("job-000002", 3, 2);
    assert_eq!(
        f.ok(&["status", "--job", "job-000002"])["job"]["state"],
        "aborted"
    );
    f.submit_attempts("cancel-race", "2");
    f.schedd("job-000003", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000003"])["job"]["state"],
        "running"
    );
    assert_eq!(
        f.ok(&["cancel", "--job", "job-000003"])["job"]["cancel_requested"],
        true
    );
    f.schedd("job-000003", 3, 3);
    assert_eq!(
        f.ok(&["status", "--job", "job-000003"])["job"]["state"],
        "aborted"
    );

    // Cancel while idle between attempts wins over the requeue, and
    // the terminal record never re-queries.
    f.submit("between");
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.schedd("job-000004", 2, 0);
    f.exit_start("job-000004", f.run_wrapper("job-000004", 0));
    assert_eq!(
        f.ok(&["status", "--job", "job-000004"])["job"]["state"],
        "queued"
    );
    assert_eq!(
        f.ok(&["cancel", "--job", "job-000004"])["job"]["state"],
        "cancelled"
    );
    f.schedd("job-000004", 2, 1);
    assert_eq!(
        f.ok(&["status", "--job", "job-000004"])["job"]["state"],
        "cancelled"
    );
}

#[test]
fn stale_early_unknown_and_held_retry_edges() {
    let f = Farm::new("setup-edges");
    f.arm_veto();
    // Final start produced no result, generation 1's still in the
    // spool: missing for this start, never failed, no stale log/CAS.
    f.submit_attempts("stale", "2");
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.schedd("job-000001", 2, 0);
    f.exit_start("job-000001", f.run_wrapper("job-000001", 0));
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "queued"
    );
    std::fs::remove_file(f.dir.join("veto")).unwrap();
    f.schedd("job-000001", 4, 2);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("wrapper-result-missing"),
        "{st}"
    );
    assert_eq!(st["job"]["log_bytes"], 0, "{st}");
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 2, "{st}");
    assert_eq!(
        std::fs::read_dir(f.dir.join("state/cas/objects"))
            .unwrap()
            .count(),
        0
    );

    // Early wrapper error (corrupt envelope): no result, but the
    // three declared files and a nonzero exit, so it retries.
    f.submit_attempts("early", "2");
    let envelope = f.dir.join("state/spool/job-000002/farmd-job.json");
    let saved = std::fs::read(&envelope).unwrap();
    std::fs::write(&envelope, "{").unwrap();
    f.schedd("job-000002", 2, 0);
    let code = f.run_wrapper("job-000002", 0);
    assert_eq!(code, 1);
    f.exit_start("job-000002", code);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(attempt_shapes(&st), json!([[1, "lease_expired"]]), "{st}");
    std::fs::write(&envelope, saved).unwrap();
    f.schedd("job-000002", 2, 1);
    f.exit_start("job-000002", f.run_wrapper("job-000002", 1));
    assert_eq!(
        f.ok(&["status", "--job", "job-000002"])["job"]["state"],
        "succeeded"
    );

    // Unknown starts runs nothing each time and retries bounded.
    f.submit_attempts("unknown", "2");
    for prior in [0, 1] {
        f.schedd("job-000003", 2, prior);
        f.exit_start("job-000003", f.run_wrapper_ad("job-000003", None));
        let _ = f.ok(&["status", "--job", "job-000003"]);
        assert!(!f.dir.join("scratch-job-000003/farmd-attempt").exists());
    }
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("job-starts-unknown"),
        "{st}"
    );
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 2, "{st}");

    // A missing declared output (no farmd wrapper, a killed one)
    // holds on a real schedd by the manual; hand-moved here, named,
    // operator-owned -- the fake does not claim an idle retry.
    f.submit("held-missing");
    let mut d = f.fake();
    for (_, j) in d["jobs"].as_object_mut().unwrap() {
        if j["id"] == "job-000004" {
            j["status"] = json!(5);
            j["starts"] = json!(1);
            j["hold"] = json!("transfer output: farmd-result.json missing");
        }
    }
    std::fs::write(f.dir.join("fake.json"), d.to_string()).unwrap();
    let st = f.ok(&["status", "--job", "job-000004"]);
    assert_eq!(st["job"]["state"], "running", "{st}");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("held: transfer output"),
        "{st}"
    );
}

#[test]
fn unconfirmed_submit_adopts_by_farmd_job_id_or_refuses_by_name() {
    // A repeat used to return duplicate success for a job that might
    // not exist, because the idempotency lookup never looked at the
    // cluster. Every read or repeat of an unconfirmed record now asks
    // the schedd by FarmdJobId: one match adopts, none refuses a
    // repeat with the stored reason, several refuse outright.
    let f = Farm::new("adoption");
    let mut d = f.fake();
    d["submit_mode"] = json!("lose-id");
    f.set_fake(&d);
    let (ok, _, err) = f.submit_raw("landed");
    assert!(!ok && err.contains("scheduler-submit-unconfirmed"), "{err}");
    assert_eq!(f.fake()["jobs"].as_object().unwrap().len(), 1);
    assert_eq!(f.record("job-000001")["cluster"], Value::Null);
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("submit_mode");
    f.set_fake(&d);
    // The job is really running, so the repeat adopts it and says so
    // rather than handing back the stale queued record.
    f.schedd("job-000001", 2, 0);
    let again = f.submit("landed");
    assert_eq!(again["duplicate"], true, "{again}");
    assert_eq!(again["job"]["state"], "running", "{again}");
    let rec = f.record("job-000001");
    assert_eq!(rec["cluster"], 41, "{rec}");
    assert_eq!(rec["proc_id"], 0, "{rec}");
    assert_eq!(rec["submit_error"], Value::Null, "{rec}");
    assert_eq!(
        f.fake()["jobs"].as_object().unwrap().len(),
        1,
        "no resubmit"
    );

    // Adoption through a plain read, and through cancel.
    let mut d = f.fake();
    d["submit_mode"] = json!("lose-id");
    f.set_fake(&d);
    assert!(!f.submit_raw("read-me").0);
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("submit_mode");
    f.set_fake(&d);
    f.schedd("job-000002", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000002"])["job"]["state"],
        "running"
    );
    assert!(f.record("job-000002")["cluster"].is_number());

    // Zero matches. The schedd refused outright here, but farmd
    // cannot tell that apart from a job that ran and was purged, or
    // a transaction that has not landed yet, so the repeat refuses
    // with the stored reason instead of resubmitting or succeeding.
    let mut d = f.fake();
    d["submit_mode"] = json!("refuse");
    f.set_fake(&d);
    let (ok, _, err) = f.submit_raw("never");
    assert!(!ok && err.contains("scheduler-submit-unconfirmed"), "{err}");
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("submit_mode");
    f.set_fake(&d);
    let before = f.fake()["jobs"].as_object().unwrap().len();
    let (ok, out, err) = f.submit_raw("never");
    assert!(!ok, "unconfirmed repeat succeeded: {out}");
    assert!(err.contains("scheduler-submit-unconfirmed"), "{err}");
    assert!(
        err.contains("schedd refused the transaction"),
        "stored reason: {err}"
    );
    assert!(
        err.contains("new idempotency key"),
        "operator guidance: {err}"
    );
    assert_eq!(
        f.fake()["jobs"].as_object().unwrap().len(),
        before,
        "auto-resubmit"
    );
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("submission not confirmed"),
        "{st}"
    );
    let (ok, _, err) = f.cli(&["cancel", "--job", "job-000003"]);
    assert!(!ok && err.contains("scheduler-submit-unconfirmed"), "{err}");
    assert!(err.contains("schedd refused the transaction"), "{err}");
    // A changed body still conflicts by its own name, unconfirmed or not.
    let (ok, _, err) = f.cli(&[
        "submit",
        "--idempotency-key",
        "never",
        "--profile",
        "check",
        "--output",
        "other.txt",
    ]);
    assert!(!ok && err.contains("idempotency-conflict"), "{err}");

    // Several matches: no winner gets picked, on any verb, and the
    // record stays unconfirmed until the operator settles the schedd.
    let mut d = f.fake();
    d["submit_mode"] = json!("lose-id");
    f.set_fake(&d);
    assert!(!f.submit_raw("twins").0);
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("submit_mode");
    let twin = d["jobs"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["id"] == "job-000004")
        .unwrap()
        .clone();
    d["jobs"]["97"] = twin;
    f.set_fake(&d);
    for args in [
        vec!["status", "--job", "job-000004"],
        vec!["cancel", "--job", "job-000004"],
        vec!["queue"],
    ] {
        let (ok, _, err) = f.cli(&args);
        assert!(
            !ok && err.contains("scheduler-ambiguous-submission"),
            "{args:?}: {err}"
        );
        assert!(err.contains("2 schedd jobs"), "{args:?}: {err}");
    }
    let (ok, _, err) = f.submit_raw("twins");
    assert!(
        !ok && err.contains("scheduler-ambiguous-submission"),
        "{err}"
    );
    assert_eq!(f.record("job-000004")["cluster"], Value::Null);
    let mut d = f.fake();
    d["jobs"].as_object_mut().unwrap().remove("97");
    f.set_fake(&d);
    assert_eq!(
        f.ok(&["status", "--job", "job-000004"])["job"]["state"],
        "queued"
    );
    assert!(
        f.record("job-000004")["cluster"].is_number(),
        "adopts once settled"
    );

    // A confirmed job with a twin elsewhere is the same refusal, not
    // a quiet reconcile of the recorded one: both write one spool.
    let mut d = f.fake();
    let twin = d["jobs"]
        .as_object()
        .unwrap()
        .values()
        .find(|j| j["id"] == "job-000001")
        .unwrap()
        .clone();
    d["jobs"]["98"] = twin;
    f.set_fake(&d);
    let (ok, _, err) = f.cli(&["status", "--job", "job-000001"]);
    assert!(
        !ok && err.contains("scheduler-ambiguous-submission"),
        "{err}"
    );
}

#[test]
fn spool_failure_records_its_reason() {
    // Spool errors used to propagate with `?`, so the durable record
    // kept no reason and later reads could only say that no schedd
    // job was recorded.
    let f = Farm::new("spool-failure");
    std::fs::create_dir_all(f.dir.join("state/spool")).unwrap();
    std::fs::set_permissions(f.dir.join("state"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(f.dir.join("state/spool/job-000001"), "in the way").unwrap();
    let (ok, _, err) = f.submit_raw("blocked");
    assert!(!ok && err.contains("scheduler-submit-unconfirmed"), "{err}");
    assert!(err.contains("spool"), "{err}");
    let rec = f.record("job-000001");
    assert_eq!(rec["cluster"], Value::Null, "{rec}");
    assert!(
        rec["submit_error"].as_str().unwrap().contains("spool"),
        "{rec}"
    );
    assert!(f.fake()["jobs"].as_object().unwrap().is_empty());
    let (ok, _, err) = f.submit_raw("blocked");
    assert!(!ok && err.contains("scheduler-submit-unconfirmed"), "{err}");
    assert!(err.contains("spool"), "stored reason, not a blank: {err}");
}

#[test]
fn queue_asks_the_schedd_once_outside_the_lock() {
    // One batched constraint for every non-terminal job, terminal
    // records left out of it entirely. The fake counts invocations
    // and refuses the old positional shape, so a serial fallback
    // cannot pass this quietly.
    let f = Farm::new("batched");
    f.submit("done");
    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "succeeded"
    );
    f.submit("waiting");
    f.submit("working");
    f.schedd("job-000003", 2, 0);
    f.submit("held");
    let mut d = f.fake();
    for (_, j) in d["jobs"].as_object_mut().unwrap() {
        if j["id"] == "job-000004" {
            j["status"] = json!(5);
            j["hold"] = json!("transfer failure");
        }
    }
    f.set_fake(&d);
    let mut d = f.fake();
    d["submit_mode"] = json!("lose-id");
    f.set_fake(&d);
    assert!(!f.submit_raw("adopt-me").0);
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("submit_mode");
    f.set_fake(&d);
    f.schedd("job-000005", 2, 0);

    f.clear_calls();
    let q = f.ok(&["queue"]);
    let states: Vec<Value> = q["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| json!([j["job"]["id"], j["job"]["state"]]))
        .collect();
    assert_eq!(
        Value::Array(states),
        json!([
            ["job-000001", "succeeded"],
            ["job-000002", "queued"],
            ["job-000003", "running"],
            ["job-000004", "queued"],
            ["job-000005", "running"]
        ]),
        "{q}"
    );
    assert!(
        f.record("job-000005")["cluster"].is_number(),
        "queue adopts"
    );
    let calls = f.q_calls();
    assert_eq!(calls.len(), 1, "one condor_q for five jobs: {calls:?}");
    let args: Vec<&str> = calls[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let constraint = args[args.iter().position(|a| *a == "-constraint").unwrap() + 1];
    for id in ["job-000002", "job-000003", "job-000004", "job-000005"] {
        assert!(constraint.contains(id), "{id} not in {constraint}");
    }
    assert!(
        !constraint.contains("job-000001"),
        "terminal re-queried: {constraint}"
    );
    assert!(constraint.contains("ClusterId == "), "{constraint}");
    assert!(
        args.contains(&"-json") && args.contains(&"-attributes"),
        "{args:?}"
    );

    // A failed batch fails the whole verb by name, with nothing
    // reconciled first and no serial fallback to mask a schedd that
    // won't answer. Reads that need no ad still work.
    f.schedd("job-000003", 4, 1);
    let mut d = f.fake();
    d["fail_q"] = json!(true);
    f.set_fake(&d);
    f.clear_calls();
    let (ok, _, err) = f.cli(&["queue"]);
    assert!(!ok && err.contains("scheduler-unreachable"), "{err}");
    assert_eq!(f.q_calls().len(), 1, "no serial fallback");
    assert_eq!(
        f.record("job-000003")["job"]["state"],
        "running",
        "half-reconciled"
    );
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "succeeded",
        "a terminal record needs no schedd"
    );
    assert_eq!(
        f.submit("waiting")["duplicate"],
        true,
        "a confirmed repeat needs none"
    );
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("fail_q");
    f.set_fake(&d);
    assert_eq!(
        f.ok(&["status", "--job", "job-000003"])["job"]["state"],
        "could_not_run"
    );

    // The recorded cluster clause is what keeps this refusal: by
    // FarmdJobId alone, an ad that names somebody else would simply
    // look gone, and the job would terminalise on a lie.
    let mut d = f.fake();
    for (_, j) in d["jobs"].as_object_mut().unwrap() {
        if j["id"] == "job-000002" {
            j["id"] = json!("job-someone-else");
        }
    }
    f.set_fake(&d);
    let (ok, _, err) = f.cli(&["status", "--job", "job-000002"]);
    assert!(!ok && err.contains("scheduler-protocol"), "{err}");
    assert_eq!(f.record("job-000002")["job"]["state"], "queued");
}

#[test]
fn an_ad_fetched_before_the_lock_never_overwrites_a_newer_record() {
    // Fetching outside the lock only works if the answer is judged
    // against the record it was fetched for. The fake writes a record
    // while condor_q is in flight, which is exactly the window a
    // concurrent verb has.
    let f = Farm::new("race-changed");
    f.submit("moving");
    f.schedd("job-000001", 2, 0);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "running"
    );
    let running = f.record("job-000001");
    let mut queued = running.clone();
    queued["job"]["state"] = json!("queued");
    queued["job"]["attempts"] = json!([]);
    f.write_record("job-000001", &queued);
    // The ad this query returns is idle, and another verb records the
    // live start before the lock. Applying the stale ad would close
    // that attempt as a lost lease.
    f.schedd("job-000001", 1, 0);
    let mut d = f.fake();
    d["on_q"] = json!({"path": f.dir.join("state/records/job-000001.json"),
                       "text": running.to_string()});
    f.set_fake(&d);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "running", "{st}");
    assert_eq!(st["job"]["attempts"][0]["outcome"], Value::Null, "{st}");
    assert!(
        st["explain"].as_str().unwrap().contains("didn't reconcile"),
        "{st}"
    );
    // Cancel won't act on an ad it couldn't reconcile either.
    f.write_record("job-000001", &queued);
    let mut d = f.fake();
    d["on_q"] = json!({"path": f.dir.join("state/records/job-000001.json"),
                       "text": running.to_string()});
    f.set_fake(&d);
    let (ok, _, err) = f.cli(&["cancel", "--job", "job-000001"]);
    assert!(!ok && err.contains("scheduler-record-changed"), "{err}");

    // A job that turns terminal in the window keeps its terminal
    // record, whatever the fetched ad said.
    let f = Farm::new("race-terminal");
    f.submit("ending");
    f.schedd("job-000001", 2, 0);
    let mut cancelled = f.record("job-000001");
    cancelled["job"]["state"] = json!("cancelled");
    cancelled["job"]["cancel_requested"] = json!(true);
    cancelled["job"]["result_reason"] = json!("cancelled before claim");
    let mut d = f.fake();
    d["on_q"] = json!({"path": f.dir.join("state/records/job-000001.json"),
                       "text": cancelled.to_string()});
    f.set_fake(&d);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "cancelled"
    );

    // A job that appears in the window wasn't queried, so its missing
    // ad proves nothing. Treating it as gone would terminalise a job
    // whose schedd job nobody ever asked about.
    let f = Farm::new("race-new");
    f.submit("first");
    let mut newcomer = f.record("job-000001");
    newcomer["job"]["id"] = json!("job-000002");
    newcomer["job"]["sequence"] = json!(2);
    newcomer["job"]["spec"]["idempotency_key"] = json!("second");
    newcomer["cluster"] = json!(99);
    let mut d = f.fake();
    d["on_q"] = json!({"path": f.dir.join("state/records/job-000002.json"),
                       "text": newcomer.to_string()});
    f.set_fake(&d);
    let q = f.ok(&["queue"]);
    let second = q["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["job"]["id"] == "job-000002")
        .unwrap()
        .clone();
    assert_eq!(second["job"]["state"], "queued", "{q}");
    assert!(
        second["explain"]
            .as_str()
            .unwrap()
            .contains("didn't reconcile"),
        "{q}"
    );
    // The next read does ask about it, and only then is it gone.
    assert_eq!(
        f.ok(&["status", "--job", "job-000002"])["job"]["state"],
        "could_not_run"
    );
}

#[test]
fn the_upload_fence_comes_from_the_record_not_the_intent() {
    // promote_upload built the fenced attempt from intent.generation
    // and reported that same value as current, so both checks compared
    // the worker's claim with itself. An intent naming generation 99
    // would have spent (job, 99) and promoted.
    let f = Farm::new("fence");
    f.submit("claim-g99");
    f.run_wrapper("job-000001", 0);
    let path = f.dir.join("state/spool/job-000001/farmd-result.json");
    let mut r: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(r["generation"], 1, "the result itself is current: {r}");
    r["upload"]["generation"] = json!(99);
    std::fs::write(&path, r.to_string()).unwrap();
    f.schedd("job-000001", 4, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "failed", "{st}");
    let reason = st["job"]["result_reason"].as_str().unwrap();
    assert!(reason.contains("stale-generation"), "{st}");
    assert!(reason.contains("generation 99, current 1"), "{st}");
    assert!(st["job"]["artifacts"].as_array().unwrap().is_empty());
    assert_eq!(
        std::fs::read_dir(f.dir.join("state/cas/objects"))
            .unwrap()
            .count(),
        0,
        "unfenced bytes reached the CAS"
    );
    assert!(
        !f.dir.join("state/upload-ledger.json").exists()
            || !std::fs::read_to_string(f.dir.join("state/upload-ledger.json"))
                .unwrap()
                .contains("99"),
        "generation 99 was spent"
    );

    // A restored verified upload gets the same fence, since receive()
    // never runs for one and its state alone would have promoted it.
    let f = Farm::new("fence-restored");
    f.submit("verified-g99");
    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    assert_eq!(
        f.ok(&["status", "--job", "job-000001"])["job"]["state"],
        "succeeded"
    );
    let mut rec = f.record("job-000001");
    rec["job"]["state"] = json!("running");
    rec["job"]["attempts"][0]["outcome"] = Value::Null;
    rec["job"]["attempts"][0]["reason"] = Value::Null;
    rec["job"]["attempts"][0]
        .as_object_mut()
        .unwrap()
        .remove("timings");
    rec["job"]["artifacts"] = json!([]);
    rec["job"]["result_reason"] = Value::Null;
    rec["job"]["exit_code"] = Value::Null;
    rec["upload"]["state"] = json!("verified");
    rec["upload"]["intent"]["generation"] = json!(99);
    f.write_record("job-000001", &rec);
    let path = f.dir.join("state/spool/job-000001/farmd-result.json");
    let mut r: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    r["upload"]["generation"] = json!(99);
    std::fs::write(&path, r.to_string()).unwrap();
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "failed", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("stale-generation"),
        "{st}"
    );
}

#[test]
fn wrapper_timings_reach_the_attempt_record() {
    // The wrapper discarded the materialisation timings it had just
    // measured. They now ride the result file into the attempt, in
    // the reference worker's shape: setup alone for a setup fault,
    // run and collection once those phases happen, none at all
    // before setup ran.
    let f = Farm::new("timings");
    f.submit("no-input");
    f.run_wrapper("job-000001", 0);
    f.schedd("job-000001", 4, 1);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    let t = &st["job"]["attempts"][0]["timings"];
    assert_eq!(t["cache"], "none", "{st}");
    assert_eq!(t["bundle_bytes"], 0, "{st}");
    for field in [
        "fetch_ms",
        "hash_ms",
        "clone_ms",
        "checkout_ms",
        "verify_ms",
        "run_ms",
        "collect_ms",
    ] {
        assert!(t[field].is_number(), "{field} missing: {st}");
    }
    // out.txt holds "hello job-000001\n", empty.txt holds nothing.
    assert_eq!(t["artifact_bytes"], 17, "{st}");
    assert!(
        st["job"]["attempts"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("setup cache=none"),
        "{st}"
    );

    // A real bundle, so the git phases are the wrapper's own numbers
    // and the cache word says an execute node has none.
    let repo = f.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("file.txt"), "exact-bytes\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let (commit, tree) = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "HEAD^{tree}"]),
    );
    git(&[
        "bundle",
        "create",
        f.dir.join("run.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    let bundle_bytes = std::fs::metadata(f.dir.join("run.bundle")).unwrap().len();
    let submit_bundle = |key: &str, tree: &str, max: &str| {
        f.ok(&[
            "submit",
            "--idempotency-key",
            key,
            "--profile",
            "check",
            "--class",
            "ci",
            "--bundle",
            f.dir.join("run.bundle").to_str().unwrap(),
            "--commit",
            &commit,
            "--tree",
            tree,
            "--max-attempts",
            max,
            "--output",
            "out.txt",
            "--output",
            "empty.txt",
        ])
    };
    submit_bundle("bundled", &tree, "3");
    f.run_wrapper("job-000002", 0);
    f.schedd("job-000002", 4, 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    let t = &st["job"]["attempts"][0]["timings"];
    assert_eq!(
        t["cache"], "off",
        "no bundle cache on an execute node: {st}"
    );
    assert_eq!(t["bundle_bytes"], bundle_bytes, "{st}");
    for field in [
        "fetch_ms",
        "hash_ms",
        "clone_ms",
        "checkout_ms",
        "verify_ms",
        "run_ms",
        "collect_ms",
        "artifact_bytes",
    ] {
        assert!(t[field].is_number(), "{field} missing: {st}");
    }

    // A setup fault keeps setup only, on the intermediate attempt a
    // requeue ingests as much as on the final one.
    submit_bundle("wrong-tree", &"0".repeat(40), "2");
    f.schedd("job-000003", 2, 0);
    f.exit_start("job-000003", f.run_wrapper("job-000003", 0));
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    let t = &st["job"]["attempts"][0]["timings"];
    assert_eq!(t["cache"], "off", "{st}");
    assert_eq!(t["bundle_bytes"], bundle_bytes, "{st}");
    assert!(
        t.get("run_ms").is_none() && t.get("collect_ms").is_none(),
        "{st}"
    );
    // A real starter gives the retry a fresh scratch; this harness
    // reuses one per job, so the attempt directory goes by hand.
    std::fs::remove_dir_all(f.dir.join("scratch-job-000003/farmd-attempt")).unwrap();
    f.schedd("job-000003", 2, 1);
    f.exit_start("job-000003", f.run_wrapper("job-000003", 1));
    let st = f.ok(&["status", "--job", "job-000003"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("checkout-verification"),
        "{st}"
    );
    assert!(
        st["job"]["attempts"][1]["timings"]["clone_ms"].is_number(),
        "{st}"
    );
    assert!(
        st["job"]["attempts"][1]["timings"].get("run_ms").is_none(),
        "{st}"
    );

    // A refusal before setup (a veto) keeps none, an old wrapper's
    // result without the field still parses, and absurd numbers from
    // an untrusted box drop rather than entering the record.
    f.arm_veto();
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.submit_attempts("vetoed", "1");
    f.exit_start("job-000004", f.run_wrapper("job-000004", 0));
    let st = f.ok(&["status", "--job", "job-000004"]);
    assert!(st["job"]["attempts"][0].get("timings").is_none(), "{st}");
    std::fs::remove_file(f.dir.join("veto")).unwrap();

    for (key, id, tamper) in [
        ("old-result", "job-000005", false),
        ("absurd", "job-000006", true),
    ] {
        f.submit(key);
        f.run_wrapper(id, 0);
        let path = f.dir.join("state/spool").join(id).join("farmd-result.json");
        let mut r: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        if tamper {
            r["timings"]["run_ms"] = json!(u64::MAX);
        } else {
            r.as_object_mut().unwrap().remove("timings");
        }
        std::fs::write(&path, r.to_string()).unwrap();
        f.schedd(id, 4, 1);
        let st = f.ok(&["status", "--job", id]);
        assert_eq!(st["job"]["state"], "succeeded", "{key}: {st}");
        assert!(
            st["job"]["attempts"][0].get("timings").is_none(),
            "{key}: {st}"
        );
        assert_eq!(
            st["job"]["artifacts"].as_array().unwrap().len(),
            2,
            "{key}: {st}"
        );
    }
}

#[test]
fn classification_is_bilateral_and_readiness_needs_an_address() {
    let f = Farm::new("tiers");
    // Undecided refuses before the record and before the schedd, and
    // an approval beside the wrong classification is a bad body.
    let (ok, _, err) = f.cli_raw(&[
        "submit",
        "--idempotency-key",
        "undecided",
        "--profile",
        "check",
    ]);
    assert!(!ok && err.contains("classification-undecided"), "{err}");
    assert!(
        !f.dir.join("state/records").exists()
            || std::fs::read_dir(f.dir.join("state/records"))
                .unwrap()
                .next()
                .is_none()
    );
    assert_eq!(f.fake()["jobs"].as_object().unwrap().len(), 0);
    for args in [
        vec![
            "submit",
            "--idempotency-key",
            "a",
            "--profile",
            "check",
            "--classification",
            "external-approved",
        ],
        vec![
            "submit",
            "--idempotency-key",
            "b",
            "--profile",
            "check",
            "--classification",
            "internal-only",
            "--approval-ref",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ],
        vec![
            "submit",
            "--idempotency-key",
            "c",
            "--profile",
            "check",
            "--classification",
            "external-approved",
            "--approval-ref",
            "ticket-123",
        ],
    ] {
        let (ok, _, err) = f.cli_raw(&args);
        assert!(!ok && err.contains("bad-spec"), "{args:?}: {err}");
    }

    // An approved-only ad can't fit internal work, and the same pool
    // takes approved work with its reference on the record.
    let mut ad = startd_ad(Some("slot1@ep"), "ep1");
    ad["FarmDataTier"] = json!("approved-only");
    f.set_ads(json!([ad]));
    let (ok, _, err) = f.submit_raw("internal");
    assert!(!ok && err.contains("no-worker-can-fit"), "{err}");
    let approved = f.ok(&[
        "submit",
        "--idempotency-key",
        "approved",
        "--profile",
        "check",
        "--classification",
        "external-approved",
        "--approval-ref",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "--output",
        "out.txt",
        "--output",
        "empty.txt",
    ]);
    assert_eq!(
        approved["job"]["spec"]["classification"],
        "external-approved"
    );
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    for want in [
        "member(FarmDataTier, {\"internal\", \"approved-only\"})",
        "+FarmClassification = \"external-approved\"",
        "+FailureFiles = \"farmd-result.json,farmd-job.log\"",
        "+FarmClass = \"ci\"",
    ] {
        assert!(sub.contains(want), "{want} not in:\n{sub}");
    }
    assert!(
        !sub.contains("aaaa"),
        "the approval reference reached the schedd:\n{sub}"
    );

    // The wrapper is the drift backstop: this box turned approved-only
    // after matching, so internal work runs nothing there.
    let mut ad = startd_ad(Some("slot1@ep"), "ep1");
    ad["FarmDataTier"] = json!("internal");
    f.set_ads(json!([ad]));
    f.submit("drift");
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    cfg["data_tier"] = json!("approved-only");
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    f.run_wrapper("job-000002", 0);
    f.schedd("job-000002", 4, 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("data-tier-refused"),
        "{st}"
    );

    // Readiness: a public ad without a CCB address, a static slot,
    // or no tier is named and never claimable, and pool-check says
    // which. A backfill shadow doesn't promise the host twice.
    let check = |f: &Farm| {
        let out = Command::new(BIN)
            .args(["htcondor", "pool-check", "--backend-config"])
            .arg(&f.backend)
            .output()
            .unwrap();
        (
            out.status.success(),
            serde_json::from_str::<Value>(&String::from_utf8(out.stdout).unwrap()).unwrap(),
        )
    };
    let mut bare = startd_ad(Some("slot1@ep"), "ep1");
    bare.as_object_mut().unwrap().remove("MyAddress");
    f.set_ads(json!([bare]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    assert_eq!(q["workers"][0]["ad"]["can_claim"], false, "{q}");
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["no-ccb-address"]),
        "{c}"
    );
    let mut shadow = startd_ad(Some("slot2@ep"), "ep1");
    shadow["SlotTypeId"] = json!(2);
    let mut primary = startd_ad(Some("slot1@ep"), "ep1");
    primary["Cpus"] = json!(1);
    f.set_ads(json!([primary, shadow]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["not_ready_nodes"], json!([]), "{q}");
    assert_eq!(q["workers"][0]["ad"]["free_cpus"], 1, "the shadow won: {q}");
    let (ok, c) = check(&f);
    assert!(ok && c["nodes"][0]["state"] == "ready", "{c}");
    assert_eq!(c["nodes"][0]["data_tier"], "internal");
    f.set_ads(json!([]));
    let (ok, c) = check(&f);
    assert!(!ok && c["nodes"][0]["state"] == "missing", "{c}");
    // The negotiator's bound, not a kinder one: three minutes dead
    // at a 120s staleness reads stale, and a static slot is named.
    let mut stale = startd_ad(Some("slot1@ep"), "ep1");
    stale["FarmCapacityObserved"] = json!(now_secs() - 180);
    f.set_ads(json!([stale]));
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["stale-capacity"]),
        "{c}"
    );
    let mut statik = startd_ad(Some("slot1@ep"), "ep1");
    statik["PartitionableSlot"] = json!(false);
    f.set_ads(json!([statik]));
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["no-partitionable-slot"]),
        "{c}"
    );
    // And it isn't capacity in the queue either. Every job requires a
    // partitionable or dynamic slot, so a legacy static ad was visible
    // but never usable; showing it as a worker let submit fit pass for
    // work that would queue forever beside an honest non-fitting node.
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "{q}");
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
}

#[test]
fn an_early_wrapper_error_still_leaves_its_declared_files() {
    let f = Farm::new("early");
    let scratch = f.dir.join("empty-scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let out = Command::new(BIN)
        .args(["htcondor", "wrapper", "--config"])
        .arg(&f.worker)
        .args(["--node", "ep1"])
        .current_dir(&scratch)
        .output()
        .unwrap();
    assert!(!out.status.success());
    for name in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
        assert!(scratch.join(name).exists(), "{name} landed nowhere");
    }
}

#[test]
fn malformed_transfers_do_not_wedge_the_launcher() {
    use std::io::{Read, Write};
    let f = Farm::new("malformed");
    // The launcher takes Podman work only, so give it a container
    // profile; the malformed scratches never reach a container.
    // The binary is missing on purpose: the readiness sweep probes
    // at startup, and it shouldn't judge this host's real store.
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    cfg["profiles"]["check"]["executor"] = json!({"kind": "podman",
        "image": format!("localhost/x@sha256:{}", "a".repeat(64)),
        // The manifest thread probes the runtime at startup, and
        // no fixture owes it a real one.
        "binary": "/nonexistent/farmd-fixture-podman"});
    cfg["slots"] = json!(2);
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    let root = f.dir.join("execute");
    std::fs::create_dir_all(&root).unwrap();
    let socket = f.dir.join("launcher/launcher.sock");
    let _launcher = Launcher(
        Command::new(BIN)
            .args(["htcondor", "launcher", "--config"])
            .arg(&f.worker)
            .args(["--node", "ep1", "--socket"])
            .arg(&socket)
            .args(["--execute-root"])
            .arg(&root)
            .spawn()
            .unwrap(),
    );
    for _ in 0..200 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let ask = |scratch: &Path| -> Value {
        std::fs::create_dir_all(scratch).unwrap();
        let mut s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
            .unwrap();
        let mut b = Vec::new();
        s.read_to_end(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    };
    // Two malformed transfers in a two-slot node, then a third: the
    // first two spawned nothing, so the third must reach the wrapper
    // rather than a quota refusal over an empty node.
    for name in ["a", "b", "c"] {
        let r = ask(&root.join(name));
        assert!(
            !r["err"]
                .as_str()
                .unwrap_or_default()
                .contains("launcher-quota"),
            "{name}: {r}"
        );
        assert!(root.join(name).join("farmd-nothing-spawned").exists());
    }
}

/// Custody through the real launcher and the real wrapper, with a
/// fake Podman and a one-slot node per case. The driver is Python
/// because the cases are process shapes fakes can't reach from an
/// assertion alone -- a SIGSTOPped launcher, a deleted scratch, a
/// SIGKILLed wrapper, failed final writes, and a legal output named
/// `gone: true`. Each case settles on the launcher log or its own
/// response, never on a sleep, so a hold can't pass on an attempt
/// that's merely still in flight.
#[test]
fn custody_holds_through_the_real_wrapper() {
    let f = Farm::new("custody");
    let driver = f.dir.join("custody_driver.py");
    std::fs::write(&driver, CUSTODY_DRIVER).unwrap();
    let out = Command::new("python3")
        .arg(&driver)
        .arg(BIN)
        .arg(f.dir.join("c"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "custody driver:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const CUSTODY_DRIVER: &str = r#"import json,os,pathlib,shutil,signal,socket,subprocess,sys,threading,time
BIN,BASE=sys.argv[1],pathlib.Path(sys.argv[2])
IMG="localhost/x@sha256:"+"a"*64
FAKE=r'''#!/usr/bin/env python3
import json,os,pathlib,signal,sys,time
D=pathlib.Path("%%D%%"); MODE="%%MODE%%"
a=sys.argv[1:]
while a[:1] in (["--root"],["--runroot"]): a=a[2:]
if a[:1]==["info"]:
 # The launcher's readiness sweep and manifest thread probe too, without a spawn risk;
 # slowinfo is about the wrapper's plan probes alone.
 if "slowinfo" in MODE and os.environ.get("FARMD_SPAWN_RISK") and not (D/"info-seen").exists():
  (D/"info-seen").write_text(""); time.sleep(2)
 print(json.dumps({"version":{"Version":"0-fake"},"host":{"arch":"amd64","cgroupVersion":"v2","cgroupControllers":["cpuset","cpu","memory","pids"],"security":{"rootless":True}},"store":{"graphRoot":"/fake","graphDriverName":"overlay"}}))
elif a[:2]==["image","inspect"]:
 print(json.dumps([{"Id":"sha256:"+"b"*64,"Architecture":"amd64","Os":"linux","Digest":"sha256:"+"a"*64,"Config":{},"Size":123,"RepoDigests":["localhost/x@sha256:"+"a"*64]}]))
elif a[:1]==["run"]:
 open(a[a.index("--cidfile")+1],"w").write("c"*64)
 (D/"run-pid").write_text(str(os.getpid()))
 q=os.getppid()
 for _ in range(6):
  if b"wrapper" in open(f"/proc/{q}/cmdline","rb").read(): break
  q=int([l for l in open(f"/proc/{q}/status") if l.startswith("PPid:")][0].split()[1])
 (D/"wrapper-pid").write_text(str(q))
 (D/"ran").write_text(" ".join(a))
 if "long" in MODE: time.sleep(120)
 else:
  work=[x for x in a if x.endswith(":/work:rw")][0][:-len(":/work:rw")]
  open(work+"/out.txt","w").write("fake\n"); print("guest-log")
elif a[:1]==["rm"] and "slowrm" in MODE: time.sleep(70)
elif a[:1] in (["stop"],["kill"]):
 (D/"stop-seen").write_text("")
 try: os.kill(int((D/"run-pid").read_text()),signal.SIGKILL)
 except Exception: pass
elif a[:2]==["container","inspect"]:
 if "proven" in MODE: print("Error: no such container"); sys.exit(1)
 print("[]")
'''
def envelope(s,outputs=None):
 s.mkdir(parents=True,exist_ok=True); (s/".job.ad").write_text("NumJobStarts = 0\n")
 job={"schema":"farmd/job/v1","id":"job-000001","sequence":1,"submitter":"me","body_sha256":"c"*64,
  "spec":{"idempotency_key":"job-000001","label":"job-000001","class":"ci","profile":"check","input":{"kind":"none"},
   "resources":{"cpus":1,"memory_bytes":1<<30,"disk_bytes":1000,"exclusive":False},
   "requirements":[],"timeout_secs":60,"max_attempts":2,"outputs":outputs or ["out.txt"],"classification":"internal-only"},
  "state":"queued","submitted_ms":1,"updated_ms":1,"attempts":[],"cancel_requested":False,"log_bytes":0,
  "log_truncated":False,"artifacts":[],"missing_outputs":[],"stale_rejections":[],"result_reason":None,"exit_code":None,"progress":None}
 (s/"farmd-job.json").write_text(json.dumps({"schema":"farmd/htcondor-transfer/v1","job":job,"log_cap_bytes":1048576,"upload_quota_bytes":1048576,"upload_quota_files":8}))
def wait(cond,what,deadline=90):
 t0=time.time()
 while time.time()-t0<deadline:
  if cond(): return
  time.sleep(.01)
 raise AssertionError(f"timed out waiting for {what}")
class Case:
 def __init__(self,name,mode):
  self.name=name; d=BASE/name; self.d=d
  shutil.rmtree(d,ignore_errors=True); (d/"execute").mkdir(parents=True)
  fake=d/"podman"; fake.write_text(FAKE.replace("%%D%%",str(d)).replace("%%MODE%%",mode)); fake.chmod(0o755)
  (d/"worker.json").write_text(json.dumps({"state_dir":str(d/"state"),"slots":1,"cpus":8,"memory_bytes":17179869184,
   "disk_bytes":20000000000,"labels":["linux"],"data_tier":"internal",
   "profiles":{"check":{"argv":["/guest"],"classes":["ci","backfill"],
    "executor":{"kind":"podman","image":IMG,"binary":str(fake)}}}}))
  (d/"l").mkdir(); self.sock=d/"l/l.sock"; self.p=None; self.launch()
 def launch(self):
  env={k:v for k,v in os.environ.items() if not k.startswith("CONTAINERS_")}
  err=open(self.d/"launcher.err","wb")
  self.p=subprocess.Popen([BIN,"htcondor","launcher","--config",str(self.d/"worker.json"),"--node","ep1",
   "--socket",str(self.sock),"--execute-root",str(self.d/"execute"),"--log",str(self.d/"log.jsonl")],
   stdout=subprocess.DEVNULL,stderr=err,env=env)
  err.close()
  # Ready means a connect answers, which is how the launcher itself
  # tells a live socket from a stale one. A changed inode can't say
  # it: ext4 hands the replacement socket the inode the stale one
  # just freed, so a restarted launcher sat listening while this
  # driver waited out its whole bound on the hosted runner. A path
  # existing can't say it either, since bind creates the file before
  # listen. The old launcher is killed and waited before a relaunch,
  # so nothing but this process can answer here.
  def live():
   if self.p.poll() is not None:
    raise AssertionError(f"launcher exited {self.p.returncode}: "
     +(self.d/"launcher.err").read_text(errors="replace")[-2000:])
   c=socket.socket(socket.AF_UNIX); c.settimeout(1)
   try: c.connect(str(self.sock)); return True
   except OSError: return False
   finally: c.close()
  wait(live,"socket")
 def stop(self):
  if self.p:
   try: self.p.send_signal(signal.SIGCONT)
   except Exception: pass
   self.p.kill(); self.p.wait(); self.p=None
  # No fake container outlives its case, killed wrapper included.
  f=self.d/"run-pid"
  if f.exists():
   try: os.kill(int(f.read_text()),signal.SIGKILL)
   except Exception: pass
 def connect(self,s):
  s.mkdir(parents=True,exist_ok=True)
  c=socket.socket(socket.AF_UNIX); c.settimeout(120); c.connect(str(self.sock))
  c.sendall((json.dumps({"cwd":str(s)})+"\n").encode()); return c
 def ask(self,s):
  c=self.connect(s); b=b""
  while True:
   x=c.recv(65536)
   if not x: break
   b+=x
  c.close(); return json.loads(b)
 def settled(self,n=1):
  # The launcher records an attempt only after custody decided its
  # envelope, so this can't pass on an attempt still in flight. Only
  # lines naming a job count, because the readiness connect above is
  # recorded too, as a bad request with no job, and it mustn't be the
  # line that settles a case.
  log=self.d/"log.jsonl"
  def attempts():
   if not log.exists(): return 0
   count=0
   for line in log.read_text().splitlines():
    try: count+=bool(json.loads(line).get("job"))
    except Exception: pass  # a line still being written
   return count
  wait(lambda:attempts()>=n,"launcher log")
 def held(self):
  envelope(self.d/"execute/next"); r=self.ask(self.d/"execute/next")
  assert "launcher-quota" in r.get("err",""), (self.name,"expected hold",r)
 def freed(self):
  # A real envelope in a quick mode: the case's own long or slow fake
  # would run the control job for minutes instead of answering it.
  fake=self.d/"podman"; fake.write_text(FAKE.replace("%%D%%",str(self.d)).replace("%%MODE%%","proven")); fake.chmod(0o755)
  envelope(self.d/"execute/next"); r=self.ask(self.d/"execute/next")
  assert "launcher-quota" not in r.get("err",""), (self.name,"expected free",r)
 def result(self,a): return json.loads((a/"farmd-result.json").read_text())
 def __enter__(self): return self
 def __exit__(self,*x): self.stop()

# Ordinary unproven custody, and each failed final write over it.
for name,plant,outputs in [("ctl",None,None),("resdir","farmd-result.json",None),
        ("updir","farmd-upload.bin",None),("goneout","farmd-upload.bin",["out.txt","gone: true"])]:
 with Case(name,"normal") as c:
  a=c.d/"execute/a"; envelope(a,outputs)
  if plant: (a/plant).mkdir()
  c.ask(a)
  assert (c.d/"ran").exists() and (a/"farmd-attempt/container.json").exists(), name
  if outputs: assert "gone: true" in c.result(a)["missing_outputs"], c.result(a)
  c.held()
# Proven removal plus a failed result write frees instead of wedging.
with Case("provenres","proven") as c:
 a=c.d/"execute/a"; envelope(a); (a/"farmd-result.json").mkdir(); c.ask(a)
 assert not (a/"farmd-attempt/container.json").exists(); c.freed()
# A risk write that can't land spawns nothing. The socket directory
# becomes a regular file after the launcher binds, which stands in
# for ENOSPC or a quota without depending on the uid.
with Case("riskfail","long") as c:
 a=c.d/"execute/a"; envelope(a)
 (c.d/"l").rename(c.d/"live"); (c.d/"l").write_text("not a directory\n"); c.sock=c.d/"live/l.sock"
 r=c.ask(a)
 assert r["rc"]==75 and not (c.d/"ran").exists(), (r,"spawned without recorded risk")
 assert "spawn-risk-unrecorded" in c.result(a)["reason"], c.result(a)
 c.freed()
# Eviction during slow plan probes: nothing spawned, slot returns.
with Case("setupsignal","slowinfo") as c:
 a=c.d/"execute/a"; envelope(a); s=c.connect(a)
 wait(lambda:(c.d/"info-seen").exists(),"info"); s.close(); c.settled()
 assert not (c.d/"ran").exists(); c.freed()
# Descheduled launcher during slow probes: risk was written before
# spawn by the wrapper itself, so no poll has to have seen it.
with Case("desched","slowinfo") as c:
 a=c.d/"execute/a"; envelope(a); out={}
 t=threading.Thread(target=lambda:out.update(r=c.ask(a))); t.start()
 wait(lambda:(c.d/"info-seen").exists(),"info"); c.p.send_signal(signal.SIGSTOP)
 wait(lambda:(a/"farmd-result.json").is_file() and "custody" in (a/"farmd-result.json").read_text(),"result")
 c.p.send_signal(signal.SIGCONT); t.join(60); assert not t.is_alive()
 c.held()
# Eviction over a starter-deleted scratch, unproven and proven.
for name,mode,expect in [("evictdel","long","held"),("provendel","long-proven","freed")]:
 with Case(name,mode) as c:
  a=c.d/"execute/a"; envelope(a); s=c.connect(a)
  wait(lambda:(c.d/"ran").exists(),"run"); s.close(); shutil.rmtree(a); c.settled()
  getattr(c,expect)()
# Wrapper SIGKILLed over a deleted scratch: no record, no result,
# and the risk file is the only evidence. It holds, including
# across a launcher restart.
with Case("killed","long") as c:
 a=c.d/"execute/a"; envelope(a); s=c.connect(a)
 wait(lambda:(c.d/"ran").exists(),"run")
 wp=int((c.d/"wrapper-pid").read_text())
 assert b"wrapper" in pathlib.Path(f"/proc/{wp}/cmdline").read_bytes()
 shutil.rmtree(a); os.kill(wp,signal.SIGKILL)
 b=s.recv(65536); s.close(); assert b, "launcher never answered"
 assert list((c.d/"l").glob("risk-*")), "risk evidence vanished"
 c.held()
 c.p.kill(); c.p.wait(); c.p=None
 # Four slots on the restart, so the slot count can't do the
 # refusing: only the seeded whole-node envelope can.
 cfg=json.loads((c.d/"worker.json").read_text()); cfg["slots"]=4
 (c.d/"worker.json").write_text(json.dumps(cfg)); c.launch()
 # A real envelope, since a malformed one declares nothing and
 # only the slot count could refuse it.
 envelope(c.d/"execute/after-restart"); r=c.ask(c.d/"execute/after-restart")
 assert "launcher-quota" in r.get("err",""), ("restart admitted beside unproven custody",r)
# Eviction through the real launch client: the starter transfers
# outputs when this process exits, so the aborted result has to be
# in the scratch by then, not seconds later.
with Case("vacate","long-proven-slowrm") as c:
 a=c.d/"execute/a"; envelope(a)
 client=subprocess.Popen([BIN,"htcondor","launch","--socket",str(c.sock)],cwd=a,
  stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
 wait(lambda:(c.d/"ran").exists(),"run")
 client.send_signal(signal.SIGTERM)
 out,err=client.communicate(timeout=120)
 assert (a/"farmd-result.json").is_file(), ("client exited before the result existed",out,err)
 assert c.result(a)["outcome"]=="aborted", c.result(a)
 c.freed()
print("custody cases ok")
"#;

#[test]
fn htcondor_queue_controls_target_one_idle_job() {
    let f = Farm::new("queue-control");
    f.submit("queue-control");
    let id = "job-000001";
    assert_eq!(f.ok(&["hold", "--job", id])["job"]["state"], "waiting");
    assert_eq!(f.ok(&["hold", "--job", id])["job"]["state"], "waiting");
    assert_eq!(
        f.ok(&["reorder", "--job", id, "--priority", "-12"])["priority"],
        -12
    );
    assert_eq!(f.ok(&["release", "--job", id])["job"]["state"], "queued");
    assert_eq!(f.ok(&["release", "--job", id])["job"]["state"], "queued");
    let mut state = f.fake();
    state["start_on_control"] = json!(true);
    f.set_fake(&state);
    let (ok, _, error) = f.cli(&["hold", "--job", id]);
    assert!(!ok && error.contains("queue-control-refused"), "{error}");
    assert_eq!(f.ok(&["status", "--job", id])["job"]["state"], "running");
}

/// The cancel and hold shapes live runs reached: a hold before the
/// schedd counted the start, cancelling that hold, removal, a hold
/// after a generation ended, and a job that completed while
/// condor_rm acted.
#[test]
fn holds_and_cancel_races_settle() {
    let f = Farm::new("holds");
    let hold = |f: &Farm, id: &str, starts: u64| {
        let mut d = f.fake();
        for (_, j) in d["jobs"].as_object_mut().unwrap() {
            if j["id"] == id {
                j["status"] = json!(5);
                j["starts"] = json!(starts);
                j["hold"] = json!("transfer");
            }
        }
        f.set_fake(&d);
    };
    f.submit("h0");
    f.schedd("job-000001", 2, 0);
    f.ok(&["status", "--job", "job-000001"]);
    hold(&f, "job-000001", 0);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert_eq!(st["job"]["state"], "running", "{st}");
    let c = f.ok(&["cancel", "--job", "job-000001"]);
    assert_eq!(c["job"]["cancel_requested"], true);
    let st = f.ok(&["status", "--job", "job-000001"]);
    assert!(
        ["aborted", "cancelled"].contains(&st["job"]["state"].as_str().unwrap()),
        "{st}"
    );
    f.submit("h1");
    f.schedd("job-000002", 2, 0);
    f.ok(&["status", "--job", "job-000002"]);
    f.schedd("job-000002", 1, 1);
    f.ok(&["status", "--job", "job-000002"]);
    hold(&f, "job-000002", 1);
    let st = f.ok(&["status", "--job", "job-000002"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(st["job"]["attempts"][0]["outcome"].is_string(), "{st}");
    // Queued at the query, completed while rm acted: cancel keeps
    // the result. Running in that window settles as running/aborted,
    // and a plain queued cancel still ends cancelled.
    f.submit("race");
    f.run_wrapper("job-000003", 0);
    let mut d = f.fake();
    d["on_rm"] = json!({"status": 4, "starts": 1});
    f.set_fake(&d);
    let c = f.ok(&["cancel", "--job", "job-000003"]);
    assert_eq!(c["job"]["state"], "succeeded", "{c}");
    f.submit("race2");
    let mut d = f.fake();
    d["on_rm"] = json!({"status": 3, "starts": 0});
    f.set_fake(&d);
    let c = f.ok(&["cancel", "--job", "job-000004"]);
    assert_eq!(c["job"]["state"], "cancelled", "{c}");
    f.submit("started");
    let mut d = f.fake();
    d["on_rm"] = json!({"status": 3, "starts": 1});
    f.set_fake(&d);
    let c = f.ok(&["cancel", "--job", "job-000005"]);
    assert_eq!(c["job"]["attempts"].as_array().unwrap().len(), 1, "{c}");
    assert_eq!(c["job"]["attempts"][0]["generation"], 1);
    // Generation 2 in the window, still running, idle, failed fetch.
    f.submit("gen2");
    f.schedd("job-000006", 2, 0);
    f.ok(&["status", "--job", "job-000006"]);
    f.schedd("job-000006", 1, 1);
    f.ok(&["status", "--job", "job-000006"]);
    let mut d = f.fake();
    d["on_rm"] = json!({"status":3,"starts":2});
    f.set_fake(&d);
    let c = f.ok(&["cancel", "--job", "job-000006"]);
    assert_eq!(c["job"]["attempts"].as_array().unwrap().len(), 2, "{c}");
    f.submit("still");
    let mut d = f.fake();
    d["on_rm"] = json!({"status":2,"starts":0});
    f.set_fake(&d);
    let c = f.ok(&["cancel", "--job", "job-000007"]);
    assert_eq!(c["job"]["state"], "running", "{c}");
    assert_eq!(c["job"]["cancel_requested"], true);
    f.submit("fetchfail");
    let mut d = f.fake();
    d["on_rm"] = json!({"status":3,"starts":0});
    d["fail_after_rm"] = json!(true);
    f.set_fake(&d);
    let (ok, _, _) = f.cli(&["cancel", "--job", "job-000008"]);
    assert!(!ok);
    let mut d = f.fake();
    d.as_object_mut().unwrap().remove("fail_q");
    f.set_fake(&d);
    let mut d = f.fake();
    d["jobs"]
        .as_object_mut()
        .unwrap()
        .retain(|_, j| j["id"] != "job-000008");
    f.set_fake(&d);
    let st = f.ok(&["status", "--job", "job-000008"]);
    assert_eq!(st["job"]["state"], "cancelled", "{st}");
    // Hold past max
    f.submit_attempts("pastmax", "1");
    f.schedd("job-000009", 2, 0);
    f.ok(&["status", "--job", "job-000009"]);
    f.schedd("job-000009", 1, 1);
    f.ok(&["status", "--job", "job-000009"]);
    hold(&f, "job-000009", 2);
    let st = f.ok(&["status", "--job", "job-000009"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    // Idle after generation 1, nothing in the window.
    f.submit("idle1");
    f.schedd("job-000010", 2, 0);
    f.ok(&["status", "--job", "job-000010"]);
    f.schedd("job-000010", 1, 1);
    f.ok(&["status", "--job", "job-000010"]);
    let c = f.ok(&["cancel", "--job", "job-000010"]);
    assert_eq!(c["job"]["state"], "cancelled", "{c}");
    // Failed removal stays queued and retryable, hold included.
    f.submit("failrm");
    let mut d = f.fake();
    d["fail_rm"] = json!(true);
    f.set_fake(&d);
    let (ok, _, _) = f.cli(&["cancel", "--job", "job-000011"]);
    assert!(!ok);
    let st = f.ok(&["status", "--job", "job-000011"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    hold(&f, "job-000011", 0);
    let st = f.ok(&["status", "--job", "job-000011"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    let c = f.ok(&["cancel", "--job", "job-000011"]);
    assert_eq!(c["job"]["state"], "cancelled", "{c}");
    // Failed removal of a running job, then eviction and retry.
    f.submit("evict");
    f.schedd("job-000012", 2, 0);
    f.ok(&["status", "--job", "job-000012"]);
    let mut d = f.fake();
    d["fail_rm"] = json!(true);
    f.set_fake(&d);
    assert!(!f.cli(&["cancel", "--job", "job-000012"]).0);
    f.schedd("job-000012", 2, 0);
    f.ok(&["status", "--job", "job-000012"]);
    f.schedd("job-000012", 1, 1);
    let st = f.ok(&["status", "--job", "job-000012"]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(
        st["explain"].as_str().unwrap().contains("cancel pending"),
        "{st}"
    );
    assert_eq!(st["job"]["attempts"].as_array().unwrap().len(), 1);
    let c = f.ok(&["cancel", "--job", "job-000012"]);
    assert_eq!(c["job"]["state"], "cancelled", "{c}");
    // Same failure, zero-start hold; and tombstoned closed hold.
    f.submit("heldopen");
    f.schedd("job-000013", 2, 0);
    f.ok(&["status", "--job", "job-000013"]);
    let mut d = f.fake();
    d["fail_rm"] = json!(true);
    f.set_fake(&d);
    assert!(!f.cli(&["cancel", "--job", "job-000013"]).0);
    hold(&f, "job-000013", 0);
    let st = f.ok(&["status", "--job", "job-000013"]);
    assert_eq!(st["job"]["state"], "running", "{st}");
    assert!(
        st["explain"].as_str().unwrap().contains("cancel pending"),
        "{st}"
    );
    f.submit("heldclosed");
    f.schedd("job-000014", 2, 0);
    f.ok(&["status", "--job", "job-000014"]);
    f.schedd("job-000014", 1, 1);
    f.ok(&["status", "--job", "job-000014"]);
    let mut d = f.fake();
    d["fail_rm"] = json!(true);
    f.set_fake(&d);
    assert!(!f.cli(&["cancel", "--job", "job-000014"]).0);
    hold(&f, "job-000014", 1);
    let st = f.ok(&["queue"]);
    assert!(st["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|j| j["job"]["id"] == "job-000014"));
}

#[test]
fn background_submit_passes_visible_worker_fit() {
    let farm = Farm::new("background");
    let (fg, bg) = governed_ads("ep1");
    farm.set_ads(json!([fg, bg]));
    let (ok, out, err) = farm.cli(&[
        "submit",
        "--idempotency-key",
        "bg1",
        "--profile",
        "check",
        "--class",
        "batch",
        "--placement",
        "background",
        "--memory-bytes",
        "100000000",
        "--disk-bytes",
        "100000000",
    ]);
    assert!(ok, "{out} {err}");
    let q = farm.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["soak"]["concurrency"], 4, "{q}");
}

#[test]
fn governed_records_are_honest_and_background_reasons_suppress_soak() {
    let f = Farm::new("governed-records");
    f.set_inventory(Some(json!(["ep1", "ep2"])));
    for d in ["state/records", "state/cas/objects", "state/logs"] {
        std::fs::create_dir_all(f.dir.join(d)).unwrap();
    }
    std::fs::set_permissions(f.dir.join("state"), std::fs::Permissions::from_mode(0o700)).unwrap();
    // A dedicated box at its ceiling over a non-MiB base, beside an
    // active desktop. The template truncates the slot to 10 MiB, so
    // ceiling totals from the band are what keep the node visible.
    let (mut fg, mut bg) = governed_ads("ep1");
    for a in [&mut fg, &mut bg] {
        a["FarmPreset"] = json!("dedicated");
        a["FarmBand"] = json!("ceiling");
        a["FarmCpuPercent"] = json!(100);
        a["FarmMemoryPercent"] = json!(100);
        a["FarmBandCpuMillicores"] = json!(10000);
        a["FarmBandMaxCpuMillicores"] = json!(10000);
        a["Memory"] = json!(10);
        a["TotalMemory"] = json!(10);
        for k in [
            "FarmBandMemoryBytes",
            "FarmBandMaxMemoryBytes",
            "FarmBaseMemoryBytes",
        ] {
            a[k] = json!(11_010_048u64); // 10.5 MiB
        }
        for k in [
            "FarmDeclaredCpuMillicores",
            "FarmDeclaredMemoryBytes",
            "FarmDeclaredBackgroundBytes",
            "FarmDeclaredDiskBytes",
        ] {
            a[k] = json!(0);
        }
        a["FarmSoakMemoryCapBytes"] = json!(2_752_512u64);
    }
    let observed = fg["FarmBandObservedAt"].clone();
    let (mut desk, mut desk_bg) = governed_ads("ep2");
    for a in [&mut desk, &mut desk_bg] {
        a["FarmPreset"] = json!("desktop");
        a["FarmBand"] = json!("active");
        a["FarmBandCpuMillicores"] = json!(0);
        a["FarmBandMemoryBytes"] = json!(0);
        a["FarmCpuPercent"] = json!(0);
        a["FarmMemoryPercent"] = json!(0);
        a["FarmDeclaredCpuMillicores"] = json!(0);
        a["FarmDeclaredMemoryBytes"] = json!(0);
    }
    f.set_ads(json!([fg, bg, desk, desk_bg]));
    let q = f.ok(&["queue"]);
    let ad = &q["workers"][0]["ad"];
    assert_eq!(q["workers"][0]["id"], "ep1", "{q}");
    assert_eq!(ad["memory_bytes"], 11_010_048u64, "byte-exact ceiling: {q}");
    assert_eq!(ad["free_memory_bytes"], 11_010_048u64, "{q}");
    assert_eq!(ad["cpu_millicores"], 10000, "{q}");
    assert_eq!(ad["free_cpu_millicores"], 10000, "{q}");
    assert_eq!(ad["slots"], 3, "FarmSlots, not invented: {q}");
    assert_eq!(ad["can_claim"], true, "{q}");
    let g = &ad["governor"];
    assert_eq!(g["profile"], "dedicated", "{q}");
    assert_eq!(g["state"], "ceiling", "{q}");
    assert_eq!(g["presence"], "unknown", "hand-inserted presence: {q}");
    assert_eq!(g["band_source"], "governor", "{q}");
    assert_eq!(g["band_observed_secs"], observed, "{q}");
    assert_eq!(ad["soak"]["static_memory_bytes"], 11_010_048u64, "{q}");
    let g = &q["workers"][1]["ad"]["governor"];
    assert_eq!(
        (g["profile"].as_str(), g["state"].as_str()),
        (Some("desktop"), Some("active")),
        "{q}"
    );
    let (_, out, err) = f.cli(&["health"]);
    let h: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("health: {err} {out}"));
    let items = h["workers"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{h}");
    assert_eq!(items[0]["governor"]["profile"], "dedicated", "{h}");
    assert_eq!(items[0]["governor"]["state"], "ceiling", "{h}");
    assert_eq!(items[0]["governor"]["band_source"], "governor", "{h}");
    assert_eq!(items[0]["governor"]["band_observed_secs"], observed, "{h}");
    assert_eq!(items[1]["governor"]["profile"], "desktop", "{h}");
    assert_eq!(items[1]["governor"]["state"], "active", "{h}");
    f.set_inventory(Some(json!(["ep1"])));

    // A claimed background dynamic slot listed first, with a small
    // Memory and no cap of its own, can't lend the healthy
    // partitionable slot anything but its running count.
    let (fg, bg) = governed_ads("ep1");
    let mut dynamic = bg.clone();
    dynamic["Name"] = json!("slot1_1@ep1-bg.example");
    dynamic["PartitionableSlot"] = json!(false);
    dynamic["State"] = json!("Claimed");
    dynamic["Memory"] = json!(1);
    dynamic
        .as_object_mut()
        .unwrap()
        .remove("FarmSoakMemoryCapBytes");
    f.set_ads(json!([dynamic, bg.clone(), fg.clone()]));
    let q = f.ok(&["queue"]);
    let soak = &q["workers"][0]["ad"]["soak"];
    assert_eq!(soak["running"], 1, "{q}");
    assert_eq!(
        soak["free_memory_bytes"], 1_500_000_000u64,
        "cap less declared: {q}"
    );
    assert_eq!(soak["static_cpu_millicores"], 10000, "{q}");
    assert_eq!(soak["static_memory_bytes"], 10_000_000_000u64, "{q}");
    assert_eq!(soak["concurrency"], 4, "{q}");
    assert_eq!(soak["background_memory_milli"], 1250, "{q}");
    assert_eq!(
        q["workers"][0]["ad"]["memory_bytes"], 9_000_000_000u64,
        "{q}"
    );
    assert_eq!(
        q["workers"][0]["ad"]["free_memory_bytes"], 5_000_000_000u64,
        "{q}"
    );
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");

    // Each background reason suppresses the soak record while the
    // foreground stays claimable, and the node still reads not ready.
    for (name, mutate) in [
        ("vetoed", 0),
        ("capless", 1),
        ("stale", 2),
        ("bad-factor", 3),
        ("bad-concurrency", 4),
    ] {
        // Both ads where the field is stable, or the disagreement
        // check would mask the reason each mutant exists to pin.
        let (mut fg, mut bg) = governed_ads("ep1");
        match mutate {
            0 => bg["FarmVetoed"] = json!(true),
            1 => {
                fg.as_object_mut().unwrap().remove("FarmSoakMemoryCapBytes");
                bg.as_object_mut().unwrap().remove("FarmSoakMemoryCapBytes");
            }
            2 => bg["LastHeardFrom"] = json!(now_secs() - 1000),
            3 => {
                fg["FarmBackgroundMemoryMilli"] = json!(4001);
                bg["FarmBackgroundMemoryMilli"] = json!(4001);
            }
            _ => {
                fg["FarmBackgroundConcurrency"] = json!(0);
                bg["FarmBackgroundConcurrency"] = json!(0);
            }
        }
        f.set_ads(json!([fg, bg]));
        let q = f.ok(&["queue"]);
        assert_eq!(q["workers"][0]["ad"]["soak"], Value::Null, "{name}: {q}");
        assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{name}: {q}");
        assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{name}: {q}");
        assert_eq!(q["ambiguous_nodes"], json!([]), "{name}: {q}");
    }
    // With no soak record, a background submit refuses by name
    // instead of queuing against a vetoed background.
    let (fg, mut bg) = governed_ads("ep1");
    bg["FarmVetoed"] = json!(true);
    f.set_ads(json!([fg, bg]));
    let (ok, _, err) = f.cli(&[
        "submit",
        "--idempotency-key",
        "vetoed-bg",
        "--profile",
        "check",
        "--class",
        "batch",
        "--placement",
        "background",
        "--memory-bytes",
        "100000000",
        "--disk-bytes",
        "100000000",
    ]);
    assert!(!ok && err.contains("no-worker-can-fit"), "{err}");

    // A fallback keeps its zeroed percentages labelled, with current,
    // maximum, and observed numbers each distinct.
    let (mut fg, mut bg) = governed_ads("ep1");
    for a in [&mut fg, &mut bg] {
        a["FarmBand"] = json!("active");
        a["FarmBandSource"] = json!("fallback");
        a["FarmCpuPercent"] = json!(0);
        a["FarmMemoryPercent"] = json!(0);
        a["FarmBandCpuMillicores"] = json!(5000);
        a["FarmBandMemoryBytes"] = json!(5_000_000_000u64);
    }
    let observed = fg["FarmBandObservedAt"].clone();
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    let g = &q["workers"][0]["ad"]["governor"];
    assert_eq!(g["band_source"], "fallback", "{q}");
    assert_eq!(g["cpu_percent"], 0, "{q}");
    assert_eq!(g["envelope_cpu_millicores"], 5000, "{q}");
    assert_eq!(
        q["workers"][0]["ad"]["cpu_millicores"], 9000,
        "the maximum: {q}"
    );
    assert_eq!(g["band_observed_secs"], observed, "{q}");

    // A band nobody can judge is a named not-ready node, never an
    // ungoverned record.
    let (mut fg, bg) = governed_ads("ep1");
    fg["FarmBandSource"] = json!("probe");
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "{q}");
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");

    // Ambiguity, three ways: profiles disagreeing about a network,
    // two foreground partitionable ads, and placements disagreeing
    // about the node. Each names the node instead of vanishing.
    let (mut fg, mut bg) = governed_ads("ep1");
    for a in [&mut fg, &mut bg] {
        a["FarmProfiles"] = json!("check:ci:foreground:none,check:batch:foreground:host");
    }
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "split network: {q}");
    assert_eq!(q["ambiguous_nodes"], json!(["ep1"]), "split network: {q}");
    let (fg, bg) = governed_ads("ep1");
    let mut second = fg.clone();
    second["Name"] = json!("slot9@ep1.example");
    f.set_ads(json!([fg.clone(), second, bg.clone()]));
    let q = f.ok(&["queue"]);
    assert_eq!(
        q["ambiguous_nodes"],
        json!(["ep1"]),
        "two partitionable: {q}"
    );
    let mut bg = bg;
    // A static field, since the two crons run on their own clocks
    // and a band caught mid-change is readiness rather than ambiguity.
    bg["FarmLabels"] = json!("other");
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "node disagreement: {q}");
    assert_eq!(
        q["ambiguous_nodes"],
        json!(["ep1"]),
        "node disagreement: {q}"
    );
    // A stable fact field disagreeing between crons suppresses only
    // soak: the foreground stays claimable and the node is named.
    let (fg, mut bg) = governed_ads("ep1");
    bg["FarmBaseMemoryBytes"] = json!(11_000_000_000u64);
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["ambiguous_nodes"], json!([]), "{q}");
    assert_eq!(q["workers"][0]["id"], "ep1", "{q}");
    assert!(q["workers"][0]["ad"]["soak"].is_null(), "{q}");
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    // A capped node whose background startd never advertised isn't
    // ready with the background quietly missing.
    let (fg, _bg) = governed_ads("ep1");
    f.set_ads(json!([fg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    assert!(q["workers"][0]["ad"]["soak"].is_null(), "{q}");
    let out = Command::new(BIN)
        .args(["htcondor", "pool-check", "--backend-config"])
        .arg(&f.backend)
        .output()
        .unwrap();
    let ok = out.status.success();
    let c: Value = serde_json::from_str(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["background-no-slot"]),
        "{c}"
    );
}

#[test]
fn image_readiness_names_cold_profiles_without_closing_the_node() {
    let f = Farm::new("image-readiness");
    // Two configured profiles on one governed node, so a subset has
    // a warm half to keep. The fake filters by `-attributes`, so a
    // readiness attribute dropped from the projection fails here.
    fn ads() -> (Value, Value) {
        let (mut fg, mut bg) = governed_ads("ep1");
        for a in [&mut fg, &mut bg] {
            a["FarmProfiles"] = json!("check:ci:foreground:none,check:ci:none,check:batch:foreground:none,check:batch:background:none,other:ci:foreground:none,other:batch:background:none");
        }
        (fg, bg)
    }
    fn readiness(ad: &mut Value, ready: &str, unready: &str, at: u64) {
        ad["FarmReadyProfiles"] = json!(ready);
        ad["FarmUnreadyProfiles"] = json!(unready);
        ad["FarmReadyObserved"] = json!(at);
    }
    let check = |f: &Farm| {
        let out = Command::new(BIN)
            .args(["htcondor", "pool-check", "--backend-config"])
            .arg(&f.backend)
            .output()
            .unwrap();
        (
            out.status.success(),
            serde_json::from_str::<Value>(&String::from_utf8(out.stdout).unwrap()).unwrap(),
        )
    };

    // A fresh subset in both startds: pool-check names the cold
    // profile per placement, and the node stays claimable with its
    // soak record standing, since `check` work still runs there.
    let (mut fg, mut bg) = ads();
    for a in [&mut fg, &mut bg] {
        readiness(a, "check", "other:image-absent", now_secs());
    }
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    let ad = &q["workers"][0]["ad"];
    assert_eq!(ad["can_claim"], true, "{q}");
    assert_eq!(
        ad["soak"]["concurrency"], 4,
        "soak suppressed by a subset: {q}"
    );
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    // Both profiles stay advertised, the cold one marked, so submit
    // fit judges configuration rather than the store.
    let profiles = ad["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2, "{q}");
    let marked = |name: &str| {
        profiles
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()
            .get("image_ready")
            .cloned()
    };
    assert_eq!(
        (marked("check"), marked("other")),
        (None, Some(json!(false))),
        "{q}"
    );
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["state"] == "not-ready"
            && c["nodes"][0]["reasons"]
                == json!([
                    "profile-not-ready:other:image-absent",
                    "background-profile-not-ready:other:image-absent"
                ]),
        "{c}"
    );
    // Work for the cold profile queues instead of refusing as
    // unfittable, and its Requirements are what keep it off the
    // node until the digest lands.
    let cold = f.ok(&[
        "submit",
        "--idempotency-key",
        "cold",
        "--profile",
        "other",
        "--class",
        "ci",
        "--memory-bytes",
        "268435456",
        "--disk-bytes",
        "100000000",
        "--output",
        "out.txt",
    ]);
    assert_eq!(cold["job"]["state"], "queued", "{cold}");
    let sub = std::fs::read_to_string(f.dir.join("state/spool/job-000001/job.sub")).unwrap();
    assert!(
        sub.contains("member(\"other:ci:foreground:none\", split(FarmProfiles")
            && sub.contains(
                "(FarmReadyProfiles is undefined || (member(\"other\", split(FarmReadyProfiles ?: \"\", \",\")) && (time() - FarmReadyObserved) >= -30 && (time() - FarmReadyObserved) <= 180))"
            ),
        "{sub}"
    );

    // One stale verdict beside a warm one, as the per-profile cron
    // publishes it after a store wedges: the node keeps claiming
    // the warm profile's work, and pool-check names the stale one
    // instead of closing the placement the way a sweep-dated ad did.
    let (mut fg, mut bg) = ads();
    for a in [&mut fg, &mut bg] {
        readiness(a, "check", "other:readiness-stale", now_secs());
    }
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");
    assert_eq!(q["workers"][0]["ad"]["soak"]["concurrency"], 4, "{q}");
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"]
            == json!([
                "profile-not-ready:other:readiness-stale",
                "background-profile-not-ready:other:readiness-stale"
            ]),
        "{c}"
    );

    // Nothing ready flips both placements hard, with the codes
    // still beside the hard names. The foreground stops claiming,
    // but the soak record stands: static fit wants one for
    // background work, so dropping it here would refuse that work
    // at submit while the same cold store only queues foreground
    // and reference work.
    let (mut fg, mut bg) = ads();
    for a in [&mut fg, &mut bg] {
        readiness(
            a,
            "",
            "check:image-absent,other:runtime-timeout",
            now_secs(),
        );
    }
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["can_claim"], false, "{q}");
    assert_eq!(
        q["workers"][0]["ad"]["soak"]["concurrency"], 4,
        "a wholly cold store suppressed soak: {q}"
    );
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    assert_eq!(
        q["workers"][0]["ad"]["profiles"].as_array().unwrap().len(),
        2,
        "{q}"
    );
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"]
            == json!([
                "no-ready-profiles",
                "background-no-ready-profiles",
                "profile-not-ready:check:image-absent",
                "profile-not-ready:other:runtime-timeout",
                "background-profile-not-ready:check:image-absent",
                "background-profile-not-ready:other:runtime-timeout"
            ]),
        "{c}"
    );
    // Background work for a cold profile queues on that record,
    // which is the whole point of keeping it: `f.ok` would fail on
    // the `no-worker-can-fit` a suppressed soak record produced.
    // Its Requirements still ask for the background token and a
    // fresh ready list, so matching stays closed until the digest
    // lands.
    let cold_bg = f.ok(&[
        "submit",
        "--idempotency-key",
        "cold-background",
        "--profile",
        "other",
        "--class",
        "batch",
        "--placement",
        "background",
        "--memory-bytes",
        "268435456",
        "--disk-bytes",
        "100000000",
        "--output",
        "out.txt",
    ]);
    assert_eq!(cold_bg["job"]["state"], "queued", "{cold_bg}");
    let sub = std::fs::read_to_string(
        f.dir
            .join("state/spool")
            .join(cold_bg["job"]["id"].as_str().unwrap())
            .join("job.sub"),
    )
    .unwrap();
    assert!(
        sub.contains("member(\"other:batch:background:none\", split(FarmProfiles")
            && sub.contains(
                "(FarmReadyProfiles is undefined || (member(\"other\", split(FarmReadyProfiles ?: \"\", \",\")) && (time() - FarmReadyObserved) >= -30 && (time() - FarmReadyObserved) <= 180))"
            ),
        "{sub}"
    );

    // A stale background sweep names the node and does no more. Its
    // capacity stamp is fresh, so readiness is the only term in
    // play, and the warm foreground keeps claiming beside a soak
    // record background submit can still fit against.
    let (mut fg, mut bg) = ads();
    readiness(&mut fg, "check,other", "", now_secs());
    readiness(&mut bg, "check,other", "", now_secs() - 1000);
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");
    assert_eq!(
        q["workers"][0]["ad"]["soak"]["concurrency"], 4,
        "a stale background sweep suppressed soak: {q}"
    );
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["background-stale-readiness"]),
        "{c}"
    );

    // A stale foreground sweep closes claiming the same way, a
    // missing readiness file included: this build's cron emits a
    // zero date for one, never the legacy absence.
    let (mut fg, mut bg) = ads();
    readiness(
        &mut fg,
        "",
        "check:readiness-unavailable,other:readiness-unavailable",
        0,
    );
    readiness(&mut bg, "check,other", "", now_secs());
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["can_claim"], false, "{q}");
    assert_eq!(q["workers"][0]["ad"]["soak"]["concurrency"], 4, "{q}");
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"] == json!(["stale-readiness"]),
        "{c}"
    );

    // Undefined in a generated pool is advice alone: the cron
    // predates readiness, so the node claims and soaks while
    // pool-check says why cold digests can still burn attempts.
    let (mut fg, mut bg) = ads();
    for a in [&mut fg, &mut bg] {
        for k in [
            "FarmReadyProfiles",
            "FarmUnreadyProfiles",
            "FarmReadyObserved",
        ] {
            a.as_object_mut().unwrap().remove(k);
        }
    }
    f.set_ads(json!([fg.clone(), bg.clone()]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");
    assert_eq!(q["workers"][0]["ad"]["soak"]["concurrency"], 4, "{q}");
    let (ok, c) = check(&f);
    assert!(
        !ok && c["nodes"][0]["reasons"]
            == json!(["readiness-unpublished", "background-readiness-unpublished"]),
        "{c}"
    );
    // A hand-wired pool promised no cron, so the same ads are ready
    // there and nothing is named.
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.backend).unwrap()).unwrap();
    cfg.as_object_mut()
        .unwrap()
        .remove("capacity_staleness_secs");
    std::fs::write(&f.backend, cfg.to_string()).unwrap();
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["not_ready_nodes"], json!([]), "{q}");
    assert_eq!(q["workers"][0]["ad"]["can_claim"], true, "{q}");
    let (ok, c) = check(&f);
    assert!(ok && c["nodes"][0]["state"] == "ready", "{c}");
}

#[test]
fn attempt_history_survives_a_resubmitted_epoch() {
    // A reclaim used to resubmit inside reconcile, under the lock, with
    // the whole record as the transfer and local starts clamped back
    // onto max_attempts. This job spends one attempt, gets reclaimed on
    // the next, and then has to finish its remaining two in the new
    // cluster without folding any of them onto the history it followed.
    let f = Farm::background("epoch-history");
    f.arm_veto();
    std::fs::write(f.dir.join("veto"), "").unwrap();
    let id = f.submit_bg("history", "3");
    let first = f.cluster(&id);
    f.schedd_cluster(first, 2, 0);
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "running");
    f.exit_cluster(&id, first, f.run_wrapper(&id, 0));
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    std::fs::remove_file(f.dir.join("veto")).unwrap();

    f.evict(&id, 2);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("resubmitted after eviction (epoch 1)"),
        "{st}"
    );
    let second = f.cluster(&id);
    assert_ne!(second, first);
    // What the fake saw when the tool ran: the epoch and base already
    // durable with the started marker, the transaction lock free, and a
    // spool with no stale reclaim result, upload, or log to translate
    // into the new epoch's first generation.
    let submits = f.submits();
    let seen = submits.last().unwrap();
    assert_eq!(seen["lock_free"], true, "{seen}");
    assert_eq!(seen["record"]["epoch"], 1, "{seen}");
    assert_eq!(seen["record"]["epoch_generation_base"], 2, "{seen}");
    assert_eq!(seen["record"]["resubmit"], "started", "{seen}");
    assert_eq!(seen["record"]["cluster"], Value::Null, "{seen}");
    for stale in ["farmd-result.json", "farmd-upload.bin", "farmd-job.log"] {
        assert!(
            !seen["spool"].as_array().unwrap().iter().any(|n| n == stale),
            "{stale} rode into the new epoch: {seen}"
        );
    }
    // One allowance, three places: two starts left of three.
    let transfer: Value = serde_json::from_str(
        &std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("farmd-job.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(transfer["max_starts"], 2, "{transfer}");
    assert_eq!(transfer["job"]["state"], "queued", "{transfer}");
    assert_eq!(transfer["job"]["attempts"], json!([]), "{transfer}");
    assert!(transfer["job"].get("evictions").is_none(), "{transfer}");
    let ad = f.fake()["jobs"].as_object().unwrap()[&second.to_string()].clone();
    assert_eq!(ad["epoch"], 1, "{ad}");
    assert_eq!(ad["max_retries"], 1, "{ad}");
    assert_eq!(ad["periodic_max"], 2, "{ad}");

    // Local start 1 dies without a result, and a poll catches the
    // exiting window: running, with the count already incremented.
    // That's indistinguishable from a live second start, so it opens a
    // phantom generation 4 that the first ended poll has to drop
    // rather than wedge the record with.
    f.schedd_cluster(second, 2, 0);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "evicted"], [3, null]]),
        "{st}"
    );
    f.schedd_cluster(second, 2, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert!(
        st["explain"].as_str().unwrap().contains("generation 4"),
        "phantom not named globally: {st}"
    );
    f.schedd_cluster(second, 1, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "evicted"], [3, "lease_expired"]]),
        "{st}"
    );

    // The real local start 2 runs the real wrapper, and its upload
    // intent translates with its result or the fence would refuse it.
    f.schedd_cluster(second, 2, 1);
    f.exit_cluster(&id, second, f.run_wrapper(&id, 1));
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(
        attempt_shapes(&st),
        json!([
            [1, "could_not_run"],
            [2, "evicted"],
            [3, "lease_expired"],
            [4, "succeeded"]
        ]),
        "{st}"
    );
    assert_eq!(st["job"]["artifacts"].as_array().unwrap().len(), 2, "{st}");
    assert_eq!(st["job"]["evictions"], 1, "{st}");
    assert_eq!(f.submits().len(), 2, "one submit per epoch");
}

#[test]
fn a_started_resubmission_adopts_or_stays_unconfirmed() {
    // Once the marker says the tool started, farmd adopts by job and
    // epoch and never resubmits. Absence in condor_q doesn't prove the
    // transaction never landed, so a refusal and a lost reply aren't
    // farmd's to tell apart.
    let f = Farm::background("epoch-crash");
    let id = f.submit_bg("crash", "1");
    let first = f.evict(&id, 1);
    f.set_submit_mode(Some("kill-parent"));
    let (ok, _, _) = f.cli(&["status", "--job", &id]);
    assert!(!ok, "farmd survived its own submit");
    let rec = f.record(&id);
    assert_eq!(rec["epoch"], 1, "{rec}");
    assert_eq!(rec["resubmit"], "started", "{rec}");
    assert_eq!(rec["cluster"], Value::Null, "{rec}");
    assert_eq!(f.fake()["jobs"].as_object().unwrap().len(), 2);
    // The retained cluster from epoch 0 isn't an ambiguity, and the
    // job that did land gets adopted instead of a second one submitted.
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_ne!(f.cluster(&id), first);
    assert_eq!(f.record(&id)["resubmit"], Value::Null);
    assert_eq!(f.submits().len(), 2, "recovery resubmitted");
    // A twin at the new epoch still refuses, because both write one
    // spool whichever one the record names.
    let mut d = f.fake();
    let twin = d["jobs"].as_object().unwrap()[&f.cluster(&id).to_string()].clone();
    d["jobs"]["97"] = twin;
    f.set_fake(&d);
    let (ok, _, err) = f.cli(&["status", "--job", &id]);
    assert!(
        !ok && err.contains("scheduler-ambiguous-submission"),
        "{err}"
    );
    // And the recorded cluster answering for another epoch is protocol,
    // not a quiet reconcile judged by the wrong starts.
    let mut d = f.fake();
    d["jobs"].as_object_mut().unwrap().remove("97");
    d["jobs"]
        .as_object_mut()
        .unwrap()
        .get_mut(&f.cluster(&id).to_string())
        .unwrap()["epoch"] = json!(2);
    f.set_fake(&d);
    let (ok, _, err) = f.cli(&["status", "--job", &id]);
    assert!(!ok && err.contains("scheduler-protocol"), "{err}");

    // A lost id adopts on the following read.
    let f = Farm::background("epoch-lost-id");
    let id = f.submit_bg("lost", "1");
    f.evict(&id, 1);
    f.set_submit_mode(Some("lose-id"));
    let st = f.ok(&["status", "--job", &id]);
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("submission not confirmed"),
        "{st}"
    );
    assert_eq!(f.record(&id)["resubmit"], "started");
    f.set_submit_mode(None);
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "queued");
    assert!(f.record(&id)["cluster"].is_number(), "adopted by epoch");
    assert_eq!(f.submits().len(), 2);

    // A refusal and an unparseable answer with nothing behind either:
    // the reason is recorded, and no verb produces another submit.
    for mode in ["refuse", "garble", "zero"] {
        let f = Farm::background(mode);
        let id = f.submit_bg(mode, "1");
        f.evict(&id, 1);
        f.set_submit_mode(Some(mode));
        let st = f.ok(&["status", "--job", &id]);
        assert!(
            st["explain"]
                .as_str()
                .unwrap()
                .contains("submission not confirmed"),
            "{mode}: {st}"
        );
        let rec = f.record(&id);
        assert_eq!(rec["resubmit"], "started", "{mode}: {rec}");
        assert!(
            !rec["submit_error"].as_str().unwrap_or("").trim().is_empty(),
            "{mode}: blank reason in {rec}"
        );
        f.set_submit_mode(None);
        let before = f.submits().len();
        let st = f.ok(&["status", "--job", &id]);
        assert!(
            st["explain"]
                .as_str()
                .unwrap()
                .contains("submission not confirmed"),
            "{mode}: {st}"
        );
        let q = f.ok(&["queue"]);
        assert!(
            q["jobs"][0]["explain"]
                .as_str()
                .unwrap()
                .contains("submission not confirmed"),
            "{mode}: {q}"
        );
        let (ok, _, err) = f.submit_bg_raw(&f.bg_args(mode, "1"));
        assert!(
            !ok && err.contains("scheduler-submit-unconfirmed"),
            "{mode}: {err}"
        );
        let (ok, _, err) = f.cli(&["cancel", "--job", &id]);
        assert!(
            !ok && err.contains("scheduler-submit-unconfirmed"),
            "{mode}: {err}"
        );
        assert_eq!(f.submits().len(), before, "{mode}: farmd resubmitted");
        assert_eq!(f.fake()["jobs"].as_object().unwrap().len(), 1, "{mode}");
    }
}

#[test]
fn resubmission_retries_only_what_provably_did_not_happen() {
    // Spool, input, and spawn failures leave the intent not started
    // with a named error, so fixing the cause lets the next status
    // finish the job. None of them may reach condor_submit meanwhile,
    // the spawn case included, since the binary is the thing missing.
    let f = Farm::background("epoch-spool");
    let id = f.submit_bg("spool", "1");
    f.evict(&id, 1);
    let spool = f.dir.join("state/spool").join(&id);
    std::fs::remove_file(spool.join("job.sub")).unwrap();
    std::fs::create_dir(spool.join("job.sub")).unwrap();
    let st = f.ok(&["status", "--job", &id]);
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("scheduler-resubmit-pending"),
        "{st}"
    );
    let rec = f.record(&id);
    assert_eq!(rec["resubmit"], "not_started", "{rec}");
    assert!(
        rec["submit_error"].as_str().unwrap().contains("spool"),
        "{rec}"
    );
    assert_eq!(f.submits().len(), 1, "a broken spool reached the tool");
    // A repeat submit drives the same intent and names the same wait,
    // rather than refusing the key as unconfirmed for good.
    let (ok, _, err) = f.submit_bg_raw(&f.bg_args("spool", "1"));
    assert!(!ok && err.contains("scheduler-resubmit-pending"), "{err}");
    assert_eq!(f.submits().len(), 1);
    std::fs::remove_dir(spool.join("job.sub")).unwrap();
    // The repeat that fixes nothing itself still drives the intent,
    // and only then is it a duplicate.
    let (ok, out, err) = f.submit_bg_raw(&f.bg_args("spool", "1"));
    assert!(ok, "repeat after the fix: {err}");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["duplicate"],
        true
    );
    assert!(f.record(&id)["cluster"].is_number());
    assert_eq!(f.submits().len(), 2);
    // Cancelling a job whose reclaim this very call reconciled ends it
    // under the lock. Resubmitting an evicted job just to remove it was
    // the old behavior, and the submit count is what catches it.
    let id = f.submit_bg("cancel-pending", "1");
    f.evict(&id, 1);
    let before = f.submits().len();
    let cancelled = f.ok(&["cancel", "--job", &id]);
    assert_eq!(cancelled["job"]["state"], "cancelled", "{cancelled}");
    assert_eq!(
        cancelled["job"]["result_reason"], "cancelled before resubmission",
        "{cancelled}"
    );
    assert_eq!(f.submits().len(), before, "cancel resubmitted");

    // Input: neither copy verifies, then the CAS object alone restores
    // the spool bundle. A bundle that merely survived wouldn't do,
    // since the spec's hash is the only thing that proves these are the
    // bytes somebody submitted.
    let f = Farm::background("epoch-input");
    let repo = f.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("file.txt"), "exact-bytes\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let (commit, tree) = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "HEAD^{tree}"]),
    );
    git(&[
        "bundle",
        "create",
        f.dir.join("run.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    let bundle = std::fs::read(f.dir.join("run.bundle")).unwrap();
    let mut args = f.bg_args("bundled", "1");
    args.extend([
        "--bundle".into(),
        f.dir.join("run.bundle").to_str().unwrap().into(),
        "--commit".into(),
        commit,
        "--tree".into(),
        tree,
    ]);
    let (ok, out, err) = f.submit_bg_raw(&args);
    assert!(ok, "bundled background submit: {err}");
    let id = serde_json::from_str::<Value>(&out).unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.evict(&id, 1);
    let spool = f.dir.join("state/spool").join(&id);
    let sha = f.record(&id)["job"]["spec"]["input"]["blob_sha256"]
        .as_str()
        .unwrap()
        .to_string();
    let cas = f.dir.join("state/cas/objects").join(&sha);
    std::fs::write(spool.join("farmd-input.bundle"), b"not the bundle").unwrap();
    std::fs::remove_file(&cas).unwrap();
    let st = f.ok(&["status", "--job", &id]);
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("resubmit-input-unverified"),
        "{st}"
    );
    assert_eq!(f.record(&id)["resubmit"], "not_started");
    assert_eq!(f.submits().len(), 1);
    std::fs::remove_file(spool.join("farmd-input.bundle")).unwrap();
    std::fs::write(&cas, &bundle).unwrap();
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "queued");
    assert!(f.record(&id)["cluster"].is_number());
    assert_eq!(
        std::fs::read(spool.join("farmd-input.bundle")).unwrap(),
        bundle,
        "the CAS copy didn't restore the spool"
    );

    // A process that never spawned provably submitted nothing, which
    // is the one tool failure that reverts the marker.
    let f = Farm::background("epoch-spawn");
    let id = f.submit_bg("spawn", "1");
    f.evict(&id, 1);
    std::fs::remove_file(f.dir.join("bin/condor_submit")).unwrap();
    let st = f.ok(&["status", "--job", &id]);
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("scheduler-resubmit-pending"),
        "{st}"
    );
    let rec = f.record(&id);
    assert_eq!(rec["resubmit"], "not_started", "{rec}");
    assert!(
        rec["submit_error"]
            .as_str()
            .unwrap()
            .contains("scheduler-unavailable"),
        "{rec}"
    );
    std::fs::write(f.dir.join("bin/condor_submit"), FAKE).unwrap();
    std::fs::set_permissions(
        f.dir.join("bin/condor_submit"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "queued");
    assert!(f.record(&id)["cluster"].is_number());
    assert_eq!(f.submits().len(), 2);
}

#[test]
fn background_priority_stays_below_foreground_after_reordering() {
    let farm = Farm::background("background-priority");
    let mut args = farm.bg_args("foreground", "2");
    let placement = args.iter().position(|arg| arg == "--placement").unwrap() + 1;
    args[placement] = "foreground".into();
    let (ok, output, error) = farm.submit_bg_raw(&args);
    assert!(ok, "{error}");
    let foreground: Value = serde_json::from_str(&output).unwrap();
    let foreground = foreground["job"]["id"].as_str().unwrap();
    let background = farm.submit_bg("background", "2");
    let fake = farm.fake();
    for (id, expected) in [
        (foreground, "priority = 0"),
        (&background, "priority = -1000"),
    ] {
        let cluster = farm.cluster(id).to_string();
        let spool = fake["jobs"][cluster]["spool"].as_str().unwrap();
        let submit = std::fs::read_to_string(Path::new(spool).join("job.sub")).unwrap();
        assert!(
            submit.lines().any(|line| line == expected),
            "{id}: {expected}"
        );
    }
    for (id, priority) in [(foreground, "-1000"), (&background, "1000")] {
        let (ok, _, error) = farm.cli(&["reorder", "--job", id, "--priority", priority]);
        assert!(
            !ok && error.contains("priority-outside-placement"),
            "{error}"
        );
    }
    assert_eq!(
        farm.ok(&["reorder", "--job", &background, "--priority", "-1001"])["priority"],
        -1001
    );
}

#[test]
fn sixteen_evictions_end_the_job_and_the_wrapper_holds_the_allowance() {
    // The ceiling counts evicted starts job-wide, while consumed starts
    // stay inside max_attempts. Sixteen reclaims therefore buy fifteen
    // resubmissions, and the record that ends doesn't climb on later
    // reads however often somebody asks.
    let f = Farm::background("epoch-ceiling");
    let id = f.submit_bg("ceiling", "1");
    let mut st = json!(null);
    for n in 1..=16 {
        f.evict(&id, 1);
        st = f.ok(&["status", "--job", &id]);
        if n < 16 {
            assert_eq!(st["job"]["state"], "queued", "eviction {n}: {st}");
            assert_eq!(st["job"]["evictions"], n, "eviction {n}: {st}");
        }
    }
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert_eq!(st["job"]["evictions"], 16, "{st}");
    let reason = st["job"]["result_reason"].as_str().unwrap();
    assert!(reason.starts_with("evictions-exhausted:"), "{reason}");
    assert!(
        reason.contains("background-reclaim:"),
        "reclaim text lost: {reason}"
    );
    // Only the newest reclaim and the start it ended on stay, which is
    // also the only history the shared validator would save.
    assert_eq!(
        attempt_shapes(&st),
        json!([[15, "evicted"], [16, "could_not_run"]]),
        "{st}"
    );
    assert_eq!(
        f.submits().len(),
        16,
        "the first submit and fifteen resubmissions"
    );
    assert!(f.submits()[1..].iter().all(|s| s["lock_free"] == true));
    for _ in 0..2 {
        let again = f.ok(&["status", "--job", &id]);
        assert_eq!(again["job"]["evictions"], 16, "{again}");
        assert_eq!(again["job"]["state"], "could_not_run", "{again}");
    }
    assert_eq!(f.ok(&["queue"])["jobs"][0]["job"]["evictions"], 16);
    assert_eq!(f.submits().len(), 16, "a terminal record resubmitted");

    // The wrapper is the bound a periodic-remove race can't talk past:
    // one consumed start and a reclaim leave this epoch a single start,
    // so local start 2 runs nothing even though max_attempts is 2.
    let id = f.submit_bg("allowance", "2");
    let first = f.cluster(&id);
    f.schedd_cluster(first, 1, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(attempt_shapes(&st), json!([[1, "lease_expired"]]), "{st}");
    f.evict(&id, 2);
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "queued");
    let transfer: Value = serde_json::from_str(
        &std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("farmd-job.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(transfer["max_starts"], 1, "{transfer}");
    assert_eq!(f.run_wrapper(&id, 1), 75);
    assert!(
        !f.dir.join(format!("scratch-{id}/farmd-attempt")).exists(),
        "an extra start ran the profile"
    );
    let result: Value = serde_json::from_str(
        &std::fs::read_to_string(
            f.dir
                .join("state/spool")
                .join(&id)
                .join("farmd-result.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        result["reason"]
            .as_str()
            .unwrap()
            .contains("attempts-exhausted"),
        "{result}"
    );

    // A record the old code left at epoch 16 has no base and no intent,
    // and its eroded history can't be reconstructed. The next reclaim
    // still brings it under the ceiling, once.
    let f = Farm::background("epoch-legacy");
    let id = f.submit_bg("legacy", "1");
    let mut rec = f.record(&id);
    rec["epoch"] = json!(16);
    rec["job"]["evictions"] = json!(16);
    rec.as_object_mut().unwrap().remove("epoch_generation_base");
    rec.as_object_mut().unwrap().remove("resubmit");
    f.write_record(&id, &rec);
    let cluster = f.cluster(&id);
    let mut d = f.fake();
    d["jobs"]
        .as_object_mut()
        .unwrap()
        .get_mut(&cluster.to_string())
        .unwrap()["epoch"] = json!(16);
    f.set_fake(&d);
    f.evict(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .starts_with("evictions-exhausted:"),
        "{st}"
    );
    let evictions = st["job"]["evictions"].clone();
    assert_eq!(
        f.ok(&["status", "--job", &id])["job"]["evictions"],
        evictions
    );
    assert_eq!(f.submits().len(), 1, "a legacy record got another epoch");
}

#[test]
fn queue_resubmits_after_one_query_without_holding_the_lock() {
    // Everything reconciles under the lock, then the tool runs outside
    // it. One broken spool is that job's explanation rather than the
    // whole verb's failure, which is what holding the lock through a
    // submit per evicted job couldn't offer.
    let f = Farm::background("epoch-queue");
    let ids: Vec<String> = ["one", "two", "broken"]
        .iter()
        .map(|key| f.submit_bg(key, "1"))
        .collect();
    for id in &ids {
        f.evict(id, 1);
    }
    let spool = f.dir.join("state/spool").join(&ids[2]);
    std::fs::remove_file(spool.join("job.sub")).unwrap();
    std::fs::create_dir(spool.join("job.sub")).unwrap();
    f.clear_calls();
    let q = f.ok(&["queue"]);
    assert_eq!(f.q_calls().len(), 1, "one condor_q for three evictions");
    let jobs = q["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 3, "{q}");
    for job in &jobs[..2] {
        assert_eq!(job["job"]["state"], "queued", "{q}");
        assert!(
            job["explain"]
                .as_str()
                .unwrap()
                .contains("resubmitted after eviction"),
            "{q}"
        );
    }
    assert_eq!(jobs[2]["job"]["state"], "queued", "{q}");
    assert!(
        jobs[2]["explain"]
            .as_str()
            .unwrap()
            .contains("scheduler-resubmit-pending"),
        "{q}"
    );
    let submits = f.submits();
    assert_eq!(
        submits.len(),
        5,
        "three first submits and two resubmissions"
    );
    assert!(
        submits[3..]
            .iter()
            .all(|s| s["lock_free"] == true && s["epoch"] == 1),
        "{submits:?}"
    );
    assert_eq!(f.record(&ids[2])["resubmit"], "not_started");
    // Fixing the spool lets the next queue finish it, still in one query.
    std::fs::remove_dir(spool.join("job.sub")).unwrap();
    f.clear_calls();
    let q = f.ok(&["queue"]);
    assert_eq!(f.q_calls().len(), 1);
    assert!(
        q["jobs"][2]["explain"]
            .as_str()
            .unwrap()
            .contains("resubmitted after eviction"),
        "{q}"
    );
    assert!(f.record(&ids[2])["cluster"].is_number());
}

#[test]
fn a_capped_pool_generates_and_a_dead_fact_fails_closed() {
    let f = Farm::background("capped-pool");
    let root = f.dir.join("pool");
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    cfg["state_dir"] = json!(root.join("ep1/farmd-state"));
    cfg["profiles"]["check"]["executor"] = json!({"kind": "podman",
        "image": format!("localhost/x@sha256:{}", "a".repeat(64))});
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    let pool = f.dir.join("pool.json");
    std::fs::write(
        &pool,
        json!({"domain": "pool.invalid", "operator_user": "operator", "submitter": "me",
            "condor_image": format!("docker.io/htcondor/htc@sha256:{}", "b".repeat(64)),
            "farmd_binary": "/usr/local/bin/farmd", "state_root": root,
            "server": {"name": "server1", "address": "2001:db8::2", "port": 19618},
            "nodes": [{"name": "ep1", "address": "2001:db8::1", "port": 19620,
                       "worker_config": "worker.json"}],
            "ephemeral_ports": {"low": 32768, "high": 60999},
            "token_lifetime_secs": 86400, "upload_quota_bytes": 1048576,
            "upload_quota_files": 8})
        .to_string(),
    )
    .unwrap();
    // Without the disposable guard a governed pool refuses by name;
    // with it, a capped pool has to actually generate. The name test's
    // ungoverned control and a direct background_extra call let a
    // reserved-then-judged name pass a whole suite.
    let run = |proof: bool| {
        let mut c = Command::new(BIN);
        c.args(["htcondor", "pool-templates", "--config"])
            .arg(&pool);
        if proof {
            c.env("FARMD_GOVERNED_CONDOR_PROOF", "disposable");
        }
        c.output().unwrap()
    };
    assert!(!run(false).status.success());
    let out = run(true);
    let t = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "capped pool: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for want in [
        "PRIVATE_NETWORK_NAME = ep1-bg-private",
        "FarmGoverned = True",
        "SHARED_PORT_PORT = 20620",
        "FarmDeclaredBackgroundSlots < FarmBackgroundConcurrency",
        "Environment=FARMD_GOVERNED_CONDOR_PROOF=disposable",
    ] {
        assert!(t.contains(want), "missing {want}:\n{t}");
    }
    // Rendered protocol keeps its spelling, since the templates name an
    // operator-chosen binary (#3353 farmd-cli-slice2): the launcher
    // unit, the in-container launch shim and the capacity cron all
    // carry the old form, and none of them learned adv.
    for want in [
        "htcondor launcher",
        "htcondor launch",
        "htcondor capacity-ad",
    ] {
        assert!(t.contains(want), "missing {want}:\n{t}");
    }
    assert!(!t.contains("adv htcondor"), "{t}");
    // Governed identity is static, so a fact that vanished or turned
    // invalid reads not-ready rather than as an ungoverned box.
    let (mut fg, mut bg) = governed_ads("ep1");
    for a in [&mut fg, &mut bg] {
        for k in [
            "FarmGovernorSchema",
            "FarmPreset",
            "FarmBand",
            "FarmBandSource",
        ] {
            a.as_object_mut().unwrap().remove(k);
        }
    }
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"], json!([]), "dead fact read as capacity: {q}");
    assert_eq!(q["not_ready_nodes"], json!(["ep1"]), "{q}");
    // Two crons on their own clocks: a band caught mid-change is
    // readiness, never ambiguity that drops the whole node.
    let (fg, mut bg) = governed_ads("ep1");
    bg["FarmBand"] = json!("ceiling");
    bg["FarmDeclaredMemoryBytes"] = json!(0);
    f.set_ads(json!([fg, bg]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["ambiguous_nodes"], json!([]), "{q}");
    assert_eq!(q["workers"][0]["id"], "ep1", "{q}");
}

#[test]
fn unpolled_retries_still_spend_the_allowance() {
    // Starts 1-2 fail setup while nobody polls, so only the reclaim
    // at start 3 reaches the history. Counting remembered attempts
    // gave max_attempts=3 a fresh 3; position gives it the one start
    // it has left, whatever the polling was.
    let f = Farm::background("epoch-unpolled");
    let id = f.submit_bg("unpolled", "3");
    // Memory decoupled like CPUs and disk, with the exact declaration
    // still on the job for START to judge.
    let sub = std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("job.sub")).unwrap();
    assert!(
        sub.contains("request_cpus = 1")
            && sub.contains("request_memory = 128")
            && sub.contains("+FarmMemoryBytes = 300000000"),
        "{sub}"
    );
    f.evict(&id, 3);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    let transfer: Value = serde_json::from_str(
        &std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("farmd-job.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(transfer["max_starts"], 1, "{transfer}");
    let ad = f.fake()["jobs"].as_object().unwrap()[&f.cluster(&id).to_string()].clone();
    assert_eq!(ad["max_retries"], 0, "{ad}");
    assert_eq!(ad["periodic_max"], 1, "{ad}");
}

#[test]
fn the_wrapper_re_derives_the_whole_pinned_claim() {
    // #3146, the authority: a fake Podman profile whose claim
    // `doctor` derives, pinned by hand because no submit path pins
    // one. The wrapper compares the envelope whole just before the
    // plan, so a mismatch spawns nothing and writes no container
    // record, and the coordinator accounts the one it sees.
    let f = Farm::new("manifest-wrapper");
    f.arm_veto();
    let claim = f.podman_profile();
    let worker = std::fs::read_to_string(&f.worker).unwrap();
    let submit = |key: &str| f.submit(key)["job"]["id"].as_str().unwrap().to_string();
    let clear = || {
        let _ = std::fs::remove_file(f.dir.join("ran"));
        let _ = std::fs::remove_file(f.dir.join("podman.log"));
    };
    let container_record = |id: &str| {
        f.dir
            .join(format!("scratch-{id}/farmd-attempt/container.json"))
            .exists()
    };

    // Dark, in every place a pin could hide: the record, the
    // envelope, and the submit file carry nothing, and an unpinned
    // job pays the plan's one image inspection rather than a check
    // nobody asked for.
    let id = submit("dark");
    assert!(f.record(&id).get("expected_manifest_claim").is_none());
    assert!(f.transfer(&id).get("expected_manifest_claim").is_none());
    let sub = std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("job.sub")).unwrap();
    assert!(
        !sub.contains(claim["fingerprint"].as_str().unwrap()) && !sub.contains("FarmManifests"),
        "{sub}"
    );
    assert_eq!(f.run_wrapper(&id, 0), 0);
    assert_eq!(f.result(&id)["outcome"], "succeeded", "{}", f.result(&id));
    assert_eq!(f.podman_calls("image inspect"), 1);

    // The same job pinned to the claim this box proves runs, and
    // the second inspection is the check standing before the plan.
    clear();
    let id = submit("matching");
    f.pin(&id, &claim);
    assert_eq!(f.transfer(&id)["expected_manifest_claim"], claim);
    assert_eq!(f.run_wrapper(&id, 0), 0);
    assert_eq!(f.result(&id)["outcome"], "succeeded", "{}", f.result(&id));
    assert!(f.result(&id).get("giveback").is_none());
    assert_eq!(f.podman_calls("image inspect"), 2);
    assert!(f.dir.join("ran").exists());

    // Whole, not the fingerprint: the pinned fingerprint is the
    // one this box derives, and only the image digest differs.
    // Nothing spawns, no container record stands, the setup
    // timings stay, and the coordinator keeps the attempt, holds
    // the node, and sends the pin back out from the record.
    clear();
    let mut expected = claim.clone();
    expected["image_digest"] = json!("e".repeat(64));
    let id = submit("digest-only");
    f.pin(&id, &expected);
    let cluster = f.cluster(&id);
    assert_eq!(f.run_wrapper(&id, 0), 0, "a giveback ends its cluster");
    let result = f.result(&id);
    assert_eq!(result["outcome"], "could_not_run", "{result}");
    assert_eq!(result["giveback"]["kind"], "manifest_claim_mismatch");
    assert_eq!(result["giveback"]["observed"], claim, "{result}");
    assert_eq!(result["timings"]["cache"], "none", "{result}");
    let reason = result["reason"].as_str().unwrap();
    assert!(
        reason.starts_with(&format!(
            "manifest-claim-mismatch: expected check:hermetic:false:{}:{}, this box re-derived check:hermetic:false:{}:{}; nothing spawned",
            claim["fingerprint"].as_str().unwrap(),
            "e".repeat(64),
            claim["fingerprint"].as_str().unwrap(),
            "b".repeat(64)
        )),
        "{reason}"
    );
    assert!(!f.dir.join("ran").exists(), "the payload spawned");
    assert!(!container_record(&id), "the plan wrote its record");
    f.schedd_cluster(cluster, 4, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(st["job"]["givebacks"], 1, "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "given_back"]]), "{st}");
    assert_eq!(f.transfer(&id)["expected_manifest_claim"], expected);
    assert_eq!(
        f.record(&id)["giveback_holds"][0]["giveback"]["observed"],
        claim
    );

    // An image deleted inside the freshness window, a profile
    // edited into a different claim, one that gained a device the
    // publisher wouldn't have advertised, one deleted outright, and
    // a config that won't load: each gives the attempt back with
    // nothing spawned, and only the edited profile still derives
    // a claim to name.
    let cases = ["image-gone", "edited", "device", "absent", "torn"];
    for key in cases {
        clear();
        let id = submit(key);
        f.pin(&id, &claim);
        match key {
            "image-gone" => std::fs::write(f.dir.join("image-gone"), "").unwrap(),
            "edited" | "device" | "absent" => {
                let mut cfg: Value = serde_json::from_str(&worker).unwrap();
                if key == "edited" {
                    cfg["profiles"]["check"]["argv"] = json!(["/other"]);
                } else if key == "device" {
                    cfg["allowed_submitters"] = json!(["me"]);
                    cfg["profiles"]["check"]["executor"]["devices"] =
                        json!([{"path": "/dev/kvm", "access": "rw"}]);
                } else {
                    let profile = cfg["profiles"]["check"].clone();
                    cfg["profiles"] = json!({"other": profile});
                }
                std::fs::write(&f.worker, cfg.to_string()).unwrap();
            }
            _ => std::fs::write(&f.worker, "{torn").unwrap(),
        }
        assert_eq!(f.run_wrapper(&id, 0), 0, "{key}");
        let result = f.result(&id);
        assert_eq!(
            result["giveback"]["kind"], "manifest_claim_mismatch",
            "{key}: {result}"
        );
        assert!(!f.dir.join("ran").exists(), "{key} spawned");
        assert!(!container_record(&id), "{key} wrote a container record");
        let reason = result["reason"].as_str().unwrap();
        match key {
            "edited" => {
                let observed = &result["giveback"]["observed"];
                assert_ne!(observed["fingerprint"], claim["fingerprint"], "{result}");
                assert_eq!(observed["image_digest"], claim["image_digest"], "{result}");
            }
            "image-gone" => {
                assert!(result["giveback"].get("observed").is_none(), "{result}");
                assert!(
                    reason.contains("re-derived none (image-absent:"),
                    "{reason}"
                );
            }
            "device" => {
                assert!(result["giveback"].get("observed").is_none(), "{result}");
                assert!(reason.contains("device-scheduler-unproven:"), "{reason}");
            }
            "absent" => {
                assert!(result["giveback"].get("observed").is_none(), "{result}");
                assert!(reason.contains("profile-absent: check"), "{reason}");
            }
            _ => {
                assert!(result["giveback"].get("observed").is_none(), "{result}");
                assert!(reason.contains("the worker config won't load:"), "{reason}");
            }
        }
        let _ = std::fs::remove_file(f.dir.join("image-gone"));
        std::fs::write(&f.worker, &worker).unwrap();
    }

    // A veto beside a claim this box still proves whole is an
    // ordinary refusal with its ordinary price, not a giveback the
    // check talked it into.
    clear();
    let id = submit("vetoed");
    f.pin(&id, &claim);
    std::fs::write(f.dir.join("veto"), "").unwrap();
    assert_eq!(f.run_wrapper(&id, 0), 75);
    std::fs::remove_file(f.dir.join("veto")).unwrap();
    let result = f.result(&id);
    assert!(result.get("giveback").is_none(), "{result}");
    assert!(
        result["reason"].as_str().unwrap().starts_with("vetoed:"),
        "{result}"
    );

    // A signal owns a start the wrapper was about to give back.
    // The same digest-only pin that earned a giveback above sits
    // beside a healthy image here, so the plan after the check can
    // succeed and the signal check after it is what must answer. A
    // shell shim in front of the fake runtime blocks this start's
    // first runtime call while the test TERMs the wrapper child it
    // spawned and recorded: admission and a job with no input make
    // none, so that call is the manifest probe. Materialisation
    // can't place the
    // signal here, because `worker::git` notices it and cancels
    // before the check ever sees the mismatch.
    clear();
    let id = submit("signalled");
    f.pin(&id, &expected);
    let runtime = f.dir.join("podman");
    let real_runtime = f.dir.join("podman-real");
    std::fs::rename(&runtime, &real_runtime).unwrap();
    std::fs::write(
        &runtime,
        format!(
            "#!/bin/sh\nif [ ! -e '{}' ]; then : > '{}'; while [ ! -e '{}' ]; do sleep 0.01; done; fi\nexec '{}' \"$@\"\n",
            f.dir.join("wrapper-termed").display(),
            f.dir.join("wrapper-termed").display(),
            f.dir.join("wrapper-release").display(),
            real_runtime.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child = f.spawn_wrapper_path(&id, Some("NumJobStarts = 0\n"), None);
    for _ in 0..6000 {
        if f.dir.join("wrapper-termed").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        f.dir.join("wrapper-termed").exists(),
        "the probe never met the shim"
    );
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    std::fs::write(f.dir.join("wrapper-release"), "").unwrap();
    let code = f.finish_wrapper(&id, child);
    std::fs::rename(&real_runtime, &runtime).unwrap();
    assert_eq!(code, 75, "a signalled start spends its attempt");
    let result = f.result(&id);
    assert_eq!(result["outcome"], "could_not_run", "{result}");
    assert!(result.get("giveback").is_none(), "{result}");
    assert!(
        result["reason"]
            .as_str()
            .unwrap()
            .starts_with("cancelled during setup; nothing spawned"),
        "{result}"
    );
    // Two inspections are what place the signal: the check derived
    // the mismatch and the plan still ran after it, where an early
    // cancel would show none and a giveback only one.
    assert_eq!(f.podman_calls("image inspect"), 2);
    assert!(!f.dir.join("ran").exists(), "the payload spawned");
    assert!(!container_record(&id), "the plan's record wasn't discarded");

    // A pin spelled unlike a claim, and one on background work, are
    // broken envelopes rather than mismatches: ordinary
    // could-not-run, and no node held for a claim no publisher made.
    for (key, pin, background) in [
        (
            "leased-pin",
            {
                let mut c = claim.clone();
                c["leased"] = json!(true);
                c
            },
            false,
        ),
        (
            "short-pin",
            {
                let mut c = claim.clone();
                c["fingerprint"] = json!("abc");
                c
            },
            false,
        ),
        ("background-pin", claim.clone(), true),
    ] {
        clear();
        let id = submit(key);
        let spool = f.dir.join("state/spool").join(&id).join("farmd-job.json");
        let mut transfer = f.transfer(&id);
        transfer["expected_manifest_claim"] = pin;
        if background {
            transfer["job"]["spec"]["placement"] = json!("background");
        }
        std::fs::write(&spool, transfer.to_string()).unwrap();
        assert_eq!(f.run_wrapper(&id, 0), 75, "{key}");
        let result = f.result(&id);
        assert!(result.get("giveback").is_none(), "{key}: {result}");
        assert!(
            result["reason"]
                .as_str()
                .unwrap()
                .starts_with("bad-transfer:"),
            "{key}: {result}"
        );
        assert!(!f.dir.join("ran").exists(), "{key} spawned");
    }

    // One config load, shown where it can fail: a git shim tears
    // the worker config during bundle setup, after the wrapper
    // loaded it and before the check. A reload anywhere after that
    // would refuse this job, so a success is the loaded config
    // judging admission, the claim, and the plan alike.
    let repo = f.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.invalid"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("file.txt"), "exact-bytes\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let (commit, tree) = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "HEAD^{tree}"]),
    );
    git(&[
        "bundle",
        "create",
        f.dir.join("run.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    let id = f.ok(&[
        "submit",
        "--idempotency-key",
        "single-load",
        "--profile",
        "check",
        "--class",
        "ci",
        "--cpu-millicores",
        "1500",
        "--memory-bytes",
        "268435456",
        "--require",
        "linux",
        "--bundle",
        f.dir.join("run.bundle").to_str().unwrap(),
        "--commit",
        &commit,
        "--tree",
        &tree,
        "--output",
        "out.txt",
        "--output",
        "empty.txt",
    ])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.pin(&id, &claim);
    let real_git = std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("git"))
                .find(|g| g.is_file())
        })
        .expect("git on PATH");
    let shim = f.dir.join("git-bin");
    std::fs::create_dir_all(&shim).unwrap();
    std::fs::write(
        shim.join("git"),
        format!(
            "#!/bin/sh\nif [ ! -e '{}' ]; then : > '{}'; printf '{{torn' > '{}'; fi\nexec '{}' \"$@\"\n",
            f.dir.join("config-edited").display(),
            f.dir.join("config-edited").display(),
            f.worker.display(),
            real_git.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(shim.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    clear();
    let path = format!(
        "{}:{}",
        shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    assert_eq!(
        f.run_wrapper_path(&id, Some("NumJobStarts = 0\n"), Some(Path::new(&path))),
        0
    );
    assert!(
        f.dir.join("config-edited").exists(),
        "setup never met the shim"
    );
    assert_eq!(std::fs::read_to_string(&f.worker).unwrap(), "{torn");
    assert_eq!(f.result(&id)["outcome"], "succeeded", "{}", f.result(&id));
    assert!(f.dir.join("ran").exists());
    std::fs::write(&f.worker, &worker).unwrap();
}

#[test]
fn the_wrapper_catches_drift_inside_the_admission_wait() {
    use std::io::{Read, Write};
    // Why the launcher's check can't be the authority (#3146): this
    // job's claim proves whole before the wait, the image goes away
    // while backfill work still holds the box, and only the
    // wrapper's own re-derivation can see it. The real launcher and
    // the real wrapper run throughout; the fake ceiling is Podman.
    let f = Farm::new("manifest-wait");
    let claim = f.podman_profile();
    let root = f.dir.join("execute");
    std::fs::create_dir_all(&root).unwrap();
    let socket = f.dir.join("launcher/launcher.sock");
    let _launcher = Launcher(
        Command::new(BIN)
            .args(["htcondor", "launcher", "--config"])
            .arg(&f.worker)
            .args(["--node", "ep1", "--socket"])
            .arg(&socket)
            .args(["--execute-root"])
            .arg(&root)
            .spawn()
            .unwrap(),
    );
    let wait = |what: &str, cond: &dyn Fn() -> bool| {
        for _ in 0..6000 {
            if cond() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    };
    wait("the launcher socket", &|| socket.exists());
    // The first manifest pass, so its runtime calls can't be
    // mistaken for the candidate's check below.
    wait("the manifest fact", &|| {
        f.dir.join("w-state/capacity/manifests.json").exists()
    });
    let scratch = |name: &str, key: &str| {
        let id = f.submit(key)["job"]["id"].as_str().unwrap().to_string();
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".job.ad"), "NumJobStarts = 0\n").unwrap();
        (id, dir)
    };
    let place = |id: &str, dir: &Path| {
        std::fs::copy(
            f.dir.join("state/spool").join(id).join("farmd-job.json"),
            dir.join("farmd-job.json"),
        )
        .unwrap();
    };
    let (slow_id, slow) = scratch("slow", "slow");
    let mut transfer = f.transfer(&slow_id);
    transfer["job"]["spec"]["class"] = json!("backfill");
    transfer["job"]["spec"]["resources"]["cpus"] = json!(3);
    transfer["job"]["spec"]["resources"]["cpu_millicores"] = json!(3000);
    std::fs::write(
        f.dir
            .join("state/spool")
            .join(&slow_id)
            .join("farmd-job.json"),
        transfer.to_string(),
    )
    .unwrap();
    place(&slow_id, &slow);
    let (prim_id, prim) = scratch("prim", "prim");
    f.pin(&prim_id, &claim);
    place(&prim_id, &prim);

    let ask = |socket: PathBuf, scratch: PathBuf| -> Value {
        let mut s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.write_all(format!("{}\n", json!({"cwd": scratch})).as_bytes())
            .unwrap();
        let mut b = Vec::new();
        s.read_to_end(&mut b).unwrap();
        serde_json::from_slice(&b).unwrap()
    };
    let slow_t = {
        let (socket, slow) = (socket.clone(), slow.clone());
        std::thread::spawn(move || ask(socket, slow))
    };
    wait("backfill work to start", &|| {
        f.dir.join("slow-started").exists()
    });
    let before = f.podman_calls("image inspect");
    let prim_t = {
        let (socket, prim) = (socket.clone(), prim.clone());
        std::thread::spawn(move || ask(socket, prim))
    };
    // The candidate's launcher check, proved by its own runtime
    // call: after this the job is in the admission wait, and the
    // image it just proved can go away.
    wait("the launcher's claim check", &|| {
        f.podman_calls("image inspect") > before
    });
    std::fs::write(f.dir.join("image-gone"), "").unwrap();
    let _ = std::fs::remove_file(f.dir.join("ran"));
    std::fs::write(f.dir.join("release"), "").unwrap();
    assert_eq!(slow_t.join().unwrap()["rc"], 0);
    let answer = prim_t.join().unwrap();
    assert_eq!(answer["rc"], 0, "{answer}");
    let result: Value =
        serde_json::from_str(&std::fs::read_to_string(prim.join("farmd-result.json")).unwrap())
            .unwrap();
    assert_eq!(result["outcome"], "could_not_run", "{result}");
    assert_eq!(result["giveback"]["kind"], "manifest_claim_mismatch");
    assert!(result["giveback"].get("observed").is_none(), "{result}");
    assert!(
        result["reason"]
            .as_str()
            .unwrap()
            .contains("re-derived none (image-absent:"),
        "{result}"
    );
    // Setup timings are the wrapper's signature here: the launcher
    // writes none, so this refusal can't be its early check
    // arriving late.
    assert_eq!(result["timings"]["cache"], "none", "{result}");
    assert!(!f.dir.join("ran").exists(), "the payload spawned");
    assert!(!prim.join("farmd-attempt/container.json").exists());
}

#[test]
fn a_typed_giveback_keeps_the_attempt_and_holds_the_node() {
    // #3146, dark: no submit path pins a claim, so this fixture
    // pins the record by hand to the claim `doctor` derives for a
    // fake Podman profile, then writes one giveback result itself.
    // A veto beside that matching claim spends its attempt first,
    // through the real wrapper, and the giveback after it doesn't
    // -- the new epoch still has the start the ordinary fault left
    // it, carries the pin from the record alone, and runs.
    let f = Farm::new("giveback");
    f.set_inventory(Some(json!(["ep1", "ep2"])));
    f.arm_veto();
    let claim = f.podman_profile();
    let id = f.ok(&[
        "submit",
        "--idempotency-key",
        "giveback",
        "--profile",
        "check",
        "--class",
        "ci",
        "--cpu-millicores",
        "1500",
        "--memory-bytes",
        "268435456",
        "--require",
        "linux",
        "--max-attempts",
        "2",
        "--output",
        "out.txt",
        "--output",
        "empty.txt",
    ])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.pin(&id, &claim);
    let first = f.cluster(&id);
    std::fs::write(f.dir.join("veto"), "").unwrap();
    f.schedd_cluster(first, 2, 0);
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "running");
    f.exit_cluster(&id, first, f.run_wrapper(&id, 0));
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    std::fs::remove_file(f.dir.join("veto")).unwrap();

    f.give_back(&id, 2);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("resubmitted after giveback (epoch 1)"),
        "{st}"
    );
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "given_back"]]),
        "{st}"
    );
    assert_eq!(st["job"]["givebacks"], 1, "{st}");
    assert!(st["job"].get("evictions").is_none(), "{st}");
    assert_eq!(st["job"]["missing_outputs"], json!([]), "{st}");
    // The setup timings the wrapper measured before the check stay,
    // because a giveback that lost them couldn't be counted.
    assert_eq!(st["job"]["attempts"][1]["timings"]["fetch_ms"], 1, "{st}");
    let reason = st["job"]["attempts"][1]["reason"].as_str().unwrap();
    assert!(
        reason.contains("giveback manifest_claim_mismatch observed") && reason.contains("ep1"),
        "{reason}"
    );
    let second = f.cluster(&id);
    assert_ne!(second, first);
    // The hold, node by node and durable beside the epoch, with the
    // submit file carrying exactly the term the evaluator cases
    // judge: another node, a publication past the skew margin, or
    // the backoff.
    let rec = f.record(&id);
    let hold = &rec["giveback_holds"][0];
    assert_eq!(rec["giveback_holds"].as_array().unwrap().len(), 1, "{rec}");
    assert_eq!(hold["node"], "ep1", "{hold}");
    assert_eq!(hold["count"], 1, "{hold}");
    assert_eq!(
        hold["giveback"]["observed"]["fingerprint"],
        "a".repeat(64),
        "{hold}"
    );
    let (refused, until) = (
        hold["refused_secs"].as_u64().unwrap(),
        hold["until_secs"].as_u64().unwrap(),
    );
    assert_eq!(until - refused, 300, "{hold}");
    let sub = std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("job.sub")).unwrap();
    assert!(
        sub.contains(&format!(
            "(FarmNode != \"ep1\" || (FarmManifestsObserved ?: 0) > {} || time() >= {until})",
            refused + 30
        )),
        "{sub}"
    );
    // One allowance in the submit file, the transfer, and the
    // wrapper: the ordinary fault spent one of two, the giveback
    // spent none, and the envelope is a fresh job again.
    let transfer: Value = serde_json::from_str(
        &std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("farmd-job.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(transfer["max_starts"], 1, "{transfer}");
    assert_eq!(transfer["job"]["attempts"], json!([]), "{transfer}");
    assert!(transfer["job"].get("givebacks").is_none(), "{transfer}");
    // The pin came back from the record, whole, and only in the
    // envelope: no requirement renders a claim yet, so the submit
    // file carries neither the fingerprint nor a token term.
    assert_eq!(transfer["expected_manifest_claim"], claim, "{transfer}");
    assert!(
        !sub.contains(claim["fingerprint"].as_str().unwrap())
            && !sub.contains("FarmManifests =")
            && !sub.contains("split(FarmManifests"),
        "a manifest requirement rode along:\n{sub}"
    );
    let ad = f.fake()["jobs"].as_object().unwrap()[&second.to_string()].clone();
    assert_eq!(ad["max_retries"], 0, "{ad}");
    assert_eq!(ad["periodic_max"], 1, "{ad}");

    f.schedd_cluster(second, 2, 0);
    f.exit_cluster(&id, second, f.run_wrapper(&id, 0));
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "succeeded", "{st}");
    assert_eq!(
        attempt_shapes(&st),
        json!([[1, "could_not_run"], [2, "given_back"], [3, "succeeded"]]),
        "{st}"
    );

    // Position, not polling, as with evictions: two unpolled starts
    // and a giveback at the third leave max_attempts=3 one start.
    let id = f.submit_attempts("giveback-unpolled", "3")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.give_back(&id, 3);
    assert_eq!(f.ok(&["status", "--job", &id])["job"]["state"], "queued");
    let transfer: Value = serde_json::from_str(
        &std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("farmd-job.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(transfer["max_starts"], 1, "{transfer}");
}

#[test]
fn a_reorder_survives_a_giveback_and_a_manual_hold_doesnt_free_the_node() {
    // Queue control and givebacks meet in write_spool, where the
    // record priority rides beside the giveback holds. The record
    // alone can't prove that union, since a resubmission doesn't
    // clear it, so this reads the submit file and the fake schedd's
    // own JobPrio: passing None for the priority would render CI's
    // class default in both places. One continuous shape also pins
    // the neighbour -- a manual hold on the new epoch, a reorder
    // while held, a release that doesn't free the refusing node, and
    // a second giveback carrying the held value.
    let f = Farm::new("giveback-queue-control");
    f.set_inventory(Some(json!(["ep1", "ep2"])));
    let id = f.submit_attempts("giveback-queue-control", "2")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.ensure_pinned(&id);
    let first = f.cluster(&id);
    assert_eq!(
        f.ok(&["reorder", "--job", &id, "--priority", "-12"])["priority"],
        -12
    );
    let term = |f: &Farm| {
        let hold = f.record(&id)["giveback_holds"][0].clone();
        format!(
            "(FarmNode != \"ep1\" || (FarmManifestsObserved ?: 0) > {} || time() >= {})",
            hold["refused_secs"].as_u64().unwrap() + 30,
            hold["until_secs"].as_u64().unwrap()
        )
    };
    let sub = |f: &Farm| {
        std::fs::read_to_string(f.dir.join("state/spool").join(&id).join("job.sub")).unwrap()
    };

    f.give_back(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "given_back"]]), "{st}");
    let second = f.cluster(&id);
    assert_ne!(second, first);
    assert!(sub(&f).contains("priority = -12\n"), "{}", sub(&f));
    assert!(sub(&f).contains(&term(&f)), "{}", sub(&f));
    assert_eq!(
        f.fake()["jobs"][&second.to_string()]["priority"],
        -12,
        "the schedd job didn't get the reorder"
    );

    // The manual hold is schedd state and the giveback hold is a
    // Requirements term, so neither verb reaches the other.
    let st = f.ok(&["hold", "--job", &id]);
    assert_eq!(st["job"]["state"], "waiting", "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "given_back"]]), "{st}");
    assert_eq!(st["job"]["givebacks"], 1, "{st}");
    assert_eq!(f.record(&id)["giveback_holds"].as_array().unwrap().len(), 1);
    assert_eq!(
        f.ok(&["reorder", "--job", &id, "--priority", "37"])["priority"],
        37
    );
    let st = f.ok(&["release", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(
        sub(&f).contains(&term(&f)),
        "releasing the manual hold freed the node:\n{}",
        sub(&f)
    );

    f.give_back(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    // Only the newest giveback attempt stays, as the shared
    // validator allows one; the count is what keeps the first one
    // visible.
    assert_eq!(attempt_shapes(&st), json!([[2, "given_back"]]), "{st}");
    assert_eq!(st["job"]["givebacks"], 2, "{st}");
    assert_eq!(st["priority"], 37, "{st}");
    assert!(sub(&f).contains("priority = 37\n"), "{}", sub(&f));
    assert!(sub(&f).contains(&term(&f)), "{}", sub(&f));
    let third = f.cluster(&id);
    assert_ne!(third, second);
    assert_eq!(f.fake()["jobs"][&third.to_string()]["priority"], 37);
    assert_eq!(f.record(&id)["giveback_holds"][0]["count"], 2);
}

#[test]
fn sixteen_givebacks_end_the_job_and_the_backoff_caps() {
    // A stale ad can't spend the allowance, and a condition nobody
    // fixes can't resubmit forever either. Sixteen givebacks buy
    // fifteen resubmissions, the node's backoff doubles to the
    // staleness cap and stops there, and the terminal record doesn't
    // climb on later reads.
    let f = Farm::new("giveback-ceiling");
    let id = f.submit_attempts("ceiling", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut st = json!(null);
    for n in 1..=16 {
        f.give_back(&id, 1);
        st = f.ok(&["status", "--job", &id]);
        if n < 16 {
            assert_eq!(st["job"]["state"], "queued", "giveback {n}: {st}");
            assert_eq!(st["job"]["givebacks"], n, "giveback {n}: {st}");
        }
        if n == 2 || n == 16 {
            let hold = f.record(&id)["giveback_holds"][0].clone();
            assert_eq!(hold["count"], n, "{hold}");
            assert_eq!(
                hold["until_secs"].as_u64().unwrap() - hold["refused_secs"].as_u64().unwrap(),
                if n == 2 { 600 } else { 900 },
                "{hold}"
            );
        }
    }
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert_eq!(st["job"]["givebacks"], 16, "{st}");
    let reason = st["job"]["result_reason"].as_str().unwrap();
    assert!(reason.starts_with("givebacks-exhausted:"), "{reason}");
    assert!(reason.contains("manifest_claim_mismatch"), "{reason}");
    assert_eq!(
        attempt_shapes(&st),
        json!([[15, "given_back"], [16, "could_not_run"]]),
        "{st}"
    );
    assert_eq!(
        f.submits().len(),
        16,
        "the first submit and fifteen resubmissions"
    );
    for _ in 0..2 {
        let again = f.ok(&["status", "--job", &id]);
        assert_eq!(again["job"]["givebacks"], 16, "{again}");
        assert_eq!(again["job"]["state"], "could_not_run", "{again}");
    }
    assert_eq!(f.submits().len(), 16, "a terminal record resubmitted");
}

#[test]
fn only_a_typed_foreground_giveback_is_attempt_free() {
    // Every fence keeps the ordinary result and spends the attempt,
    // because the alternative -- a missing result -- would lose the
    // reason a person needs. The first case is the load-bearing
    // one: the words alone buy nothing, however they're spelled.
    let f = Farm::new("giveback-fences");
    let claim = json!({"kind": "manifest_claim_mismatch",
        "observed": {"mode": "hermetic", "leased": false,
                     "fingerprint": "a".repeat(64), "image_digest": "b".repeat(64)}});
    let cases = [
        (
            "prefix",
            "ep1",
            "manifest-claim-mismatch: the ad promised a claim this box can't derive",
            json!({}),
        ),
        (
            "bad-claim",
            "ep1",
            "x",
            json!({"giveback": {"kind": "manifest_claim_mismatch",
                "observed": {"mode": "hermetic", "leased": true,
                             "fingerprint": "a".repeat(64),
                             "image_digest": "b".repeat(64)}}}),
        ),
        (
            "ran",
            "ep1",
            "x",
            json!({"giveback": claim.clone(), "exit_code": 1}),
        ),
        ("foreign", "fake9", "x", json!({"giveback": claim.clone()})),
        // Custody only the wrapper reported. The launcher rewrites
        // custody it owns before this ever arrives, so this is the
        // wrapper's own sentence -- the one direction result text
        // may decide, since it can refuse a giveback but not earn one.
        (
            "custody",
            "ep1",
            "container-custody-unproven: records retained",
            json!({"giveback": claim.clone()}),
        ),
    ];
    for (key, worker, reason, extra) in cases {
        let id = f.submit_attempts(key, "1")["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let cluster = f.cluster(&id);
        if worker == "fake9" {
            f.schedd_node(cluster, "fake9");
        }
        // Pinned, so each fence is the only thing between this
        // start and an attempt-free resubmission.
        f.ensure_pinned(&id);
        f.could_not_run(&id, 1, worker, reason, extra);
        f.schedd_cluster(cluster, 4, 1);
        let st = f.ok(&["status", "--job", &id]);
        assert_eq!(st["job"]["state"], "could_not_run", "{key}: {st}");
        assert!(st["job"].get("givebacks").is_none(), "{key}: {st}");
        assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{key}");
    }
    // The record's pin is what keeps this dark. Submit writes none,
    // so a typed field beside an unpinned job -- an edited envelope
    // is the obvious way to get one -- spends its attempt, and so
    // does a mismatch whose observed claim is the pinned one.
    for (key, pin) in [
        ("unpinned", None),
        ("agreeing", Some(claim["observed"].clone())),
    ] {
        let id = f.submit_attempts(key, "1")["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        if let Some(pin) = &pin {
            f.pin(&id, pin);
        } else {
            assert!(f.record(&id).get("expected_manifest_claim").is_none());
            assert!(f.transfer(&id).get("expected_manifest_claim").is_none());
        }
        let cluster = f.cluster(&id);
        f.could_not_run(&id, 1, "ep1", "x", json!({"giveback": claim.clone()}));
        f.schedd_cluster(cluster, 4, 1);
        let st = f.ok(&["status", "--job", &id]);
        assert_eq!(st["job"]["state"], "could_not_run", "{key}: {st}");
        assert!(st["job"].get("givebacks").is_none(), "{key}: {st}");
        assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{key}");
    }

    // A stale start's giveback isn't this start's to claim.
    let id = f.submit_attempts("stale-giveback", "2")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cluster = f.cluster(&id);
    f.giveback_result(&id, 1);
    f.schedd_cluster(cluster, 4, 2);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .starts_with("wrapper-result-missing:"),
        "{st}"
    );

    // An extra start's giveback isn't the last allowed attempt's
    // either. The result names generation 1, which is where the
    // clamped ad generation lands too, so the allowance is the
    // only fence between this and an attempt-free resubmission.
    let id = f.submit_attempts("extra-giveback", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cluster = f.cluster(&id);
    f.giveback_result(&id, 1);
    f.schedd_cluster(cluster, 4, 2);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    assert!(
        st["job"]["result_reason"]
            .as_str()
            .unwrap()
            .starts_with("attempts-exhausted: 2 starts in this epoch, allowance 1"),
        "{st}"
    );
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");

    // A giveback ran nothing, so an upload intent beside it is a
    // shape that says otherwise: the typed field drops and the
    // ordinary refusal spends the attempt, upload unpromoted.
    let id = f.submit_attempts("upload-giveback", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cluster = f.cluster(&id);
    f.ensure_pinned(&id);
    f.could_not_run(
        &id,
        1,
        "ep1",
        "x",
        json!({"giveback": claim.clone(),
               "upload": {"job_id": id, "generation": 1, "worker": "ep1",
                          "files": [{"path": "out.txt", "sha256": "c".repeat(64),
                                     "bytes": 1, "executable": false}],
                          "bundle_sha256": "d".repeat(64), "bundle_bytes": 2}}),
    );
    f.schedd_cluster(cluster, 4, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    assert_eq!(st["job"]["artifacts"], json!([]), "{st}");

    // A giveback seen on a requeued poll closes as an ordinary
    // could-not-run on the same cluster. The wrapper's exit 0 is
    // supposed to complete the cluster, so one back in the queue
    // is a start the schedd still owns, and resubmitting beside it
    // would run the job twice.
    let id = f.submit_attempts("requeued-giveback", "2")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cluster = f.cluster(&id);
    let submits = f.submits().len();
    f.giveback_result(&id, 1);
    f.schedd_cluster(cluster, 1, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    assert_eq!(f.record(&id)["cluster"], cluster, "{}", f.record(&id));
    assert!(f.record(&id).get("resubmit").is_none(), "{}", f.record(&id));
    assert_eq!(
        f.submits().len(),
        submits,
        "a requeued giveback resubmitted"
    );

    // A cancel that reconciles the giveback itself ends the job
    // under the lock, rather than resubmitting it under a hold just
    // to remove it again.
    let id = f.submit_attempts("cancel-giveback", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.give_back(&id, 1);
    let submits = f.submits().len();
    let st = f.ok(&["cancel", "--job", &id]);
    assert_eq!(st["job"]["state"], "cancelled", "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "given_back"]]), "{st}");
    assert_eq!(
        f.submits().len(),
        submits,
        "a cancelled giveback resubmitted"
    );

    // The cancel fence itself is a different race, and the order is
    // the whole fixture: the tombstone lands while the job runs,
    // before the cluster completes, so reconcile promotes it on
    // the completed ad and `finish` judges the giveback with the
    // cancel already requested. Cancelling afterwards, as above,
    // reconciles the giveback first and never reaches this.
    let id = f.submit_attempts("tombstone-giveback", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let cluster = f.cluster(&id);
    let mut rec = f.record(&id);
    rec["cancel_tombstone"] = json!(true);
    f.write_record(&id, &rec);
    let submits = f.submits().len();
    f.giveback_result(&id, 1);
    f.schedd_cluster(cluster, 4, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert_eq!(st["job"]["cancel_requested"], true, "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    assert!(f.record(&id).get("resubmit").is_none(), "{}", f.record(&id));
    assert_eq!(
        f.submits().len(),
        submits,
        "a tombstoned giveback resubmitted"
    );

    // The holds are the givebacks, node by node, so a record whose
    // holds don't account for its total doesn't load: the extra
    // giveback would buy an attempt-free start in the allowance
    // with no node held for it. Last on this farm, since a corrupt
    // record refuses every verb that reads the store.
    let id = f.submit_attempts("corrupt-holds", "1")["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.give_back(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["givebacks"], 1, "{st}");
    let mut rec = f.record(&id);
    assert_eq!(rec["giveback_holds"].as_array().unwrap().len(), 1, "{rec}");
    rec["job"]["givebacks"] = json!(2);
    f.write_record(&id, &rec);
    let (ok, _, err) = f.cli(&["status", "--job", &id]);
    assert!(!ok, "a record with unaccounted givebacks loaded");
    assert!(
        err.contains("corrupt-record") && err.contains("givebacks 2 holds 1"),
        "{err}"
    );

    // Background work keeps the reclaim and takes no manifest
    // giveback, since a background ad lends no claim. The reclaim
    // beside it still resubmits attempt-free, which is the proved
    // path this slice didn't move.
    let f = Farm::background("giveback-background");
    let id = f.submit_bg("bg-giveback", "1");
    f.give_back(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"].get("givebacks").is_none(), "{st}");
    let id = f.submit_bg("bg-reclaim", "1");
    f.evict(&id, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "queued", "{st}");
    assert_eq!(st["job"]["evictions"], 1, "{st}");
    assert!(
        st["explain"]
            .as_str()
            .unwrap()
            .contains("resubmitted after eviction (epoch 1)"),
        "{st}"
    );
    // The same reclaim with custody unproven, in the exact reason
    // the launcher's every-exit fixture pins for its proved stop:
    // `finish` refuses it, so it spends the attempt and nothing
    // resubmits beside the held envelope. Either half of the pair
    // can disappear on its own -- the sentence the launcher writes,
    // or the fence here -- which is why both are spelled out.
    let id = f.submit_bg("bg-reclaim-held", "1");
    let cluster = f.cluster(&id);
    let submits = f.submits().len();
    f.could_not_run(
        &id,
        1,
        "ep1",
        "background-reclaim: higher work needs this box; the wrapper stopped its container first; container-custody-unproven: envelope held the profile this box has isn't the one its ad promised; nothing spawned",
        json!({}),
    );
    f.schedd_cluster(cluster, 4, 1);
    let st = f.ok(&["status", "--job", &id]);
    assert_eq!(st["job"]["state"], "could_not_run", "{st}");
    assert!(st["job"].get("evictions").is_none(), "{st}");
    assert_eq!(attempt_shapes(&st), json!([[1, "could_not_run"]]), "{st}");
    assert!(f.record(&id).get("resubmit").is_none(), "{}", f.record(&id));
    assert_eq!(
        f.submits().len(),
        submits,
        "a held reclaim resubmitted attempt-free"
    );
    // A background record carrying a pin doesn't load at all, which
    // is why the giveback above had no pin to hide behind. Last on
    // this farm, for the corrupt record's reason.
    let mut rec = f.record(&id);
    rec["expected_manifest_claim"] = claim["observed"].clone();
    f.write_record(&id, &rec);
    let (ok, _, err) = f.cli(&["status", "--job", &id]);
    assert!(!ok, "a background pin loaded");
    assert!(
        err.contains("corrupt-record") && err.contains("expected_manifest_claim"),
        "{err}"
    );
}
