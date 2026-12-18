//! HTCondor backend contract (#3008 job-farm-prototype): the exact
//! client CLI against fake `condor_submit/q/rm/status` tools (JSON
//! ClassAds, state beside the fake config), with the real wrapper
//! running the real profile between submit and completion. The live
//! pool is `rs/farmd/htcondor-demo.py`; this pins the mapping,
//! idempotency, quarantine, and refusals without one.

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);

const FAKE: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, re, sys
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
    if d.get("submit_mode") == "refuse":
        d["next"] -= 1; save()
        print("schedd refused the transaction", file=sys.stderr); sys.exit(1)
    d["jobs"][c] = {"id": re.search(r'FarmdJobId = "([^"]+)"', sub).group(1),
                    "status": 1, "starts": 0, "spool": os.getcwd(), "proc": 0,
                    "max_retries": one(r"^max_retries = (\d+)$"),
                    "success_exit_code": one(r"^success_exit_code = (\d+)$"),
                    "periodic_max": one(r"^periodic_remove = \(NumJobStarts > (\d+)\)$")}
    save()
    # lose-id: the job landed, the reply never names it (a timeout or
    # an unparsable answer after the schedd accepted).
    print("submitted, probably" if d.get("submit_mode") == "lose-id" else f"{c}.0 - {c}.0")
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
              "ExitCode": j.get("exit", 0)}
        if j["starts"] or j["status"] in (2, 6, 7):
            ad["MachineAttrFarmNode0"] = j.get("node", "ep1")
        if "hold" in j: ad["HoldReason"] = j["hold"]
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
        for tool in ["condor_submit", "condor_q", "condor_rm", "condor_status"] {
            let f = bin.join(tool);
            std::fs::write(&f, FAKE).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(dir.join("condor_config"), "# fake\n").unwrap();
        std::fs::write(
            dir.join("fake.json"),
            json!({"next": 41, "jobs": {}, "ads": [
                {"Name": "slot1@ep", "FarmNode": "ep1",
                 "FarmProfiles": "check:ci:none,check:batch:none",
                 "FarmLabels": "linux", "FarmDataTier": "internal", "PartitionableSlot": true, "SlotTypeId": 1,
                 "MyAddress": "<[2001:db8::1]:19620?CCBID=[2001:db8::2]:19618&PrivNet=ep1-private>", "Cpus": 4, "TotalCpus": 4,
                 "Memory": 8192, "TotalMemory": 8192, "Disk": 20000000,
                 "TotalDisk": 20000000, "State": "Unclaimed",
                 "LastHeardFrom": now_secs(), "FarmCapacityObserved": now_secs()},
                // A claim outside the inventory: never shown, never matched.
                {"Name": "slot1@fake", "FarmNode": "fake9",
                 "FarmProfiles": "check:ci:none", "FarmLabels": "linux",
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
        let out = Command::new(BIN)
            .args(["htcondor", "wrapper", "--config"])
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
            .output()
            .unwrap();
        // The retry-bit contract, never loosened (#3068): a
        // written could_not_run exits 75, a job that ran or
        // aborted exits 0, and an early error (no result) is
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
                if r["outcome"] == "could_not_run" {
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
        "FarmProfiles": "check:ci:none,check:batch:none",
        "FarmLabels": "linux", "FarmDataTier": "internal", "PartitionableSlot": true,
        "SlotTypeId": 1, "MyAddress": "<[2001:db8::1]:19620?CCBID=[2001:db8::2]:19618&PrivNet=ep-private>",
        "Cpus": 4, "TotalCpus": 4,
        "Memory": 8192, "TotalMemory": 8192, "Disk": 20000000,
        "TotalDisk": 20000000, "State": "Unclaimed",
        "LastHeardFrom": now_secs(), "FarmCapacityObserved": now_secs()});
    if let Some(name) = name {
        ad["Name"] = json!(name);
    }
    ad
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
        attrs.contains("FarmProfiles = \"check:ci:none,check:batch:none\""),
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
        "member(\"check:ci:none\", split(FarmProfiles, \",\"))",
        "member(\"linux\", split(FarmLabels, \",\"))",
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
    // (the suffix after the last `@`), totals come from the largest,
    // the claimed slot is counted running, and the empty list is
    // present rather than omitted.
    let f = Farm::new("collapse");
    let mut partitionable = startd_ad(Some("slot1@ep"), "ep1");
    partitionable["Cpus"] = json!(2);
    let mut dynamic = startd_ad(Some("slot1_1@ep"), "ep1");
    dynamic["State"] = json!("Claimed");
    dynamic["Cpus"] = json!(2);
    dynamic["TotalCpus"] = json!(2);
    dynamic["TotalMemory"] = json!(4096);
    f.set_ads(json!([partitionable, dynamic]));
    let q = f.ok(&["queue"]);
    assert_eq!(q["workers"].as_array().unwrap().len(), 1, "{q}");
    assert_eq!(q["workers"][0]["id"], "ep1", "{q}");
    assert_eq!(q["workers"][0]["ad"]["cpus"], 4, "{q}");
    assert_eq!(q["workers"][0]["ad"]["memory_bytes"], 8192u64 << 20, "{q}");
    assert_eq!(q["workers"][0]["ad"]["free_cpus"], 2, "{q}");
    assert_eq!(q["workers"][0]["ad"]["running"], 1, "{q}");
    assert_eq!(q["ambiguous_nodes"], json!([]), "{q}");
    // The last `@`, not the first.
    f.set_ads(json!([
        startd_ad(Some("slot1@ep"), "ep1"),
        startd_ad(Some("slot2@nested@ep"), "ep1"),
    ]));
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
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.worker).unwrap()).unwrap();
    cfg["profiles"]["check"]["executor"] = json!({"kind": "podman",
        "image": format!("localhost/x@sha256:{}", "a".repeat(64))});
    cfg["slots"] = json!(2);
    std::fs::write(&f.worker, cfg.to_string()).unwrap();
    let root = f.dir.join("execute");
    std::fs::create_dir_all(&root).unwrap();
    let socket = f.dir.join("launcher/launcher.sock");
    let mut launcher = Command::new(BIN)
        .args(["htcondor", "launcher", "--config"])
        .arg(&f.worker)
        .args(["--node", "ep1", "--socket"])
        .arg(&socket)
        .args(["--execute-root"])
        .arg(&root)
        .spawn()
        .unwrap();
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
    let _ = launcher.kill();
    let _ = launcher.wait();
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
 if "slowinfo" in MODE and not (D/"info-seen").exists():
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
  old=self.sock.stat().st_ino if self.sock.exists() else None
  env={k:v for k,v in os.environ.items() if not k.startswith("CONTAINERS_")}
  self.p=subprocess.Popen([BIN,"htcondor","launcher","--config",str(self.d/"worker.json"),"--node","ep1",
   "--socket",str(self.sock),"--execute-root",str(self.d/"execute"),"--log",str(self.d/"log.jsonl")],
   stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,env=env)
  wait(lambda:self.sock.exists() and (old is None or self.sock.stat().st_ino!=old),"socket")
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
  # envelope, so this can't pass on an attempt still in flight.
  log=self.d/"log.jsonl"
  wait(lambda:log.exists() and len(log.read_text().splitlines())>=n,"launcher log")
 def held(self):
  r=self.ask(self.d/"execute/next")
  assert "launcher-quota" in r.get("err",""), (self.name,"expected hold",r)
 def freed(self):
  r=self.ask(self.d/"execute/next")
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
