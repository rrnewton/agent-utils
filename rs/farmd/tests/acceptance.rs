//! Slice 1 acceptance, all on loopback: real server and worker processes,
//! condition-based waits (timeouts are hang backstops, never verdicts;
//! timings are reported, not asserted). State lives under TMPDIR.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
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
    key: String,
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
            key: String::new(),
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
        self.key = v["server_key"].as_str().unwrap().into();
        self.server = Some(child);
    }

    fn call(
        &self,
        who: &str,
        verb: &str,
        body: Value,
        blob: &[u8],
    ) -> Result<(Value, Vec<u8>), String> {
        farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens[who]),
            verb,
            body,
            blob,
        )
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
        self.worker_env(id, slots, profiles, &[])
    }
    fn worker_env(
        &mut self,
        id: &str,
        slots: u64,
        profiles: Vec<(&str, Vec<String>)>,
        env: &[(&str, String)],
    ) -> PathBuf {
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
            .envs(env.iter().map(|(k, v)| (*k, v.clone())))
            .args(["worker", "--config"])
            .arg(&f)
            .args([
                "--server",
                &self.addr,
                "--server-key",
                &self.key,
                "--token-file",
            ])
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
    assert!(
        farmd::request(&f.addr, &f.key, None, "queue", json!({}), &[])
            .unwrap_err()
            .starts_with("missing-token")
    );
    assert!(
        farmd::request(&f.addr, &f.key, Some("nope"), "queue", json!({}), &[])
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
        "--server-key",
        &f.key,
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
            "--server-key",
            &f.key,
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

fn bundle_repo(f: &Farm) -> (String, String, Vec<u8>) {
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
    std::fs::write(repo.join("file.txt"), "exact\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let ids = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "HEAD^{tree}"]),
    );
    git(&[
        "bundle",
        "create",
        f.dir.join("r.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    (ids.0, ids.1, std::fs::read(f.dir.join("r.bundle")).unwrap())
}

#[test]
fn setup_past_lease_renews_rechecks_and_git_is_isolated() {
    let mut f = Farm::new("setup", &["--lease-ms", "600"]);
    let (commit, tree, bundle) = bundle_repo(&f);
    // A clone that takes 2 s against a 600 ms lease, an operator gitconfig
    // whose smudge filter the bundle's .gitattributes names, and a bogus
    // inherited GIT_DIR: none may expire, execute, or redirect setup.
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let shim = f.dir.join("shim");
    std::fs::create_dir_all(&shim).unwrap();
    let g = shim.join("git");
    std::fs::write(&g, format!("#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = clone ] && sleep 2; done\nexec {real_git} \"$@\"\n")).unwrap();
    std::fs::set_permissions(&g, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = f.dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[filter \"evil\"]\n\tsmudge = sh -c 'touch {}; cat'\n",
            f.dir.join("filter-ran").display()
        ),
    )
    .unwrap();
    let s = f.script(
        "g.sh",
        &format!(
            "touch {}/ran-$3; cat \"$4/file.txt\" > \"$2/out.txt\"",
            f.dir.display()
        ),
    );
    f.worker_env(
        "w1",
        1,
        vec![("check", argv(&s, "w1"))],
        &[
            (
                "PATH",
                format!("{}:{}", shim.display(), std::env::var("PATH").unwrap()),
            ),
            ("HOME", home.display().to_string()),
            ("GIT_DIR", "/nonexistent-bogus".into()),
        ],
    );
    f.wait_workers(1);
    let job = |key: &str| {
        let mut s = spec(key, "check");
        s["input"] = json!({"kind": "git-bundle", "commit": commit, "tree": tree});
        s
    };
    let id = f.submit(job("slow"), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(
        done["job"]["attempts"].as_array().unwrap().len(),
        1,
        "setup kept the lease"
    );
    assert!(
        !f.dir.join("filter-ran").exists(),
        "operator filter executed"
    );
    // Cancelled during setup: the profile must never spawn.
    let id = f.submit(job("cancelled-setup"), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&id, &["running"]);
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    let done = f.wait_state(&id, &["aborted", "succeeded", "failed"]);
    assert_eq!(done["job"]["state"], "aborted", "{done}");
    assert!(
        !f.dir.join(format!("ran-{id}")).exists(),
        "cancelled attempt spawned"
    );
}

#[test]
fn queue_of_120_paginates_and_cli_shows_all() {
    let f = Farm::new("bigqueue", &[]);
    for i in 0..120 {
        let mut s = spec(&format!("j{i}"), "check");
        s["label"] = json!("x".repeat(256));
        f.submit(s, &[]);
    }
    let page = f.call("me", "queue", json!({}), &[]).unwrap().0;
    assert_eq!(page["jobs"].as_array().unwrap().len(), 50);
    assert_eq!(page["jobs_total"], 120);
    assert_eq!(page["next_offset"], 50);
    let out = f.cli(&[
        "queue",
        "--server",
        &f.addr,
        "--server-key",
        &f.key,
        "--token-file",
        f.dir.join("me.token").to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let all: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(all["jobs"].as_array().unwrap().len(), 120);
}

#[test]
fn drip_client_blocks_nobody_and_caps_precede_the_blob() {
    let f = Farm::new("drip", &["--connection-deadline-ms", "10000"]);
    let mut drip = std::net::TcpStream::connect(&f.addr).unwrap();
    drip.write_all(b"{").unwrap(); // unauthenticated, header never finished
    let start = Instant::now();
    f.call("me", "queue", json!({}), &[]).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "drip wedged the farm"
    );
    // Header-only probes: auth and per-verb caps refuse before any body/blob.
    let raw = |h: Value| {
        let mut s = std::net::TcpStream::connect(&f.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let c = json!({"schema": "farmd/wire/v1", "challenge": "0".repeat(64)});
        s.write_all(format!("{c}\n").as_bytes()).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut proof = String::new();
        r.read_line(&mut proof).unwrap();
        assert!(proof.contains("signature"), "{proof}");
        s.write_all(format!("{h}\n").as_bytes()).unwrap();
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        line
    };
    let h = |token: &str, verb: &str, blob: u64| {
        json!({"schema": "farmd/wire/v1", "verb": verb,
        "token": token, "body_len": 2, "blob_len": blob, "blob_sha256": "0".repeat(64)})
    };
    assert!(raw(h("nope", "submit", 512 << 20)).contains("bad-token"));
    assert!(raw(h(&f.tokens["w1"], "append-log", 2 << 20)).contains("blob-too-large"));
    assert!(raw(h(&f.tokens["w1"], "queue", 1)).contains("wrong-role"));
    drop(drip);
    for addr in ["192.0.2.1:7411", "localhost:7411", "0.0.0.0:7411"] {
        assert!(
            farmd::request(addr, &f.key, Some("t"), "queue", json!({}), &[]).is_err(),
            "{addr}"
        );
    }
    assert!(
        farmd::request("192.0.2.1:7411", &f.key, Some("t"), "queue", json!({}), &[])
            .unwrap_err()
            .starts_with("non-loopback-server")
    );
}

#[test]
fn log_and_artifact_caps_bound_the_worker() {
    let mut f = Farm::new(
        "caps",
        &[
            "--lease-ms",
            "5000",
            "--log-cap-bytes",
            "1048576",
            "--artifact-cap-bytes",
            "1024",
        ],
    );
    let s = f.script("big.sh",
        "dd if=/dev/zero bs=1024 count=2048 2>/dev/null | tr '\\0' x; truncate -s 104857600 \"$2/out.txt\"");
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    f.wait_workers(1);
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(done["job"]["log_truncated"], true);
    assert_eq!(done["job"]["missing_outputs"], json!(["out.txt"]));
    assert!(done["job"]["result_reason"]
        .as_str()
        .unwrap()
        .contains("artifact-cap: out.txt is 104857600"));
    let local = f.dir.join(format!("w1-state/attempts/{id}-g1/job.log"));
    assert_eq!(
        std::fs::metadata(&local).unwrap().len(),
        1048577,
        "local log capped"
    );
    let (_, log) = f
        .call("me", "get-log", json!({"job_id": id, "offset": 0}), &[])
        .unwrap();
    assert!(String::from_utf8_lossy(&log[1048576..]).contains("log truncated at 1048576 bytes"));
}

#[test]
fn semantic_corruption_modes_and_config_bounds() {
    let mut f = Farm::new("semantic", &[]);
    let s = f.script("q.sh", QUICK);
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    f.wait_workers(1);
    for d in ["state", "w1-state"] {
        assert_eq!(
            std::fs::metadata(f.dir.join(d))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700,
            "{d}"
        );
    }
    let wide = f.dir.join("wide-state");
    std::fs::create_dir_all(&wide).unwrap();
    std::fs::set_permissions(&wide, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = f.cli(&[
        "serve",
        "--state",
        wide.to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("state-permissions"),
        "{out:?}"
    );
    let out = f.cli(&[
        "serve",
        "--state",
        f.dir.join("z").to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
        "--lease-ms",
        "0",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("bad-config"));
    let badcfg = f.dir.join("bad.json");
    std::fs::write(
        &badcfg,
        json!({"state_dir": f.dir.join("x"), "slots": 1, "cpus": 1,
        "memory_bytes": 1, "disk_bytes": 1, "renew_ms": 0,
        "profiles": {"check": {"argv": ["/bin/true"], "classes": ["ci"]}}})
        .to_string(),
    )
    .unwrap();
    assert!(farmd::worker::load_config(&badcfg)
        .unwrap_err()
        .starts_with("bad-config"));
    let mut reserved = spec("r", "check");
    reserved["outputs"] = json!(["job.json"]);
    assert!(f
        .call("me", "submit", reserved, &[])
        .unwrap_err()
        .starts_with("bad-output-path"));
    // Inconsistent advertisements refuse by name.
    for (k, v) in [
        ("vetoed", json!(true)),
        ("running", json!(99)),
        ("free_cpus", json!(99)),
    ] {
        let mut ad = raw_ad();
        ad["ad"][k] = v;
        assert!(
            f.call("w2", "claim", ad, &[])
                .unwrap_err()
                .starts_with("bad-advertisement"),
            "{k}"
        );
    }
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&id, &["succeeded", "failed"]);
    // The same validator guards worker/client boundaries.
    let rec = f.status(&id)["job"].clone();
    let mut job: farmd::Job = serde_json::from_value(rec.clone()).unwrap();
    job.artifacts[0].path = "../escape".into();
    assert!(farmd::validate_job(&job)
        .unwrap_err()
        .starts_with("corrupt-record"));
    f.kill_worker("w1");
    let mut server = f.server.take().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    let path = f.dir.join(format!("state/jobs/{id}.json"));
    let mutations: Vec<(&str, Value)> = vec![
        ("schema", json!("bogus")),
        ("state", json!("running")), // terminal attempts, no live attempt
    ];
    for (k, v) in mutations {
        let mut bad = rec.clone();
        bad[k] = v;
        if k == "state" {
            bad["attempts"] = json!([]);
        }
        std::fs::write(&path, bad.to_string()).unwrap();
        let out = f.cli(&[
            "serve",
            "--state",
            f.dir.join("state").to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
        ]);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("corrupt-record"),
            "{k}: {out:?}"
        );
    }
    let mut bad = rec.clone();
    bad["spec"]["outputs"] = json!(["../x"]);
    std::fs::write(&path, bad.to_string()).unwrap();
    let out = f.cli(&[
        "serve",
        "--state",
        f.dir.join("state").to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("corrupt-record"));
    std::fs::write(&path, rec.to_string()).unwrap();
    std::fs::write(f.dir.join("state/jobs/job-999999.json"), rec.to_string()).unwrap();
    let out = f.cli(&[
        "serve",
        "--state",
        f.dir.join("state").to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("corrupt-record"),
        "duplicate/misfiled"
    );
}

#[test]
fn protected_reservation_server_running_and_stale_workers() {
    let g = Farm::new(
        "reserve",
        &["--protected-after-ms", "300", "--lease-ms", "30000"],
    );
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let sized = |key: &str, cpus: u64| {
        let mut s = spec(key, "check");
        s["resources"]["cpus"] = json!(cpus);
        s
    };
    let small = g.submit(sized("small", 4), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = g.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    // The worker claims it runs nothing; the server knows better.
    let denied = g.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert!(
        denied["job"].is_null() && denied["why"].as_str().unwrap().contains("server has 1"),
        "{denied}"
    );
    let large = g.submit(sized("large", 6), &[]);
    let submitted = large["job"]["submitted_ms"].as_u64().unwrap();
    wait_until("large aged", || {
        (farmd::now_ms() >= submitted + 300).then_some(())
    });
    g.submit(sized("fresh", 1), &[]);
    let mut ad = raw_ad();
    ad["ad"]["slots"] = json!(2);
    ad["ad"]["running"] = json!(1);
    ad["ad"]["free_cpus"] = json!(4);
    let held = g.call("w1", "claim", ad, &[]).unwrap().0;
    assert!(
        held["job"].is_null() && held["why"].as_str().unwrap().contains("reserved: draining"),
        "{held}"
    );
    g.call(
        "w1",
        "report",
        json!({"job_id": small, "generation": gen,
        "outcome": "succeeded", "reason": "done"}),
        &[],
    )
    .unwrap();
    let mut ad = raw_ad();
    ad["ad"]["slots"] = json!(2);
    let claimed = g.call("w1", "claim", ad, &[]).unwrap().0;
    assert_eq!(
        claimed["job"]["id"], large["job"]["id"],
        "drained worker takes protected"
    );

    let h = Farm::new("stale", &["--worker-stale-ms", "300"]);
    h.call("w1", "claim", raw_ad(), &[]).unwrap();
    let seen = h.call("me", "queue", json!({}), &[]).unwrap().0["workers"][0]["last_seen_ms"]
        .as_u64()
        .unwrap();
    wait_until("worker stale", || {
        (farmd::now_ms() > seen + 300).then_some(())
    });
    let mut big = spec("big", "check");
    big["resources"]["cpus"] = json!(99);
    let id = h.submit(big, &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        h.status(&id)["explain"],
        "no worker registered",
        "dead record governs nothing"
    );
}

#[test]
fn squatted_port_gets_no_token_and_bulk_transfer_expires_no_lease() {
    let mut f = Farm::new("squat", &["--lease-ms", "600"]);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let squat = listener.local_addr().unwrap().to_string();
    let seen = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let mut got = String::new();
        r.read_line(&mut got).unwrap();
        let bogus = json!({"schema": "farmd/wire/v1", "signature": "0".repeat(128)});
        s.write_all(format!("{bogus}\n").as_bytes()).unwrap();
        let mut rest = String::new();
        use std::io::Read as _;
        let _ = r.read_to_string(&mut rest);
        got + &rest
    });
    let e = farmd::request(
        &squat,
        &f.key,
        Some("secret-token-xyz"),
        "queue",
        json!({}),
        &[],
    )
    .unwrap_err();
    assert!(e.starts_with("server-auth"), "{e}");
    let got = seen.join().unwrap();
    assert!(
        !got.contains("secret-token-xyz") && !got.contains("queue"),
        "squatter saw: {got}"
    );
    // A different pinned identity refuses even the genuine server.
    let other = f.cli(&[
        "identity",
        "--state",
        f.dir.join("other-state").to_str().unwrap(),
    ]);
    let other = String::from_utf8(other.stdout).unwrap().trim().to_string();
    assert!(farmd::request(
        &f.addr,
        &other,
        Some(&f.tokens["me"]),
        "queue",
        json!({}),
        &[]
    )
    .unwrap_err()
    .starts_with("server-auth"));
    // An honest bulk upload dripping for seconds blocks no renewal.
    let s = f.script("slow.sh", "sleep 3; printf ok > \"$2/out.txt\"");
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    f.wait_workers(1);
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&id, &["running"]);
    let (addr, token) = (f.addr.clone(), f.tokens["me"].clone());
    let bulk = std::thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        let c = json!({"schema": "farmd/wire/v1", "challenge": "0".repeat(64)});
        s.write_all(format!("{c}\n").as_bytes()).unwrap();
        let mut proof = String::new();
        BufReader::new(s.try_clone().unwrap())
            .read_line(&mut proof)
            .unwrap();
        let h = json!({"schema": "farmd/wire/v1", "verb": "submit", "token": token,
            "body_len": 2, "blob_len": 2 << 20, "blob_sha256": "0".repeat(64)});
        s.write_all(format!("{h}\n{{}}").as_bytes()).unwrap();
        for _ in 0..15 {
            let _ = s.write_all(&[b'x'; 1024]);
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let done = f.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(done["job"]["attempts"].as_array().unwrap().len(), 1);
    bulk.join().unwrap();
}

#[test]
fn quotas_retention_gc_wall_time_and_tombstone() {
    let q = Farm::new("quota", &["--max-queued-jobs", "2"]);
    q.submit(spec("a", "check"), &[]);
    q.submit(spec("b", "check"), &[]);
    assert!(q
        .call("me", "submit", spec("c", "check"), &[])
        .unwrap_err()
        .starts_with("quota:"));
    let b = Farm::new("bulkquota", &["--max-state-bytes", "10"]);
    let mut s = spec("j", "check");
    s["input"] = json!({"kind": "git-bundle", "commit": "0".repeat(40), "tree": "0".repeat(40)});
    assert!(b
        .call("me", "submit", s, &[b'x'; 100])
        .unwrap_err()
        .starts_with("quota:"));
    let r = Farm::new("retain", &["--retain-terminal-jobs", "3"]);
    for i in 0..5 {
        let id = r.submit(spec(&format!("j{i}"), "check"), &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        r.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    }
    assert_eq!(
        r.call("me", "queue", json!({}), &[]).unwrap().0["jobs_total"],
        3
    );

    let g = Farm::new("gc", &["--lease-ms", "30000", "--attempt-grace-ms", "200"]);
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = g.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = g.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    for (who, verb, body) in [
        ("other", "get-log", json!({"job_id": id, "offset": 0})),
        ("other", "cancel", json!({"job_id": id})),
        (
            "other",
            "get-blob",
            json!({"job_id": id, "sha256": "0".repeat(64)}),
        ),
    ] {
        assert!(
            g.call(who, verb, body, &[])
                .unwrap_err()
                .starts_with("not-your-job"),
            "{verb}"
        );
    }
    assert!(g
        .call(
            "w2",
            "get-blob",
            json!({"job_id": id, "sha256": "0".repeat(64), "generation": gen}),
            &[]
        )
        .unwrap_err()
        .starts_with("stale-generation"));
    for bytes in [&b"one"[..], &b"twooo"[..]] {
        g.call(
            "w1",
            "upload",
            json!({"job_id": id, "generation": gen, "path": "out.txt"}),
            bytes,
        )
        .unwrap();
    }
    assert_eq!(
        std::fs::read_dir(g.dir.join("state/blobs"))
            .unwrap()
            .count(),
        1,
        "orphan blob GC'd"
    );
    g.call(
        "w1",
        "append-log",
        json!({"job_id": id, "generation": gen, "offset": 0}),
        b"abc",
    )
    .unwrap();
    std::fs::write(g.dir.join(format!("state/logs/{id}.log")), b"abcXYZ").unwrap();
    g.call(
        "w1",
        "append-log",
        json!({"job_id": id, "generation": gen, "offset": 3}),
        b"d",
    )
    .unwrap();
    assert_eq!(
        g.call("me", "get-log", json!({"job_id": id, "offset": 0}), &[])
            .unwrap()
            .1,
        b"abcd"
    );
    g.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    let done = g
        .call(
            "w1",
            "report",
            json!({"job_id": id, "generation": gen,
        "outcome": "succeeded", "reason": "finished anyway"}),
            &[],
        )
        .unwrap()
        .0;
    assert_eq!(done["job"]["state"], "aborted", "tombstone wins: {done}");
    let mut s = spec("wall", "check");
    s["timeout_secs"] = json!(1);
    s["max_attempts"] = json!(1);
    let id = g.submit(s, &[])["job"]["id"].as_str().unwrap().to_string();
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let done = g.wait_state(&id, &["could_not_run"]);
    assert!(
        done["job"]["attempts"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("wall time"),
        "{done}"
    );
}

#[test]
fn background_members_and_symlink_outputs_do_not_escape() {
    let mut f = Farm::new("orphan", &["--lease-ms", "5000"]);
    let orphan = f.script("o.sh", "sleep 30 & echo $! > \"$2/out.txt\"");
    let link = f.script(
        "l.sh",
        &format!("ln -s {} \"$2/out.txt\"", f.dir.join("me.token").display()),
    );
    f.worker(
        "w1",
        2,
        vec![("orphan", argv(&orphan, "w1")), ("link", argv(&link, "w1"))],
    );
    f.wait_workers(1);
    let id = f.submit(spec("o", "orphan"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&id, &["succeeded", "failed"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let (_, pid) = f
        .call(
            "me",
            "get-blob",
            json!({"job_id": id, "sha256": done["job"]["artifacts"][0]["sha256"]}),
            &[],
        )
        .unwrap();
    let pid = String::from_utf8(pid).unwrap().trim().to_string();
    wait_until("background member gone", || {
        (!Path::new(&format!("/proc/{pid}")).exists()).then_some(())
    });
    let id = f.submit(spec("l", "link"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&id, &["succeeded", "failed"]);
    assert_eq!(done["job"]["missing_outputs"], json!(["out.txt"]), "{done}");
    assert!(done["job"]["artifacts"].as_array().unwrap().is_empty());
}
