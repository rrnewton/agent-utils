//! Slice 1 acceptance, all on loopback: real server and worker processes,
//! condition-based waits (timeouts are hang backstops, never verdicts;
//! timings are reported, not asserted). State lives under TMPDIR.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);

struct Farm {
    dir: PathBuf,
    server_args: Vec<String>,
    server: Option<Child>,
    addr: String,
    tokens: BTreeMap<String, String>,
    workers: Vec<(String, Child)>,
}

impl Drop for Farm {
    fn drop(&mut self) {
        for (_, c) in &mut self.workers {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(c) = &mut self.server {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "hang backstop waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

impl Farm {
    fn new(name: &str, server_args: &[&str]) -> Farm {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!(
            "farmd-test-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut farm = Farm {
            dir,
            server_args: server_args.iter().map(|s| s.to_string()).collect(),
            server: None,
            addr: String::new(),
            tokens: BTreeMap::new(),
            workers: vec![],
        };
        for (id, role) in [
            ("me", "submitter"),
            ("other", "submitter"),
            ("w1", "worker"),
            ("w2", "worker"),
            ("root", "admin"),
        ] {
            let out = Command::new(BIN)
                .args(["token", "mint", "--state"])
                .arg(farm.dir.join("state"))
                .args(["--id", id, "--role", role])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let token = String::from_utf8(out.stdout).unwrap().trim().to_string();
            let f = farm.dir.join(format!("{id}.token"));
            std::fs::write(&f, &token).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
            farm.tokens.insert(id.into(), token);
        }
        farm.start_server("127.0.0.1:0");
        farm
    }

    fn start_server(&mut self, listen: &str) {
        let err = std::fs::File::create(self.dir.join("server.err")).unwrap();
        let mut child = Command::new(BIN)
            .args(["serve", "--state"])
            .arg(self.dir.join("state"))
            .args(["--listen", listen])
            .args(&self.server_args)
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| {
            panic!(
                "server did not start: {line} / {}",
                std::fs::read_to_string(self.dir.join("server.err")).unwrap_or_default()
            )
        });
        self.addr = v["listening"].as_str().unwrap().into();
        self.server = Some(child);
    }

    fn call(
        &self,
        who: &str,
        verb: &str,
        body: Value,
        blob: &[u8],
    ) -> Result<(Value, Vec<u8>), String> {
        farmd::request(&self.addr, Some(&self.tokens[who]), verb, body, blob)
    }
    fn status(&self, id: &str) -> Value {
        self.call("me", "status", json!({"job_id": id}), &[])
            .unwrap()
            .0
    }
    fn wait_state(&self, id: &str, states: &[&str]) -> Value {
        wait_until(&format!("{id} in {states:?}"), || {
            let s = self.status(id);
            states.contains(&s["job"]["state"].as_str()?).then_some(s)
        })
    }
    fn script(&self, name: &str, body: &str) -> String {
        let p = self.dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        p.to_string_lossy().into_owned()
    }

    /// Start a worker; returns its veto file path.
    fn worker(&mut self, id: &str, slots: u64, profiles: Vec<(&str, Vec<String>)>) -> PathBuf {
        let veto = self.dir.join(format!("{id}.veto"));
        let profiles: BTreeMap<&str, Value> = profiles
            .into_iter()
            .map(|(n, argv)| {
                (
                    n,
                    json!({"argv": argv, "classes": ["ci", "benchmark", "batch", "backfill"]}),
                )
            })
            .collect();
        let cfg = json!({"state_dir": self.dir.join(format!("{id}-state")), "slots": slots, "cpus": 8,
            "memory_bytes": 8_000_000_000u64, "disk_bytes": 20_000_000_000u64, "labels": ["linux"],
            "veto_file": veto, "poll_ms": 50, "renew_ms": 100, "profiles": profiles});
        let f = self.dir.join(format!("{id}.json"));
        std::fs::write(&f, cfg.to_string()).unwrap();
        let err = std::fs::File::create(self.dir.join(format!("{id}.err"))).unwrap();
        let child = Command::new(BIN)
            .args(["worker", "--config"])
            .arg(&f)
            .args(["--server", &self.addr, "--token-file"])
            .arg(self.dir.join(format!("{id}.token")))
            .stderr(err)
            .spawn()
            .unwrap();
        self.workers.push((id.into(), child));
        veto
    }

    fn kill_worker(&mut self, id: &str) {
        let c = &mut self.workers.iter_mut().find(|(x, _)| x == id).unwrap().1;
        c.kill().unwrap();
        c.wait().unwrap();
    }
    fn wait_workers(&self, n: usize) {
        wait_until("workers registered", || {
            (self.call("me", "queue", json!({}), &[]).unwrap().0["workers"]
                .as_array()?
                .len()
                >= n)
                .then_some(())
        });
    }
    fn submit(&self, spec: Value, blob: &[u8]) -> Value {
        self.call("me", "submit", spec, blob).unwrap().0
    }
    fn cli(&self, args: &[&str]) -> std::process::Output {
        Command::new(BIN).args(args).output().unwrap()
    }
}

fn spec(key: &str, profile: &str) -> Value {
    json!({"idempotency_key": key, "label": key, "class": "ci", "profile": profile,
        "input": {"kind": "none"}, "resources": {"cpus": 1, "memory_bytes": 0, "disk_bytes": 0, "exclusive": false},
        "requirements": [], "timeout_secs": 60, "max_attempts": 3, "outputs": ["out.txt"]})
}

fn argv(script: &str, name: &str) -> Vec<String> {
    vec![
        "/bin/sh".into(),
        script.into(),
        name.into(),
        "{work}".into(),
        "{job_id}".into(),
        "{checkout}".into(),
    ]
}

/// A few seconds at most; output and log name the worker.
const WORK: &str =
    "echo log-$1-$3; sleep 1; printf 'worker=%s job=%s\\n' \"$1\" \"$3\" > \"$2/out.txt\"";
const QUICK: &str = "echo log-$1-$3; printf 'worker=%s job=%s\\n' \"$1\" \"$3\" > \"$2/out.txt\"";
const LONG: &str = "echo long-$1-$3; sleep 8; printf 'worker=%s\\n' \"$1\" > \"$2/out.txt\"";

#[test]
fn auth_refusals_and_loopback_only() {
    let mut f = Farm::new("auth", &[]);
    let s = f.script("q.sh", QUICK);
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    f.wait_workers(1);
    assert!(farmd::request(&f.addr, None, "queue", json!({}), &[])
        .unwrap_err()
        .starts_with("missing-token"));
    assert!(
        farmd::request(&f.addr, Some("nope"), "queue", json!({}), &[])
            .unwrap_err()
            .starts_with("bad-token")
    );
    assert!(f
        .call("w1", "submit", spec("k1", "check"), &[])
        .unwrap_err()
        .starts_with("wrong-role"));
    let job = f.submit(spec("k1", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(f
        .call("other", "status", json!({"job_id": job}), &[])
        .unwrap_err()
        .starts_with("not-your-job"));
    assert!(f
        .call("me", "claim", json!({"ad": {}}), &[])
        .unwrap_err()
        .starts_with("wrong-role"));
    // No token in state.
    for e in std::fs::read_dir(f.dir.join("state/tokens")).unwrap() {
        let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
        assert!(
            f.tokens.values().all(|t| !text.contains(t)),
            "token stored: {text}"
        );
    }
    let out = f.cli(&[
        "serve",
        "--state",
        f.dir.join("x").to_str().unwrap(),
        "--listen",
        "0.0.0.0:0",
    ]);
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("non-loopback-listen")
    );
    // Mode-600 enforcement on the CLI path.
    let wide = f.dir.join("wide.token");
    std::fs::write(&wide, &f.tokens["me"]).unwrap();
    std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = f.cli(&[
        "queue",
        "--server",
        &f.addr,
        "--token-file",
        wide.to_str().unwrap(),
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("token-file-mode"));
}

#[test]
fn eight_jobs_spread_over_two_workers_and_collect() {
    let mut f = Farm::new("spread", &["--lease-ms", "5000"]);
    let s = f.script("w.sh", WORK);
    f.worker("w1", 2, vec![("check", argv(&s, "w1"))]);
    f.worker("w2", 2, vec![("check", argv(&s, "w2"))]);
    f.wait_workers(2);
    let start = Instant::now();
    let ids: Vec<String> = (0..8)
        .map(|i| {
            f.submit(spec(&format!("j{i}"), "check"), &[])["job"]["id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let mut ran = std::collections::BTreeSet::new();
    for id in &ids {
        let done = f.wait_state(id, &["succeeded", "failed", "could_not_run"]);
        assert_eq!(done["job"]["state"], "succeeded", "{done}");
        ran.insert(
            done["job"]["attempts"][0]["worker"]
                .as_str()
                .unwrap()
                .to_string(),
        );
        let out = f.dir.join(format!("collected-{id}"));
        let r = f.cli(&[
            "collect",
            "--job",
            id,
            "--out",
            out.to_str().unwrap(),
            "--server",
            &f.addr,
            "--token-file",
            f.dir.join("me.token").to_str().unwrap(),
        ]);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let bytes = std::fs::read(out.join("out.txt")).unwrap();
        assert_eq!(
            farmd::sha256_hex(&bytes),
            done["job"]["artifacts"][0]["sha256"].as_str().unwrap()
        );
        assert!(String::from_utf8_lossy(&bytes).contains(&format!("job={id}")));
        assert!(std::fs::read_to_string(out.join("job.log"))
            .unwrap()
            .contains("log-"));
    }
    // Reported, not asserted: 8 one-second jobs, serial would be ~8 s of sleep.
    eprintln!(
        "spread: 8 jobs on 2 workers x2 slots in {:?} (serial sleep alone 8s)",
        start.elapsed()
    );
    assert_eq!(ran.len(), 2, "both workers ran work: {ran:?}");
}

#[test]
fn git_bundle_exact_commit_tampered_and_wrong_tree() {
    let mut f = Farm::new("git", &["--lease-ms", "5000"]);
    let repo = f.dir.join("unseen-repo");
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
    let job = |key: &str, tree: &str| {
        let mut s = spec(key, "check");
        s["input"] = json!({"kind": "git-bundle", "commit": commit, "tree": tree});
        s["max_attempts"] = json!(1);
        s
    };
    // Tamper the stored blob before any worker exists, then let one claim it.
    let bad = f.submit(job("tampered", &tree), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let blob_path = f.dir.join("state/blobs").join(farmd::sha256_hex(&bundle));
    let mut bytes = std::fs::read(&blob_path).unwrap();
    bytes[10] ^= 0xff;
    std::fs::write(&blob_path, bytes).unwrap();
    let s = f.script("g.sh", "git -C \"$4\" rev-parse HEAD > \"$2/out.txt\"; cat \"$4/file.txt\" >> \"$2/out.txt\"; echo checked-$3");
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    let done = f.wait_state(&bad, &["could_not_run", "failed", "succeeded"]);
    assert_eq!(done["job"]["state"], "could_not_run", "{done}");
    assert!(done["job"]["result_reason"]
        .as_str()
        .unwrap()
        .contains("bundle-hash-mismatch"));
    let wrong_tree = "0".repeat(40);
    let wt = f.submit(job("wrong-tree", &wrong_tree), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&wt, &["could_not_run", "failed", "succeeded"]);
    assert_eq!(done["job"]["state"], "could_not_run", "{done}");
    assert!(done["job"]["result_reason"]
        .as_str()
        .unwrap()
        .contains("checkout-verification"));
    let ok = f.submit(job("exact", &tree), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&ok, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let (_, artifact) = f
        .call(
            "me",
            "get-blob",
            json!({"job_id": ok, "sha256": done["job"]["artifacts"][0]["sha256"]}),
            &[],
        )
        .unwrap();
    assert_eq!(
        String::from_utf8(artifact).unwrap(),
        format!("{commit}\nexact-bytes\n")
    );
    // A branch name is not an input.
    let mut s = job("branch", &tree);
    s["input"]["commit"] = json!("main");
    assert!(f
        .call("me", "submit", s, &bundle)
        .unwrap_err()
        .starts_with("bad-input"));
}

#[test]
fn veto_blocks_claims_mid_run_and_drain_leaves_the_other() {
    let mut f = Farm::new("veto", &["--lease-ms", "5000"]);
    let slow = f.script(
        "slow.sh",
        "echo slow-$1; sleep 3; printf 'worker=%s\\n' \"$1\" > \"$2/out.txt\"",
    );
    let quick = f.script("q.sh", QUICK);
    let veto = f.dir.join("w1.veto");
    std::fs::write(&veto, "").unwrap();
    f.worker("w1", 1, vec![("check", argv(&slow, "w1"))]);
    f.wait_workers(1);
    let j1 = f.submit(spec("j1", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = wait_until("explain says vetoed", || {
        let s = f.status(&j1);
        s["explain"].as_str()?.contains("vetoed").then_some(s)
    });
    assert_eq!(seen["job"]["state"], "queued");
    std::fs::remove_file(&veto).unwrap();
    f.wait_state(&j1, &["running"]);
    std::fs::write(&veto, "").unwrap(); // arrives mid-run
    let j2 = f.submit(spec("j2", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&j1, &["succeeded", "failed"]);
    assert_eq!(
        done["job"]["state"], "succeeded",
        "running job finishes: {done}"
    );
    let seen = wait_until("next claim blocked", || {
        let s = f.status(&j2);
        (s["job"]["state"] == "queued" && s["explain"].as_str()?.contains("vetoed")).then_some(s)
    });
    assert_eq!(seen["job"]["attempts"].as_array().unwrap().len(), 0);
    f.worker("w2", 1, vec![("check", argv(&quick, "w2"))]); // drained w1, w2 drains queue
    let done = f.wait_state(&j2, &["succeeded", "failed"]);
    assert_eq!(done["job"]["attempts"][0]["worker"], "w2", "{done}");
}

#[test]
fn killed_worker_retries_fenced_and_exhaustion_is_could_not_run() {
    let mut f = Farm::new("lease", &["--lease-ms", "600"]);
    let (long, quick) = (f.script("l.sh", LONG), f.script("q.sh", QUICK));
    f.worker("w1", 1, vec![("check", argv(&long, "w1"))]);
    f.wait_workers(1);
    let id = f.submit(spec("j1", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let running = f.wait_state(&id, &["running"]);
    let dead_gen = running["job"]["attempts"][0]["generation"]
        .as_u64()
        .unwrap();
    f.worker("w2", 1, vec![("check", argv(&quick, "w2"))]);
    f.kill_worker("w1"); // mid-job; its lease, not proof of death, requeues
    let done = f.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(done["job"]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(done["job"]["attempts"][1]["worker"], "w2");
    let stale = f.call(
        "w1",
        "report",
        json!({"job_id": id, "generation": dead_gen, "outcome": "failed", "reason": "replay"}),
        &[],
    );
    assert!(stale.unwrap_err().starts_with("stale-generation"));
    let after = f.status(&id);
    assert_eq!(after["job"]["state"], "succeeded");
    assert!(!after["job"]["stale_rejections"]
        .as_array()
        .unwrap()
        .is_empty());

    let mut g = Farm::new("exhaust", &["--lease-ms", "500"]);
    let long = g.script("l.sh", LONG);
    g.worker("w1", 1, vec![("check", argv(&long, "w1"))]);
    g.wait_workers(1);
    let mut s = spec("only", "check");
    s["max_attempts"] = json!(1);
    let id = g.submit(s, &[])["job"]["id"].as_str().unwrap().to_string();
    g.wait_state(&id, &["running"]);
    g.kill_worker("w1");
    // Any later transaction sweeps the expired lease.
    let done = g.wait_state(&id, &["could_not_run", "failed"]);
    assert_eq!(done["job"]["state"], "could_not_run", "{done}");
    assert_eq!(done["job"]["attempts"][0]["outcome"], "lease_expired");
}

#[test]
fn cancellation_and_timeout_stop_the_proven_group() {
    let mut f = Farm::new("cancel", &["--lease-ms", "5000"]);
    let long = f.script("l.sh", LONG);
    f.worker("w1", 2, vec![("check", argv(&long, "w1"))]);
    f.wait_workers(1);
    let id = f.submit(spec("c1", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&id, &["running"]);
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    let done = f.wait_state(&id, &["aborted", "succeeded", "failed"]);
    assert_eq!(done["job"]["state"], "aborted", "{done}");
    assert!(
        done["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("group gone: true"),
        "{done}"
    );
    let mut s = spec("t1", "check");
    s["timeout_secs"] = json!(1);
    let id = f.submit(s, &[])["job"]["id"].as_str().unwrap().to_string();
    let done = f.wait_state(&id, &["failed", "succeeded"]);
    assert_eq!(done["job"]["state"], "failed");
    assert!(
        done["job"]["result_reason"]
            .as_str()
            .unwrap()
            .starts_with("timeout:"),
        "{done}"
    );
    assert_eq!(
        done["job"]["attempts"].as_array().unwrap().len(),
        1,
        "timeout not retried"
    );
}

#[test]
fn server_restart_loses_none_idempotency_and_corrupt_record() {
    let mut f = Farm::new("durable", &["--lease-ms", "15000"]);
    let slow = f.script(
        "slow.sh",
        "sleep 3; printf 'worker=%s\\n' \"$1\" > \"$2/out.txt\"",
    );
    let quick = f.script("q.sh", QUICK);
    f.worker(
        "w1",
        1,
        vec![("slow", argv(&slow, "w1")), ("check", argv(&quick, "w1"))],
    );
    f.wait_workers(1);
    let first = f.submit(spec("j1", "slow"), &[]);
    let id1 = first["job"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        f.submit(spec("j1", "slow"), &[])["job"]["id"],
        id1,
        "duplicate returns same job"
    );
    let mut changed = spec("j1", "slow");
    changed["label"] = json!("different");
    assert!(f
        .call("me", "submit", changed, &[])
        .unwrap_err()
        .starts_with("idempotency-conflict"));
    f.wait_state(&id1, &["running"]);
    let id2 = f.submit(spec("j2", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(f.status(&id2)["job"]["state"], "queued");
    let addr = f.addr.clone();
    let mut server = f.server.take().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    f.start_server(&addr); // same state, same address: worker rejoins by polling
    assert_eq!(
        f.wait_state(&id1, &["succeeded", "failed"])["job"]["state"],
        "succeeded"
    );
    assert_eq!(
        f.wait_state(&id2, &["succeeded", "failed"])["job"]["state"],
        "succeeded"
    );
    f.kill_worker("w1");
    let mut server = f.server.take().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    std::fs::write(f.dir.join("state/jobs/job-999999.json"), "{not json").unwrap();
    let out = f.cli(&[
        "serve",
        "--state",
        f.dir.join("state").to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("corrupt-record"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn raw_ad() -> Value {
    json!({"ad": {"labels": ["linux"], "profiles": [{"name": "check", "classes": ["ci", "benchmark", "batch", "backfill"]}],
        "allowed_submitters": [], "slots": 1, "cpus": 8, "memory_bytes": 8000000000u64, "disk_bytes": 20000000000u64,
        "free_cpus": 8, "free_memory_bytes": 8000000000u64, "free_disk_bytes": 20000000000u64,
        "running": 0, "vetoed": false, "can_claim": true}})
}

#[test]
fn policy_credits_protection_oversize_and_explain() {
    let f = Farm::new("policy", &[]); // default 30-min protection: nothing aged here
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    let mut backfill = spec("b1", "check");
    backfill["class"] = json!("backfill");
    f.submit(backfill, &[]);
    let ci = f.submit(spec("c1", "check"), &[])["job"]["id"].clone();
    let claimed = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(claimed["job"]["id"], ci, "fresh ci ahead of fresh backfill");
    let mut big = spec("big", "check");
    big["resources"]["cpus"] = json!(99);
    let e = f.call("me", "submit", big, &[]).unwrap_err();
    assert!(
        e.starts_with("no-worker-can-fit") && e.contains("99 cpus"),
        "{e}"
    );

    let g = Farm::new("aged", &["--protected-after-ms", "300"]);
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let mut old = spec("old", "check");
    old["class"] = json!("backfill");
    let old = g.submit(old, &[]);
    let submitted = old["job"]["submitted_ms"].as_u64().unwrap();
    wait_until("job aged past protection bound", || {
        (farmd::now_ms() >= submitted + 300).then_some(())
    });
    g.submit(spec("fresh-ci", "check"), &[]);
    let q = g.call("me", "queue", json!({}), &[]).unwrap().0;
    assert!(
        q["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["explain"] == "protected job ahead"),
        "{q}"
    );
    let claimed = g.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(
        claimed["job"]["id"], old["job"]["id"],
        "protected beats fresh ci"
    );
}

#[test]
fn cli_help_quickstart_userguide() {
    for (args, needle) in [
        (vec!["--help"], "loopback"),
        (vec!["quickstart"], "demo.sh"),
        (vec!["userguide"], "stale-generation"),
        (vec!["help", "serve"], "--lease-ms 15000"),
        (vec!["submit", "--help"], "--max-attempts 3"),
    ] {
        let o = Command::new(BIN).args(&args).output().unwrap();
        assert!(
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains(needle),
            "{args:?}"
        );
    }
}

#[test]
fn protocol_limits_wrong_offset_truncation_undeclared_and_queued_cancel() {
    let f = Farm::new(
        "limits",
        &["--log-cap-bytes", "100", "--artifact-cap-bytes", "10"],
    );
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let queued = f.submit(spec("q", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.call("me", "cancel", json!({"job_id": queued}), &[])
        .unwrap();
    assert_eq!(f.status(&queued)["job"]["state"], "cancelled");
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    let e = f
        .call(
            "w1",
            "append-log",
            json!({"job_id": id, "generation": gen, "offset": 5}),
            b"x",
        )
        .unwrap_err();
    assert!(e.starts_with("wrong-offset"), "{e}");
    let (body, _) = f
        .call(
            "w1",
            "append-log",
            json!({"job_id": id, "generation": gen, "offset": 0}),
            &[b'x'; 300],
        )
        .unwrap();
    assert_eq!(body["truncated"], true);
    let (_, log) = f
        .call("me", "get-log", json!({"job_id": id, "offset": 0}), &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&log).contains("log truncated at 100 bytes"));
    let e = f
        .call(
            "w1",
            "upload",
            json!({"job_id": id, "generation": gen, "path": "secret.txt"}),
            b"x",
        )
        .unwrap_err();
    assert!(e.starts_with("undeclared-output"), "{e}");
    let e = f
        .call(
            "w1",
            "upload",
            json!({"job_id": id, "generation": gen, "path": "out.txt"}),
            &[b'x'; 11],
        )
        .unwrap_err();
    assert!(e.starts_with("artifact-cap"), "{e}");
    // A command in the record is a strict-field refusal, changing no state.
    let mut bad = spec("cmd", "check");
    bad["command"] = json!(["sh", "-c", "id"]);
    assert!(f
        .call("me", "submit", bad, &[])
        .unwrap_err()
        .starts_with("malformed-submit"));
    assert_eq!(
        f.call("me", "queue", json!({}), &[]).unwrap().0["jobs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
