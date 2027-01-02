//! Slice 1 acceptance, all on loopback: real server and worker processes,
//! condition-based waits (timeouts are hang backstops, never verdicts;
//! timings are reported, not asserted). State lives under TMPDIR.

// Not on Windows: a real server and worker, neither of which the Windows client runs.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
        self.worker_full(id, slots, profiles, env, json!({}))
    }
    fn worker_full(
        &mut self,
        id: &str,
        slots: u64,
        profiles: Vec<(&str, Vec<String>)>,
        env: &[(&str, String)],
        extra: Value,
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
        let mut cfg = json!({"state_dir": self.dir.join(format!("{id}-state")), "slots": slots, "cpus": 8,
            "memory_bytes": 8_000_000_000u64, "disk_bytes": 20_000_000_000u64, "labels": ["linux"],
            "veto_file": veto, "poll_ms": 50, "renew_ms": 100, "profiles": profiles});
        for (k, v) in extra.as_object().unwrap() {
            cfg[k] = v.clone();
        }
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
    // Have/want is own-input only: same submitter sends no bytes,
    // another submitter gets have=false and an empty submit is refused.
    let sha = farmd::sha256_hex(&bundle);
    assert_eq!(
        f.call("me", "have-blob", json!({"sha256": sha}), &[])
            .unwrap()
            .0["have"],
        true
    );
    assert_eq!(
        f.call("other", "have-blob", json!({"sha256": sha}), &[])
            .unwrap()
            .0["have"],
        false
    );
    let mut again = job("again", &tree);
    again["input"]["blob_sha256"] = json!(sha);
    assert!(f.call("me", "submit", again.clone(), &[]).is_ok());
    assert!(f
        .call("other", "submit", again, &[])
        .unwrap_err()
        .starts_with("blob-missing"));
    // Have/want is git-bundle only: a none spec carrying bytes this
    // submitter already owns must reach the server whole and be refused,
    // not resubmitted empty with the blob silently dropped.
    {
        use farmd::scheduler::{ReferenceScheduler, Scheduler};
        let sched = ReferenceScheduler::new(f.addr.clone(), f.tokens["me"].clone(), f.key.clone());
        let none: farmd::SubmitBody =
            serde_json::from_value(spec("none-with-owned-blob", "check")).unwrap();
        let err = sched.submit(&none, &bundle).unwrap_err();
        assert!(err.starts_with("bad-input: none takes no blob"), "{err}");
    }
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
        &format!(
            r#"echo slow-$1
touch "{0}/started"
while [ -d "{0}" ] && [ ! -e "{0}/release" ]; do sleep 0.05; done
printf 'worker=%s\n' "$1" > "$2/out.txt""#,
            f.dir.display()
        ),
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
    // A running lease includes setup. Wait for the actual command, or
    // the worker can correctly refuse the grant before it starts.
    wait_until("veto test command started", || {
        f.dir.join("started").exists().then_some(())
    });
    std::fs::write(&veto, "").unwrap(); // arrives mid-run
    let j2 = f.submit(spec("j2", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(f.status(&j1)["job"]["state"], "running");
    std::fs::write(f.dir.join("release"), "").unwrap();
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
    // Long enough that a busy machine renews w2's lease in time.
    let mut f = Farm::new("lease", &["--lease-ms", "3000"]);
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
    // Neither server state nor progress proves a spawn: the claim sets
    // the job running, and the worker sets its phase running before
    // runtime preflight and spawn, so a renewal can publish either
    // while setup still owns the attempt. Cancelling on that evidence
    // raced setup under load and correctly got "cancelled before
    // spawn", not the proven-group stop this test is about. The
    // payload's own marker is the spawn proof, and a release file
    // nobody writes holds it there instead of a sleep, so no loaded
    // machine can let it finish before the cancel or the timeout.
    // The lease is hang room, not a verdict: 100 ms renewals still
    // deliver the cancellation.
    let mut f = Farm::new("cancel", &["--lease-ms", "30000"]);
    let gated = f.script(
        "l.sh",
        &format!(
            "touch \"{0}/spawned-$3\"; \
             while [ -d \"{0}\" ] && [ ! -e \"{0}/release-$3\" ]; do sleep 0.05; done; \
             printf 'worker=%s\\n' \"$1\" > \"$2/out.txt\"",
            f.dir.display()
        ),
    );
    f.worker("w1", 2, vec![("check", argv(&gated, "w1"))]);
    f.wait_workers(1);
    let mut s = spec("c1", "check");
    // The hang backstop, not the job wall clock, bounds this half.
    s["timeout_secs"] = json!(3600);
    let id = f.submit(s, &[])["job"]["id"].as_str().unwrap().to_string();
    let spawned = f.dir.join(format!("spawned-{id}"));
    wait_until("cancel payload spawned (its own marker)", || {
        spawned.exists().then_some(())
    });
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    let done = f.wait_state(&id, &["aborted", "succeeded", "failed"]);
    assert_eq!(done["job"]["state"], "aborted", "{done}");
    let reason = done["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.starts_with("cancelled;") && reason.contains("group gone: true"),
        "{done}"
    );
    let mut s = spec("t1", "check");
    s["timeout_secs"] = json!(1);
    let id = f.submit(s, &[])["job"]["id"].as_str().unwrap().to_string();
    let done = f.wait_state(&id, &["failed", "succeeded"]);
    assert_eq!(done["job"]["state"], "failed");
    // The local timeout starts only after spawn, so its reason is the
    // spawn proof here; the marker is not asserted, because a loaded
    // machine need not schedule the payload to write it within the
    // one second the worker is timing.
    let reason = done["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.starts_with("timeout:") && reason.contains("group gone: true"),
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

/// A worker refuses a job with a label it doesn't carry; a label that the
/// server assigned must not reach it.
#[test]
fn a_job_runs_on_a_worker_that_does_not_know_its_assigned_label() {
    let mut f = Farm::new("assigned", &[]);
    std::fs::write(
        f.dir.join("state/assigned-labels.json"),
        r#"{"lint": ["w1"]}"#,
    )
    .unwrap();
    for w in ["w1", "w2"] {
        f.worker(w, 1, vec![("check", vec!["/bin/true".into()])]);
    }
    let workers = || f.call("me", "queue", json!({}), &[]).unwrap().0["workers"].clone();
    wait_until("both workers registered", || {
        (workers().as_array().unwrap().len() == 2).then_some(())
    });
    for n in 0..3 {
        let mut lint = spec(&format!("lint{n}"), "check");
        lint["requirements"] = json!(["lint"]);
        let id = f.submit(lint, &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let job = f.wait_state(&id, &["succeeded", "failed"])["job"].clone();
        assert_eq!(job["state"], "succeeded", "{job}");
        assert_eq!(job["attempts"][0]["worker"], "w1");
        assert_eq!(job["spec"]["requirements"], json!(["lint"]));
    }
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
        q["jobs"].as_array().unwrap().iter().any(|r| r["explain"]
            .as_str()
            .is_some_and(|e| e.starts_with("protected job ahead: job-000001 on w1"))),
        "{q}"
    );
    let claimed = g.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(
        claimed["job"]["id"], old["job"]["id"],
        "protected beats fresh ci"
    );
}

/// The submitters of the next `n` jobs that a worker with room gets, one after
/// another, while its `running` earlier ones go on.
fn served(f: &Farm, running: usize, n: usize) -> Vec<String> {
    let mut ad = raw_ad();
    for (k, v) in [("slots", 64), ("cpus", 64), ("free_cpus", 64)] {
        ad["ad"][k] = json!(v);
    }
    (running..running + n)
        .map(|running| {
            // Turns go by start time in milliseconds.
            std::thread::sleep(Duration::from_millis(3));
            ad["ad"]["running"] = json!(running);
            let got = f.call("w1", "claim", ad.clone(), &[]).unwrap().0;
            let who = got["job"]["submitter"].as_str();
            who.unwrap_or_else(|| panic!("no job: {got}")).to_string()
        })
        .collect()
}

#[test]
fn two_submitters_with_ten_jobs_each_take_turns() {
    // Once with fresh jobs and once with all of them past the age protection.
    for (name, args) in [
        ("turns", vec![]),
        ("turns-aged", vec!["--protected-after-ms", "1"]),
    ] {
        let f = Farm::new(name, &args);
        f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
        let send = |who: &str, n: usize| {
            for i in 0..n {
                let job = spec(&format!("{who}-{i}"), "check");
                f.call(who, "submit", job, &[]).unwrap();
            }
        };
        send("me", 10);
        send("other", 10);
        let order = served(&f, 0, 20);
        for pair in order.chunks(2) {
            assert_ne!(pair[0], pair[1], "{name}: {order:?}");
        }
    }
}

#[test]
fn a_newcomer_waits_one_turn_and_a_lone_submitter_none() {
    let f = Farm::new("newcomer", &["--protected-after-ms", "1"]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    for i in 0..6 {
        f.submit(spec(&format!("m{i}"), "check"), &[]);
    }
    assert_eq!(served(&f, 0, 3), ["me", "me", "me"]);
    f.call("other", "submit", spec("o1", "check"), &[]).unwrap();
    assert_eq!(served(&f, 3, 4), ["other", "me", "me", "me"]);
}

#[test]
fn background_work_waits_for_every_submitters_jobs() {
    let f = Farm::new("turn-background", &[]);
    let mut ad = raw_ad();
    ad["ad"]["slots"] = json!(8);
    ad["ad"]["profiles"][0]["placements"] = json!(["foreground", "background"]);
    ad["ad"]["profiles"][0]["tokens"] = json!(["ci:foreground", "ci:background"]);
    // Only a worker with a load controller may offer background room.
    ad["ad"]["governor"] = json!({"profile": "dedicated", "state": "idle", "presence": "idle", "source": "file",
        "cpu_percent": 100, "memory_percent": 100, "envelope_cpu_millicores": 8000, "envelope_memory_bytes": 8_000_000_000u64,
        "frozen": false, "memory_shedding": false, "external_cpu_percent": 0, "disk_quota": "ext4-image", "reason": "idle"});
    ad["ad"]["soak"] = json!({"concurrency": 4, "static_cpu_millicores": 8000, "running": 0, "memory_cap_bytes": 4_000_000_000u64,
        "free_memory_bytes": 4_000_000_000u64, "static_memory_bytes": 8_000_000_000u64});
    f.call("w1", "claim", ad.clone(), &[]).unwrap(); // register
    for (who, key, background) in [
        ("me", "s1", true),
        ("other", "c1", false),
        ("other", "c2", false),
    ] {
        let mut job = spec(key, "check");
        job["resources"]["memory_bytes"] = json!(100_000_000u64);
        job["resources"]["disk_bytes"] = json!(64u64 << 20);
        if background {
            job["placement"] = json!("background");
        }
        f.call(who, "submit", job, &[]).unwrap();
    }
    let who: Vec<_> = (0..3)
        .map(|running| {
            ad["ad"]["running"] = json!(running);
            let got = f.call("w1", "claim", ad.clone(), &[]).unwrap().0;
            got["job"]["submitter"].as_str().map(str::to_string)
        })
        .collect();
    let want = ["other", "other", "me"].map(|w| Some(w.to_string()));
    assert_eq!(who, want, "self-play started before a waiting check");
}

#[test]
fn cli_help_quickstart_userguide() {
    for (args, needle) in [
        (vec!["--help"], "loopback"),
        (vec!["quickstart"], "demo.sh"),
        (vec!["userguide"], "stale-generation"),
        (vec!["help", "serve"], "--lease-ms 15000"),
        (vec!["submit", "--help"], "--max-attempts 3"),
        (vec!["help", "token"], "token-exists"),
        (vec!["--version"], "commit "),
    ] {
        let o = Command::new(BIN).args(&args).output().unwrap();
        assert!(
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains(needle),
            "{args:?}"
        );
    }
}

/// A throwaway directory for CLI cases that don't need a farm.
struct CliDir(PathBuf);
impl Drop for CliDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn cli_dir(name: &str) -> CliDir {
    let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let p = Path::new(&base).join(format!(
        "farmd-cli-{}-{name}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    CliDir(p)
}
fn run_cli(args: &[&str]) -> std::process::Output {
    Command::new(BIN).args(args).output().unwrap()
}
/// Stdout as exactly one JSON document: `from_slice` refuses trailing
/// bytes, so an error document after a report, or prose beside either,
/// fails here rather than reading as a document with company.
fn one_doc(out: &std::process::Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout isn't one JSON document: {e}: {} / {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}
fn error_doc(out: &std::process::Output, command: Value) -> String {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let doc = one_doc(out);
    assert_eq!(doc["schema"], "farmd/error/v1", "{doc}");
    assert_eq!(doc["command"], command, "{doc}");
    let message = doc["error"].as_str().unwrap().to_string();
    // The person watching still gets the message, where it always was.
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&message),
        "stderr lost {message:?}"
    );
    message
}

#[test]
fn cli_help_stands_in_command_position_only() {
    let usage = run_cli(&["--help"]);
    assert!(usage.status.success());
    let usage = String::from_utf8(usage.stdout).unwrap();
    for heading in ["Submit work", "Run a machine", "Learn more"] {
        assert!(
            usage.contains(&format!("\n{heading}\n")),
            "{heading}: {usage}"
        );
    }
    assert!(
        usage.contains("experimental trusted-machine prototype"),
        "{usage}"
    );
    // The operators' commands aren't rows here any more; adv carries
    // them, and its htcondor row names the operator verbs while the
    // help keeps every verb the parser runs.
    assert!(!usage.contains("\n  token"), "{usage}");
    let adv = String::from_utf8(run_cli(&["adv"]).stdout).unwrap();
    for verb in ["attrs", "pool-templates", "pool-check"] {
        assert!(adv.contains(verb), "{verb}: {adv}");
    }
    let htcondor = String::from_utf8(run_cli(&["help", "adv", "htcondor"]).stdout).unwrap();
    for verb in [
        "wrapper",
        "attrs",
        "pool-templates",
        "capacity-ad",
        "launcher",
        "launch",
        "pool-check",
    ] {
        assert!(htcondor.contains(verb), "{verb}: {htcondor}");
    }
    // Immediately after a command or a known subcommand, and through
    // `help`: the spellings the installer, the skills, and the older
    // tests already used.
    for (args, needle) in [
        (vec!["submit", "--help"], "--max-attempts 3"),
        (vec!["submit", "-h"], "--max-attempts 3"),
        (vec!["token", "mint", "--help"], "mint-pairing"),
        (vec!["htcondor", "wrapper", "--help"], "capacity-ad"),
        (vec!["help", "token"], "mint-pairing"),
        (vec!["health", "--help"], "Exit 0 ok, 2 degraded, 3"),
    ] {
        let out = run_cli(&args);
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains(needle),
            "{args:?}: {} / {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // A value is a value. The label reaches submit's own refusal about
    // the next thing it needs, rather than printing documentation over
    // the rest of the command.
    let out = run_cli(&["submit", "--label", "--help"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("missing --idempotency-key"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Late in the line, where an option belongs, it's an unknown one.
    for args in [
        vec!["submit", "--profile", "p", "--help"],
        vec!["health", "--format", "json", "--help"],
        vec!["token", "mint", "--state", "d", "--help"],
    ] {
        let out = run_cli(&args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("unknown option --help"),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn cli_json_errors_documents_and_refusals() {
    let dir = cli_dir("json");
    let d = &dir.0;
    // Missing, unknown, usage, and runtime failures each answer one
    // document, with no command named only where there wasn't one.
    assert!(error_doc(&run_cli(&["--json"]), Value::Null).contains("missing command"));
    assert!(
        error_doc(&run_cli(&["--json", "frobnicate"]), json!("frobnicate"))
            .contains("unknown command frobnicate")
    );
    assert!(
        error_doc(&run_cli(&["--json", "submit", "--bogus"]), json!("submit"))
            .contains("unknown option --bogus")
    );
    let state = d.join("state");
    let state_s = state.to_string_lossy().into_owned();
    assert!(error_doc(
        &run_cli(&["--json", "token", "revoke", "--state", &state_s, "--id", "nope"]),
        json!("token")
    )
    .contains("token-unknown"));
    // A subcommand usage error names every verb, from the table.
    let why = error_doc(&run_cli(&["--json", "token", "bogus"]), json!("token"));
    for verb in ["mint", "mint-pairing", "list", "revoke", "bind-worker-view"] {
        assert!(why.contains(verb), "{verb}: {why}");
    }
    // Without the flag, errors stay on stderr alone.
    let plain = run_cli(&["submit", "--bogus"]);
    assert_eq!(plain.status.code(), Some(1));
    assert!(plain.stdout.is_empty());

    // Health: a usage error is the error document at 1, and a verdict
    // keeps its own document and code rather than gaining an envelope.
    assert!(error_doc(
        &run_cli(&["--json", "health", "--format", "text"]),
        json!("health")
    )
    .contains("bad-format"));
    // A token file that isn't there is an unavailable snapshot before
    // anything connects, so this needs no server and no clock.
    let token = d.join("absent.token");
    let key = "a".repeat(64);
    let out = run_cli(&[
        "--json",
        "health",
        "--server",
        "127.0.0.1:7411",
        "--server-key",
        &key,
        "--token-file",
        token.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(one_doc(&out)["schema"], "farmd/health/v1");

    // The text readers answer documents carrying what their text did.
    let out = run_cli(&["--json", "--version"]);
    assert!(out.status.success());
    let doc = one_doc(&out);
    assert_eq!(doc["schema"], "farmd/version/v1");
    assert_eq!(doc["version"], env!("CARGO_PKG_VERSION"));
    assert!(
        doc.get("commit").is_some() && doc["dirty"].is_boolean(),
        "{doc}"
    );
    // The alias answers the same document.
    assert_eq!(one_doc(&run_cli(&["--json", "version"])), doc);

    let minted = run_cli(&[
        "token", "mint", "--state", &state_s, "--id", "w1", "--role", "worker",
    ]);
    assert!(
        minted.status.success(),
        "{}",
        String::from_utf8_lossy(&minted.stderr)
    );
    let out = run_cli(&["--json", "token", "list", "--state", &state_s]);
    let doc = one_doc(&out);
    assert_eq!(doc["schema"], "farmd/token-list/v1");
    assert_eq!(doc["tokens"], json!([{"id": "w1", "role": "worker"}]));
    // No secret rides in the listing, in either form.
    let secret = String::from_utf8(minted.stdout).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains(secret.trim()));
    let text = run_cli(&["identity", "--state", &state_s]);
    let out = run_cli(&["--json", "identity", "--state", &state_s]);
    let doc = one_doc(&out);
    assert_eq!(doc["schema"], "farmd/identity/v1");
    assert_eq!(
        doc["server_key"].as_str().unwrap(),
        String::from_utf8(text.stdout).unwrap().trim()
    );
    let out = run_cli(&["--json", "storage", "audit", "--state", &state_s]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = one_doc(&out);
    assert_eq!(doc["schema"], "farmd/storage-audit/v1");
    assert!(!doc["lines"].as_array().unwrap().is_empty(), "{doc}");
    let out = run_cli(&[
        "--json", "token", "revoke", "--state", &state_s, "--id", "w1",
    ]);
    assert_eq!(one_doc(&out)["schema"], "farmd/token-revoke/v1");

    // A command that already printed JSON prints the same bytes, so
    // the flag is something a caller adds for the error form.
    let control = d.join("control.json");
    let control_s = control.to_string_lossy().into_owned();
    let plain = run_cli(&[
        "config",
        "get",
        "away_after_mins",
        "--control-file",
        &control_s,
    ]);
    let flagged = run_cli(&[
        "--json",
        "config",
        "get",
        "away_after_mins",
        "--control-file",
        &control_s,
    ]);
    assert!(plain.status.success() && flagged.status.success());
    assert_eq!(plain.stdout, flagged.stdout);
    // mint-pairing keeps the JSON it already had.
    let out = run_cli(&[
        "--json",
        "token",
        "mint-pairing",
        "--state",
        &state_s,
        "--id",
        "paired",
        "--role",
        "client",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc = one_doc(&out);
    assert!(
        doc["pairing_token"].is_string() && doc["expires_ms"].is_number(),
        "{doc}"
    );

    // Refusals land before any effect, and the refusal is the document.
    let fresh = d.join("never-minted");
    let fresh_s = fresh.to_string_lossy().into_owned();
    let why = error_doc(
        &run_cli(&[
            "--json", "token", "mint", "--state", &fresh_s, "--id", "w2", "--role", "worker",
        ]),
        json!("token"),
    );
    assert!(
        why.contains("json-unsupported") && why.contains("shown once"),
        "{why}"
    );
    assert!(!fresh.exists(), "a refused mint created state");
    let served = d.join("never-served");
    let served_s = served.to_string_lossy().into_owned();
    assert!(error_doc(
        &run_cli(&["--json", "serve", "--state", &served_s]),
        json!("serve")
    )
    .contains("json-unsupported"));
    assert!(!served.exists(), "a refused daemon created state");
    for (args, cmd) in [
        (vec!["--json", "quickstart"], "quickstart"),
        (vec!["--json", "userguide"], "userguide"),
        (vec!["--json", "--help"], "--help"),
        (vec!["--json", "help", "submit"], "help"),
        (vec!["--json", "submit", "--help"], "submit"),
        (vec!["--json", "htcondor", "pool-check"], "htcondor"),
        (vec!["--json", "unit-templates"], "unit-templates"),
        (vec!["--json", "dashboard"], "dashboard"),
        (vec!["--json", "install", "gui"], "install"),
    ] {
        assert!(
            error_doc(&run_cli(&args), json!(cmd)).contains("json-unsupported"),
            "{args:?}"
        );
    }
}

#[test]
fn cli_adv_tiering_aliases_prefixes_and_protocol() {
    let dir = cli_dir("adv");
    let state = dir.0.join("state");
    let state_s = state.to_string_lossy().into_owned();
    // One dispatch by every spelling, byte for byte in a pipe: the old
    // name prints no note where a caller captures both streams, and a
    // prefix doesn't change the document either.
    let first = run_cli(&["--json", "adv", "identity", "--state", &state_s]);
    assert!(
        first.status.success() && first.stderr.is_empty(),
        "{first:?}"
    );
    for args in [
        vec!["--json", "identity", "--state", &state_s],
        vec!["--json", "adv", "id", "--state", &state_s],
    ] {
        let out = run_cli(&args);
        assert_eq!(out.stdout, first.stdout, "{args:?}");
        assert!(
            out.stderr.is_empty(),
            "{args:?}: {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status, first.status);
    }
    // The listing answers at every level, identically.
    let listing = run_cli(&["adv"]);
    assert!(listing.status.success() && listing.stderr.is_empty());
    for args in [
        vec!["adv", "--help"],
        vec!["adv", "-h"],
        vec!["help", "adv"],
    ] {
        let out = run_cli(&args);
        assert_eq!(out.stdout, listing.stdout, "{args:?}");
        assert!(out.status.success(), "{args:?}");
    }
    // One help page by every spelling, prefixes under help included.
    let page = run_cli(&["help", "token"]);
    for args in [
        vec!["token", "--help"],
        vec!["adv", "token", "--help"],
        vec!["help", "adv", "token"],
        vec!["help", "adv", "tok"],
        vec!["adv", "tok", "mint", "--help"],
    ] {
        let out = run_cli(&args);
        assert_eq!(out.stdout, page.stdout, "{args:?}");
        assert!(out.stderr.is_empty(), "{args:?}");
    }
    // Prefix errors are one line, the document names adv where nothing
    // resolved, and a resolved failure names the canonical command.
    assert_eq!(
        error_doc(&run_cli(&["--json", "adv", "t"]), json!("adv")),
        "ambiguous adv prefix 't' in 'adv': token, tray"
    );
    assert!(
        error_doc(&run_cli(&["--json", "adv", "submit"]), json!("adv"))
            .starts_with("unknown adv command 'submit'")
    );
    assert!(
        error_doc(&run_cli(&["--json", "adv", "bogus"]), json!("adv")).contains("run 'farmd adv'")
    );
    assert!(error_doc(
        &run_cli(&["--json", "adv", "tok", "revoke", "--state", &state_s, "--id", "nope"]),
        json!("token")
    )
    .contains("token-unknown"));
    // Refusals don't move: a refused mint under adv mints nothing, and
    // the listing itself is a document.
    let fresh = dir.0.join("never-minted");
    let fresh_s = fresh.to_string_lossy().into_owned();
    assert!(error_doc(
        &run_cli(&[
            "--json", "adv", "token", "mint", "--state", &fresh_s, "--id", "w", "--role", "worker"
        ]),
        json!("token")
    )
    .contains("shown once"));
    assert!(!fresh.exists(), "a refused mint created state");
    assert!(error_doc(&run_cli(&["--json", "adv"]), json!("adv")).contains("json-unsupported"));
    let out = run_cli(&["adv", "--json", "token"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--json goes before 'adv'"));
    // The top level doesn't prefix, and its unknown command is one line
    // with no usage inside it.
    let why = error_doc(&run_cli(&["--json", "tok"]), json!("tok"));
    assert_eq!(
        why,
        "unknown command tok (see farmd --help; operator commands are under farmd adv)"
    );
    // Protocol refuses the new spelling and keeps the old one, where a
    // missing config is still the wrapper's own refusal.
    for sub in ["wrapper", "launcher", "launch", "capacity-ad"] {
        let out = run_cli(&["adv", "htcondor", sub]);
        assert_eq!(out.status.code(), Some(1), "{sub}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("htcondor-protocol:"),
            "{sub}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = run_cli(&["htcondor", "wrapper"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("missing --config"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Mode's aliases have help now, and the page documents them.
    let mode = run_cli(&["help", "mode"]);
    for alias in ["paused", "pause-1h", "pause-4h"] {
        let out = run_cli(&["mode", alias, "--help"]);
        assert_eq!(out.stdout, mode.stdout, "{alias}");
        assert!(String::from_utf8_lossy(&mode.stdout).contains(alias));
    }
    // A subcommand doesn't prefix either, since the scan never reads
    // the tail.
    assert!(
        error_doc(&run_cli(&["--json", "adv", "token", "mi"]), json!("token"))
            .starts_with("usage: farmd token")
    );
    // Nothing rendered changed spelling. The printed units name a
    // binary the operator chose, so they keep the old commands even
    // though a person now types adv.
    for args in [vec!["unit-templates"], vec!["adv", "unit-templates"]] {
        let out = run_cli(&args);
        assert!(out.status.success(), "{args:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(" serve --state"), "{text}");
        assert!(text.contains(" worker --config"), "{text}");
        assert!(
            !text.contains("adv serve") && !text.contains("adv worker"),
            "{text}"
        );
    }
    // Protocol help under adv still answers, because documentation
    // about a thing an operator installs isn't running it.
    let out = run_cli(&["adv", "htcondor", "wrapper", "--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("capacity-ad"));
    // The terminal half of the alias note, through a real
    // pseudo-terminal on stderr with stdout still a pipe.
    {
        use std::os::unix::io::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let child = Command::new(BIN)
            .args(["--json", "identity", "--state", &state_s])
            .stdout(Stdio::piped())
            .stderr(unsafe { std::fs::File::from_raw_fd(slave) })
            .spawn()
            .unwrap();
        let mut noted = String::new();
        // A master whose slave has closed may answer EIO rather than
        // end of file, and either one means the child is done talking.
        let _ = unsafe { std::fs::File::from_raw_fd(master) }.read_to_string(&mut noted);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, first.stdout, "a terminal changed stdout");
        assert!(
            noted.contains("note: 'farmd identity' is now 'farmd adv identity'"),
            "{noted:?}"
        );
    }
    // A value that happens to be the word adv belongs to the parser.
    let out = run_cli(&["submit", "--label", "adv"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing --idempotency-key"));
}

#[test]
fn cli_json_doctor_and_wait_print_one_document_then_fail() {
    // A runtime on PATH that can't answer is an unhealthy report, with
    // nothing to contact and no container started.
    let dir = cli_dir("doctor");
    let bin = dir.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("podman"), "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(bin.join("podman"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(BIN)
        .args(["--json", "doctor"])
        .env("PATH", &bin)
        .env_remove("CONTAINER_HOST")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let doc = one_doc(&out);
    assert_eq!(doc["schema"], "farmd/doctor/v1", "{doc}");
    assert_eq!(doc["healthy"], false, "{doc}");
    let lines = doc["lines"].as_array().unwrap();
    assert!(
        lines
            .iter()
            .any(|l| l.as_str().unwrap().contains("executor host"))
            && lines
                .iter()
                .any(|l| l.as_str().unwrap().contains("executor podman")),
        "{doc}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot run jobs"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Without the flag the same report is lines, at the same code.
    let plain = Command::new(BIN)
        .arg("doctor")
        .env("PATH", &bin)
        .env_remove("CONTAINER_HOST")
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&plain.stdout).contains("executor podman"));

    // Wait over a job that didn't succeed prints the job and nothing
    // after it. A queued job cancelled before any worker exists ends
    // cancelled at once, so nothing here waits on a clock.
    let f = Farm::new("json-wait", &[]);
    let id = f.submit(spec("jw", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    let out = f.cli(&[
        "--json",
        "wait",
        "--job",
        &id,
        "--server",
        &f.addr,
        "--server-key",
        &f.key,
        "--token-file",
        f.dir.join("me.token").to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let doc = one_doc(&out);
    assert_eq!(doc["job"]["id"].as_str().unwrap(), id, "{doc}");
    assert_eq!(doc["job"]["state"], "cancelled", "{doc}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ended cancelled"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn categories_and_load_reach_the_operators_fleet_view_only() {
    let mut f = Farm::new("fleet", &[]);
    let nice = f.script("nice.sh", "nice > \"$2/out.txt\"");
    f.worker("w1", 1, vec![("check", argv(&nice, "w1"))]);
    f.wait_workers(1);
    let tagged = |key: &str, category: &str| {
        let mut s = spec(key, "check");
        s["category"] = json!(category);
        s
    };
    for bad in ["", "two words", "a/b", &"x".repeat(65)] {
        let e = f.call("me", "submit", tagged("bad", bad), &[]).unwrap_err();
        assert!(e.contains("category"), "{e}");
    }
    let mut ids = vec![];
    for body in [
        tagged("k1", "self-play"),
        tagged("k2", "ci"),
        spec("k3", "check"),
    ] {
        ids.push(
            f.submit(body, &[])["job"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    for id in &ids {
        f.wait_state(id, &["succeeded"]);
    }
    assert_eq!(f.status(&ids[0])["job"]["spec"]["category"], "self-play");

    // Foreground work starts a little nicer than the worker itself, unless
    // the worker is already nicer than that.
    let out = f.dir.join("collected");
    let collected = f.cli(&[
        "collect",
        "--job",
        &ids[0],
        "--out",
        out.to_str().unwrap(),
        "--server",
        &f.addr,
        "--server-key",
        &f.key,
        "--token-file",
        f.dir.join("me.token").to_str().unwrap(),
    ]);
    assert!(collected.status.success(), "{collected:?}");
    let ours = Command::new("nice").output().unwrap();
    let ours: i32 = String::from_utf8_lossy(&ours.stdout)
        .trim()
        .parse()
        .unwrap();
    let ran: i32 = std::fs::read_to_string(out.join("out.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(ran, ours.max(5));

    // Admins only, over the wire.
    let body =
        |view: &str, category: Value| json!({"view": view, "hours": 24, "category": category});
    for who in ["me", "w1"] {
        let e = f
            .call(who, "fleet", body("now", Value::Null), &[])
            .unwrap_err();
        assert!(e.starts_with("wrong-role"), "{e}");
    }
    assert!(f
        .call(
            "root",
            "fleet",
            json!({"view": "now", "hours": 5, "category": null}),
            &[]
        )
        .is_err());
    let now = f
        .call("root", "fleet", body("now", Value::Null), &[])
        .unwrap()
        .0;
    assert!(
        now["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "w1"),
        "{now}"
    );

    let jobs = f
        .call("root", "fleet", body("jobs", Value::Null), &[])
        .unwrap()
        .0;
    assert_eq!(
        jobs["overall"]["succeeded"], jobs["overall"]["total"],
        "{jobs}"
    );
    assert!(jobs["overall"]["total"].as_u64().unwrap() >= 3);
    let names: Vec<&str> = jobs["categories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["category"].as_str().unwrap())
        .collect();
    for name in ["self-play", "ci", "uncategorized"] {
        assert!(names.contains(&name), "{names:?}");
    }

    // The operator's command reads the same thing on the server itself.
    let state = f.dir.join("state");
    let local = |args: &[&str]| {
        let mut all = vec!["fleet"];
        all.extend_from_slice(args);
        all.extend_from_slice(&["--state", state.to_str().unwrap()]);
        let out = f.cli(&all);
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let one = local(&["jobs", "--window", "24h", "--category", "ci"]);
    assert_eq!(one["overall"]["total"], 1, "{one}");
    let recent = one["recent"].as_array().unwrap();
    assert_eq!((recent.len(), &recent[0]["id"]), (1, &json!(ids[1])));
    // The server records its first sample as it starts.
    let load = wait_until("a load sample", || {
        let load = local(&["load", "--window", "7d"]);
        (!load["samples"].as_array()?.is_empty()).then_some(load)
    });
    assert!(load["samples"][0]["workers_online"].is_u64(), "{load}");
}

#[test]
fn bound_desktop_sees_only_its_workers_job_metadata() {
    let mut f = Farm::new("worker-view", &[]);
    let state = f.dir.join("state");
    let client = f.cli(&[
        "token",
        "mint",
        "--state",
        state.to_str().unwrap(),
        "--id",
        "desktop",
        "--role",
        "client",
    ]);
    assert!(client.status.success());
    f.tokens.insert(
        "desktop".into(),
        String::from_utf8(client.stdout).unwrap().trim().into(),
    );
    let mut tagged = spec("local-batch", "check");
    tagged["category"] = json!("self-play");
    let local = f.submit(tagged, &[])["job"]["id"].clone();
    let remote = f.submit(spec("remote-batch", "check"), &[])["job"]["id"].clone();
    // The worker gets the job without its category: one that predates the
    // field would refuse the whole claim.
    let claim = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(claim["job"]["id"], local);
    assert!(!claim.to_string().contains("self-play"), "{claim}");
    assert_eq!(
        f.call("w2", "claim", raw_ad(), &[]).unwrap().0["job"]["id"],
        remote
    );
    let view = || f.call("desktop", "worker-jobs", json!({}), &[]).unwrap().0;
    assert!(view()["jobs"].as_array().unwrap().is_empty());
    // Health names no machine to a client that isn't bound to one, and
    // an operator still sees them all.
    let health = |who: &str| f.call(who, "health", json!({}), &[]).unwrap().0;
    assert_eq!(health("desktop")["workers"]["total"], 0);
    assert_eq!(health("desktop")["jobs"]["by_state"]["running"], 0);
    assert_eq!(health("root")["workers"]["total"], 2);
    let own = health("w2");
    assert_eq!(own["workers"]["total"], 1);
    assert!(!own.to_string().contains("w1"), "{own}");
    let queue = || f.call("desktop", "queue", json!({}), &[]).unwrap().0;
    assert!(queue()["jobs"].as_array().unwrap().is_empty());
    let bound = f.cli(&[
        "token",
        "bind-worker-view",
        "--state",
        state.to_str().unwrap(),
        "--id",
        "desktop",
        "--worker",
        "w1",
    ]);
    assert!(bound.status.success());
    let bound = health("desktop");
    assert_eq!(bound["workers"]["total"], 1);
    assert_eq!(bound["workers"]["allocated_fresh_cpu_millicores"], 1000);
    assert_eq!(bound["jobs"]["by_state"]["running"], 1);
    assert!(!bound.to_string().contains("w2"), "{bound}");
    let visible = view();
    assert_eq!(visible["worker_id"], "w1");
    let rows = visible["jobs"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], local);
    assert_eq!(rows[0]["label"], "local-batch");
    assert_eq!(rows[0]["cpu_millicores"], 1000);
    assert_eq!(rows[0]["category"], "self-play");
    let listed = queue();
    assert_eq!(listed["worker_id"], "w1");
    let listed = listed["jobs"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], local);
    assert_eq!(listed[0]["state"], "running");
    assert_eq!(listed[0]["profile"], "check");
    assert_eq!(listed[0]["worker"], "w1");
    assert!(listed[0].get("submitter").is_none());
    assert!(listed[0].get("attempts").is_none());
    assert!(listed[0].get("spec").is_none());
    for verb in ["hold", "release", "reorder", "cancel"] {
        assert!(f
            .call("desktop", verb, json!({"job_id": local}), &[])
            .unwrap_err()
            .starts_with("wrong-role"));
    }
    let token = f.dir.join("desktop.token");
    std::fs::write(&token, &f.tokens["desktop"]).unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = f.dir.join("desktop.json");
    std::fs::write(&config, json!({
        "schema": "farmd/client/v1",
        "client": {"server": f.addr, "server_key": f.key, "token_file": token, "auto_update": false},
    }).to_string()).unwrap();
    let output = f.cli(&["queue", "--client-config", config.to_str().unwrap()]);
    assert!(output.status.success(), "client queue command failed");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["jobs"][0]["id"], local);
    assert_eq!(result["worker_id"], "w1");
    assert!(f
        .call(
            "desktop",
            "get-log",
            json!({"job_id": local, "offset": 0}),
            &[]
        )
        .is_err());
    let revoked = f.cli(&[
        "token",
        "revoke",
        "--state",
        state.to_str().unwrap(),
        "--id",
        "w1",
    ]);
    assert!(revoked.status.success());
    assert!(view()["jobs"].as_array().unwrap().is_empty());
    assert!(queue()["jobs"].as_array().unwrap().is_empty());
}

#[test]
fn queue_controls_survive_restart_and_apply_to_the_next_claim() {
    let mut f = Farm::new("queue-control", &["--max-queued-jobs", "3"]);
    let submit = |key| {
        f.submit(spec(key, "check"), &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let first = submit("first");
    let second = submit("second");
    let held = submit("held");
    assert!(f
        .call("other", "hold", json!({"job_id": &first}), &[])
        .unwrap_err()
        .starts_with("not-your-job"));
    assert!(f
        .call(
            "w1",
            "reorder",
            json!({"job_id": &first, "priority": 42}),
            &[]
        )
        .is_err());
    let ctl = |verb, id: &str, extra: &[&str]| {
        let token = f.dir.join("me.token");
        let mut args = vec![
            verb,
            "--job",
            id,
            "--server",
            &f.addr,
            "--server-key",
            &f.key,
            "--token-file",
            token.to_str().unwrap(),
        ];
        args.extend(extra.iter().copied());
        let out = f.cli(&args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(ctl("hold", &held, &[])["job"]["state"], "waiting");
    assert_eq!(ctl("release", &held, &[])["job"]["state"], "queued");
    assert_eq!(ctl("hold", &held, &[])["job"]["state"], "waiting");
    assert_eq!(
        ctl("reorder", &second, &["--priority", "42"])["priority"],
        42
    );
    assert_eq!(ctl("reorder", &held, &["--priority", "80"])["priority"], 80);
    assert!(f
        .call("me", "submit", spec("over-quota", "check"), &[])
        .unwrap_err()
        .starts_with("quota:"));
    assert!(f
        .call(
            "me",
            "reorder",
            json!({"job_id": &first, "priority": "42"}),
            &[]
        )
        .is_err());
    let mut server = f.server.take().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    f.start_server("127.0.0.1:0");
    assert_eq!(f.status(&held)["job"]["state"], "waiting");
    assert_eq!(f.status(&held)["priority"], 80);
    let claim = || f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(claim()["job"]["id"], second);
    assert!(f
        .call("me", "hold", json!({"job_id": &second}), &[])
        .unwrap_err()
        .starts_with("job-not-queued"));
    for _ in 0..2 {
        assert_eq!(
            f.call("root", "release", json!({"job_id": &held}), &[])
                .unwrap()
                .0["job"]["state"],
            "queued"
        );
    }
    assert_eq!(
        f.call("w2", "claim", raw_ad(), &[]).unwrap().0["job"]["id"],
        held
    );
    f.call("me", "hold", json!({"job_id": &first}), &[])
        .unwrap();
    assert_eq!(
        f.call("me", "cancel", json!({"job_id": &first}), &[])
            .unwrap()
            .0["job"]["state"],
        "cancelled"
    );
}

#[test]
fn a_committed_log_append_can_be_replayed_after_a_lost_reply() {
    let farm = Farm::new("log-replay", &["--log-cap-bytes", "12"]);
    farm.call("w1", "claim", raw_ad(), &[]).unwrap();
    let submitted = farm.submit(spec("replay", "check"), &[]);
    let id = submitted["job"]["id"].as_str().unwrap();
    let claim = farm.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    let generation = claim["generation"].as_u64().unwrap();
    let append = |offset, bytes: &[u8]| {
        farm.call(
            "w1",
            "append-log",
            json!({"job_id": id, "generation": generation, "offset": offset}),
            bytes,
        )
        .map(|(reply, _)| reply)
    };

    append(0, b"aaa").unwrap();
    // The periodic upload committed, but the worker did not receive its reply.
    // The final upload starts at the same cursor and can contain new output.
    let committed = append(3, b"bbb").unwrap();
    assert_eq!(append(3, b"bbb").unwrap(), committed);
    assert!(append(3, b"bbXccc")
        .unwrap_err()
        .starts_with("wrong-offset"));
    assert!(append(3, b"bb").unwrap_err().starts_with("wrong-offset"));
    assert!(append(7, b"ccc").unwrap_err().starts_with("wrong-offset"));
    assert_eq!(append(3, b"bbbccc").unwrap()["log_bytes"], 9);

    let clipped = append(9, b"dddeee").unwrap();
    assert_eq!(clipped["truncated"], true);
    assert_eq!(append(9, b"dddeee").unwrap(), clipped);
    assert!(append(9, b"ddXeee")
        .unwrap_err()
        .starts_with("wrong-offset"));
    let (_, log) = farm
        .call("me", "get-log", json!({"job_id": id, "offset": 0}), &[])
        .unwrap();
    assert_eq!(log, b"aaabbbcccddd\n[farmd: log truncated at 12 bytes]\n");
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
fn bundle_cache_hit_needs_no_fetch_and_timings_ride_the_reason() {
    let mut f = Farm::new("bundle-cache", &["--lease-ms", "5000"]);
    let (commit, tree, bundle) = bundle_repo(&f);
    let sha = farmd::sha256_hex(&bundle);
    let job = |key: &str, commit: &str, tree: &str| {
        let mut s = spec(key, "check");
        s["input"] = json!({"kind": "git-bundle", "commit": commit, "tree": tree});
        s["max_attempts"] = json!(1);
        s
    };
    let s = f.script(
        "g.sh",
        "cat \"$4/file.txt\" > \"$2/out.txt\"; echo checked-$3",
    );
    let veto = f.worker_full(
        "w1",
        1,
        vec![("check", argv(&s, "w1"))],
        &[],
        json!({"bundle_cache_bytes": 10_000_000u64}),
    );
    let reason = |done: &Value| done["job"]["result_reason"].as_str().unwrap().to_string();
    let first = f.submit(job("cache-first", &commit, &tree), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&first, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let r = reason(&done);
    assert!(
        r.contains(&format!("setup cache=miss bytes={} fetch=", bundle.len())),
        "{r}"
    );
    for field in ["hash=", "clone=", "checkout=", "verify="] {
        assert!(r.contains(field), "{r}");
    }
    let t = &done["job"]["attempts"][0]["timings"];
    assert_eq!(t["cache"], "miss", "{t}");
    assert_eq!(t["bundle_bytes"], bundle.len() as u64);
    assert!(t["run_ms"].is_u64() && t["collect_ms"].is_u64(), "{t}");
    assert!(t["artifact_bytes"].as_u64().unwrap() > 0, "{t}");
    assert!(f.dir.join("w1-state/bundles").join(&sha).is_file());
    assert!(
        !f.dir
            .join("w1-state/attempts")
            .join(format!("{first}-g1/input.bundle"))
            .exists(),
        "no attempt copy when cached"
    );
    // Queue the repeat under the veto (have/want re-proves the stored
    // blob, so it must still be whole at submit), then corrupt the
    // server's copy: a hit that succeeds fetched nothing.
    std::fs::write(&veto, "").unwrap();
    let mut again = job("cache-again", &commit, &tree);
    again["input"]["blob_sha256"] = json!(sha);
    let second = f.submit(again, &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let blob_path = f.dir.join("state/blobs").join(&sha);
    let mut bytes = std::fs::read(&blob_path).unwrap();
    bytes[10] ^= 0xff;
    std::fs::write(&blob_path, bytes).unwrap();
    std::fs::remove_file(&veto).unwrap();
    let done = f.wait_state(&second, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert!(
        reason(&done).contains("setup cache=hit bytes="),
        "{}",
        reason(&done)
    );
    // A different bundle misses, and a setup failure carries timings too.
    let repo = f.dir.join("repo");
    std::fs::write(repo.join("file.txt"), "second\\n").unwrap();
    for args in [&["add", "."][..], &["commit", "-qm", "two"]] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let git = |args: &[&str]| {
        String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string()
    };
    let (commit2, tree2) = (
        git(&["rev-parse", "HEAD"]),
        git(&["rev-parse", "HEAD^{tree}"]),
    );
    git(&[
        "bundle",
        "create",
        f.dir.join("r2.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    let bundle2 = std::fs::read(f.dir.join("r2.bundle")).unwrap();
    let third = f.submit(job("cache-other", &commit2, &tree2), &bundle2)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&third, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert!(
        reason(&done).contains("setup cache=miss bytes="),
        "{}",
        reason(&done)
    );
    let bad = f.submit(job("cache-wrong-tree", &commit2, &"0".repeat(40)), &bundle2)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&bad, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "could_not_run", "{done}");
    let r = reason(&done);
    assert!(
        r.contains("checkout-verification") && r.contains("setup cache=hit bytes="),
        "{r}"
    );
}

#[test]
fn held_setup_renews_its_lease_and_git_is_isolated() {
    let mut f = Farm::new("setup", &["--lease-ms", "15000"]);
    let (commit, tree, bundle) = bundle_repo(&f);
    // Block checkout until the server observes an independent renewal.
    // The operator gitconfig filter and inherited GIT_DIR must not affect it.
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
    // A held clone signals that the attempt still owns setup. Both halves
    // release that same latch after observing their server-side event.
    let hold_clone = f.dir.join("hold-clone");
    let clone_held = f.dir.join("clone-held");
    std::fs::write(
        &g,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = clone ]; then \
             if [ -e '{0}' ]; then touch '{1}'; \
             while [ -e '{0}' ]; do sleep 0.05; done; fi; \
             fi; done\nexec {real_git} \"$@\"\n",
            hold_clone.display(),
            clone_held.display()
        ),
    )
    .unwrap();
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
    std::fs::write(&hold_clone, "").unwrap();
    let id = f.submit(job("slow"), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_until("clone held in setup", || clone_held.exists().then_some(()));
    let first = f
        .call("me", "status", json!({"job_id": id}), &[])
        .unwrap()
        .0;
    let first_deadline = first["job"]["attempts"][0]["lease_expires_ms"]
        .as_u64()
        .unwrap();
    wait_until("lease deadline extended while checkout was blocked", || {
        let snapshot = f
            .call("me", "status", json!({"job_id": id}), &[])
            .unwrap()
            .0;
        let attempts = snapshot["job"]["attempts"].as_array()?;
        assert_eq!(attempts.len(), 1, "setup was reclaimed");
        let deadline = attempts[0]["lease_expires_ms"].as_u64()?;
        (deadline > first_deadline).then_some(())
    });
    std::fs::remove_file(&hold_clone).unwrap();
    std::fs::remove_file(&clone_held).unwrap();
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
    // Cancelled during setup: the profile must never spawn. The clone
    // is held, not merely slow, so the cancellation is recorded while
    // setup provably still owns the attempt; releasing it then leaves
    // the worker's pre-spawn renewal no other correct answer. This is
    // the explicit before-spawn case the proven-group test must not
    // stumble into by cancelling on the running state alone.
    std::fs::write(&hold_clone, "").unwrap();
    let id = f.submit(job("cancelled-setup"), &bundle)["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    wait_until("cancelled-setup clone held in setup", || {
        clone_held.exists().then_some(())
    });
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    std::fs::remove_file(&hold_clone).unwrap();
    let done = f.wait_state(&id, &["aborted", "succeeded", "failed"]);
    assert_eq!(done["job"]["state"], "aborted", "{done}");
    assert!(
        done["job"]["result_reason"]
            .as_str()
            .unwrap()
            .starts_with("cancelled before spawn"),
        "{done}"
    );
    assert!(
        !f.dir.join(format!("ran-{id}")).exists(),
        "cancelled attempt spawned"
    );
}

#[test]
fn queue_of_120_paginates_and_cli_shows_all() {
    let f = Farm::new("bigqueue", &[]);
    // A registered worker too: it fits the first page (its collection is
    // exhausted while jobs remain), so the CLI must advance the worker
    // cursor past it or the genuine server repeats it on page two.
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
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
    let workers = all["workers"].as_array().unwrap();
    assert_eq!(workers.len(), 1, "worker repeated or lost: {workers:?}");
    assert_eq!(workers[0]["id"], "w1");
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
        let c = json!({"schema": "farmd/wire/v4", "challenge": "0".repeat(64)});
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
        json!({"schema": "farmd/wire/v4", "verb": verb,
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

/// 2027-01-01: one aged 32-CPU job stopped every machine it could ever have
/// run on. It can run on one, so only the one nearest to having room waits.
#[test]
fn a_protected_job_drains_one_worker_and_the_others_go_on() {
    let f = Farm::new(
        "one-reservation",
        &["--protected-after-ms", "300", "--lease-ms", "30000"],
    );
    let room = |running: u64, free_cpus: u64| {
        let mut ad = raw_ad();
        ad["ad"]["slots"] = json!(8);
        ad["ad"]["running"] = json!(running);
        ad["ad"]["free_cpus"] = json!(free_cpus);
        ad
    };
    let sized = |key: &str, cpus: u64| {
        let mut s = spec(key, "check");
        s["resources"]["cpus"] = json!(cpus);
        s
    };
    // w1 lacks five of the six CPUs, w2 two of them.
    f.call("w1", "claim", room(1, 1), &[]).unwrap();
    f.call("w2", "claim", room(1, 4), &[]).unwrap();
    let large = f.submit(sized("large", 6), &[]);
    let submitted = large["job"]["submitted_ms"].as_u64().unwrap();
    wait_until("large aged", || {
        (farmd::now_ms() >= submitted + 300).then_some(())
    });
    let small = f.submit(sized("small", 1), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let why = f.status(&small)["explain"].as_str().unwrap().to_string();
    assert!(why.starts_with("eligible"), "w1 is free for it: {why}");

    let held = f.call("w2", "claim", room(1, 4), &[]).unwrap().0;
    assert!(
        held["why"].as_str().is_some_and(|w| w.contains("draining")),
        "the nearer worker drains: {held}"
    );
    let went_on = f.call("w1", "claim", room(1, 1), &[]).unwrap().0;
    assert_eq!(went_on["job"]["id"], json!(small), "{went_on}");
    let claimed = f.call("w2", "claim", room(0, 8), &[]).unwrap().0;
    assert_eq!(claimed["job"]["id"], large["job"]["id"], "{claimed}");
}

/// A machine whose owner holds part of it back runs nothing and still has no
/// room. Draining it would idle it for good, and the large job with it.
#[test]
fn a_protected_job_does_not_wait_for_a_machine_with_nothing_to_drain() {
    let f = Farm::new(
        "nothing-to-drain",
        &["--protected-after-ms", "300", "--lease-ms", "30000"],
    );
    let room = |running: u64, free_cpus: u64| {
        let mut ad = raw_ad();
        ad["ad"]["slots"] = json!(8);
        ad["ad"]["running"] = json!(running);
        ad["ad"]["free_cpus"] = json!(free_cpus);
        ad
    };
    // w1 lacks one CPU of six but is empty; w2 lacks four and is busy.
    f.call("w1", "claim", room(0, 5), &[]).unwrap();
    f.call("w2", "claim", room(1, 2), &[]).unwrap();
    let mut large = spec("large", "check");
    large["resources"]["cpus"] = json!(6);
    let submitted = f.submit(large, &[])["job"]["submitted_ms"]
        .as_u64()
        .unwrap();
    wait_until("large aged", || {
        (farmd::now_ms() >= submitted + 300).then_some(())
    });
    let small = f.submit(spec("small", "check"), &[])["job"]["id"].clone();
    let held = f.call("w2", "claim", room(1, 2), &[]).unwrap().0;
    assert!(
        held["why"].as_str().is_some_and(|w| w.contains("draining")),
        "{held}"
    );
    let went_on = f.call("w1", "claim", room(0, 5), &[]).unwrap().0;
    assert_eq!(went_on["job"]["id"], small, "{went_on}");
}

fn submit_at(f: &Farm, key: &str, cpus: u64, priority: i64) -> Value {
    let mut s = spec(key, "check");
    s["resources"]["cpus"] = json!(cpus);
    let job = f.submit(s, &[])["job"].clone();
    let to = json!({"job_id": job["id"], "priority": priority});
    f.call("me", "reorder", to, &[]).unwrap();
    job
}

/// 2027-01-02, 2:03 AM ET: two builds of priority 100 that had waited half an
/// hour started while six of priority 375 to 400 stood in the line.
#[test]
fn half_an_hour_of_waiting_does_not_pass_a_much_more_urgent_job() {
    let f = Farm::new("aged-rank", &["--protected-after-ms", "3000"]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    let old = submit_at(&f, "old", 1, 100);
    let near = submit_at(&f, "near", 1, 100);
    let submitted = near["submitted_ms"].as_u64().unwrap();
    wait_until("both aged", || {
        (farmd::now_ms() >= submitted + 3000).then_some(())
    });
    submit_at(&f, "slightly-above", 1, 120);
    let urgent = submit_at(&f, "urgent", 1, 400);
    let claim = |w: &str| f.call(w, "claim", raw_ad(), &[]).unwrap().0["job"]["id"].clone();
    assert_eq!(claim("w1"), urgent["id"], "400 goes before an aged 100");
    assert_eq!(
        claim("w2"),
        old["id"],
        "an aged 100 goes before a fresh 120"
    );
}

/// A landing test of 32 CPUs waited half an hour each time, while smaller
/// builds took every place that came free.
#[test]
fn an_urgent_large_job_drains_a_worker_from_the_start() {
    let f = Farm::new("urgent-reservation", &[]);
    let mut ad = raw_ad();
    for (k, v) in [("slots", 8), ("running", 1), ("free_cpus", 4)] {
        ad["ad"][k] = json!(v);
    }
    let claim = || f.call("w1", "claim", ad.clone(), &[]).unwrap().0;
    claim();
    let gate = submit_at(&f, "gate", 6, 200);
    let small = submit_at(&f, "small", 1, 100);
    let held = claim();
    assert!(
        held["why"].as_str().is_some_and(|w| w.contains("draining")),
        "{held}"
    );
    let why = f.status(small["id"].as_str().unwrap());
    let holder = format!(
        "protected job ahead: {} on w1",
        gate["id"].as_str().unwrap()
    );
    assert_eq!(why["explain"], holder, "{why}");
    // What comes before the large job in the line doesn't wait for it.
    let first = submit_at(&f, "first", 1, 300);
    let why = f.status(first["id"].as_str().unwrap());
    assert!(
        why["explain"].as_str().unwrap().starts_with("eligible"),
        "{why}"
    );
    assert_eq!(claim()["job"]["id"], first["id"]);
    // An ordinary one holds nothing back before the protection bound.
    let lower = json!({"job_id": gate["id"], "priority": 199});
    f.call("me", "reorder", lower, &[]).unwrap();
    assert_eq!(claim()["job"]["id"], small["id"]);
}

/// 2027-01-02: one job of 48 GB and priority 100 held a machine's free room
/// while 59 others waited, also one of priority 950 and short ones.
#[test]
fn a_job_that_holds_room_lets_more_urgent_and_short_jobs_pass() {
    let f = Farm::new("holder-passes", &["--protected-after-ms", "300"]);
    let claim = |running: u64, free: u64| {
        let mut ad = raw_ad();
        for (k, v) in [("slots", 8), ("running", running), ("free_cpus", free)] {
            ad["ad"][k] = json!(v);
        }
        f.call("w1", "claim", ad, &[]).unwrap().0
    };
    claim(0, 8); // register
    let limited = |key: &str, cpus: u64, secs: u64| {
        let mut s = spec(key, "check");
        s["resources"]["cpus"] = json!(cpus);
        s["timeout_secs"] = json!(secs);
        f.submit(s, &[])["job"].clone()
    };
    let running = limited("running", 4, 3600);
    assert_eq!(claim(0, 8)["job"]["id"], running["id"]);
    let holder = limited("holder", 6, 3600);
    let submitted = holder["submitted_ms"].as_u64().unwrap();
    wait_until("holder aged", || {
        (farmd::now_ms() >= submitted + 300).then_some(())
    });
    let long = limited("long", 1, 3600);
    assert!(
        claim(1, 4)["job"].is_null(),
        "it would outlast the running job"
    );
    let short = limited("short", 1, 600);
    assert_eq!(claim(1, 4)["job"]["id"], short["id"]);
    let more = json!({"job_id": long["id"], "priority": 1});
    f.call("me", "reorder", more, &[]).unwrap();
    assert_eq!(claim(2, 3)["job"]["id"], long["id"], "higher priority");
}

/// Builds of 30 to 60 minutes' limit took each freed place before a landing
/// gate, because they would "surely" end before the longest running job.
#[test]
fn nothing_of_lower_priority_passes_a_waiting_gate() {
    let f = Farm::new("gate-first", &["--protected-after-ms", "20"]);
    let claim = |running: u64, free: u64| {
        let mut ad = raw_ad();
        for (k, v) in [
            ("slots", 8),
            ("cpus", 16),
            ("running", running),
            ("free_cpus", free),
        ] {
            ad["ad"][k] = json!(v);
        }
        f.call("w1", "claim", ad, &[]).unwrap().0
    };
    claim(0, 16); // register
    let limited = |key: &str, cpus: u64, secs: u64, priority: i64| {
        let mut s = spec(key, "check");
        s["resources"]["cpus"] = json!(cpus);
        s["timeout_secs"] = json!(secs);
        let job = f.submit(s, &[])["job"].clone();
        let to = json!({"job_id": job["id"], "priority": priority});
        f.call("me", "reorder", to, &[]).unwrap();
        job["id"].clone()
    };
    let running = limited("running", 4, 3600, 0);
    assert_eq!(claim(0, 16)["job"]["id"], running);
    // 20 ms of waiting add 50, so this one soon ranks above 1000.
    let old = limited("old", 1, 3600, 850);
    std::thread::sleep(Duration::from_millis(200));
    let gate = limited("gate", 6, 3600, 900);
    let short = limited("short", 1, 60, 399);
    let held = claim(1, 4);
    assert!(held["job"].is_null(), "{held}");
    let why = f.status(short.as_str().unwrap());
    let ahead = format!("protected job ahead: {} on w1", gate.as_str().unwrap());
    assert_eq!(why["explain"], ahead, "{why}");
    let more = limited("more", 1, 3600, 950);
    assert_eq!(claim(1, 4)["job"]["id"], more, "higher priority");
    assert_eq!(claim(2, 11)["job"]["id"], gate, "before the old one");
    assert_eq!(claim(3, 5)["job"]["id"], old);
}

#[test]
fn submit_warns_of_a_job_over_half_of_the_largest_machine() {
    let f = Farm::new("half-memory", &[]);
    let mut ad = raw_ad();
    for k in ["memory_bytes", "free_memory_bytes"] {
        ad["ad"][k] = json!(100u64 << 30);
    }
    f.call("w1", "claim", ad, &[]).unwrap();
    for (gb, warned) in [(50u64, false), (51, true)] {
        let mut s = spec(&format!("gb{gb}"), "check");
        s["resources"]["memory_bytes"] = json!(gb << 30);
        let answer = f.submit(s, &[]);
        let warning = answer["warning"].as_str();
        assert_eq!(
            warning.is_some_and(|w| w.contains("half of w1")),
            warned,
            "{answer}"
        );
    }
}

/// The server's small disk held the sources of every ended job, 12 MB each, so
/// it could not keep the jobs themselves for a day.
#[test]
fn the_input_of_an_ended_job_goes_and_the_job_stays() {
    let f = Farm::new("ended-input", &[]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    let (commit, tree, bundle) = bundle_repo(&f);
    let stored = f.dir.join("state/blobs").join(farmd::sha256_hex(&bundle));
    let job = |key: &str| {
        let mut s = spec(key, "check");
        s["input"] = json!({"kind": "git-bundle", "commit": commit, "tree": tree});
        let id = f.submit(s, &bundle)["job"]["id"].clone();
        id.as_str().unwrap().to_string()
    };
    let (first, second) = (job("first"), job("second"));
    let cancel = |id: &str, next: &str| {
        f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
        f.submit(spec(next, "check"), &[]); // the clean-up rides on a submit
    };
    cancel(&first, "next-1");
    assert!(stored.exists(), "the second still needs it");
    cancel(&second, "next-2");
    assert!(!stored.exists());
    assert_eq!(f.status(&first)["job"]["state"], "cancelled");
}

/// Submit `n` jobs, then run and end them in the order `order`. Returns their
/// ids by submission.
fn ended_in_order(f: &Farm, n: usize, order: &[usize], artifact: bool) -> Vec<String> {
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    let ids: Vec<String> = (0..n)
        .map(|i| {
            let mut s = spec(&format!("j{i}"), "check");
            s["outputs"] = if artifact {
                json!(["out.txt"])
            } else {
                json!([])
            };
            f.submit(s, &[])["job"]["id"].as_str().unwrap().to_string()
        })
        .collect();
    for &i in order {
        for (k, id) in ids.iter().enumerate() {
            let priority = if k == i { 100 } else { 0 };
            let _ = f.call(
                "me",
                "reorder",
                json!({"job_id": id, "priority": priority}),
                &[],
            );
        }
        let got = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
        assert_eq!(got["job"]["id"], json!(ids[i]), "{got}");
        let gen = got["generation"].as_u64().unwrap();
        if artifact {
            f.call(
                "w1",
                "upload",
                json!({"job_id": ids[i], "generation": gen, "path": "out.txt"}),
                format!("result {i}").as_bytes(),
            )
            .unwrap();
        }
        let done = json!({"job_id": ids[i], "generation": gen, "outcome": "succeeded", "exit_code": 0, "reason": "done"});
        f.call("w1", "report", done, &[]).unwrap();
        std::thread::sleep(Duration::from_millis(3)); // distinct end times
    }
    ids
}

fn kept(f: &Farm, ids: &[String]) -> Vec<usize> {
    let all = f.call("me", "queue", json!({}), &[]).unwrap().0;
    let have: Vec<&str> = all["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|j| j["job"]["id"].as_str())
        .collect();
    (0..ids.len())
        .filter(|&i| have.contains(&ids[i].as_str()))
        .collect()
}

/// ds-skq467k, 2027-01-01: a job that had waited behind a thousand others was
/// deleted in the moment it ended, because it had been submitted first.
#[test]
fn retention_deletes_the_job_that_ended_first() {
    let f = Farm::new(
        "retain-by-end",
        &[
            "--retain-terminal-jobs",
            "2",
            "--hold-uncollected-ms",
            "0",
            "--keep-ended-ms",
            "0",
        ],
    );
    let ids = ended_in_order(&f, 3, &[1, 2, 0], false);
    assert_eq!(kept(&f, &ids), [0, 2]);
}

/// Ended jobs stay past the bound until their submitter has the result.
#[test]
fn an_ended_job_waits_for_its_submitter() {
    let f = Farm::new(
        "retain-uncollected",
        &["--retain-terminal-jobs", "1", "--keep-ended-ms", "0"],
    );
    let ids = ended_in_order(&f, 3, &[0, 1, 2], true);
    assert_eq!(kept(&f, &ids), [0, 1, 2]);
    let sha = |i: usize| {
        let job = f.call("me", "status", json!({"job_id": ids[i]}), &[]);
        job.unwrap().0["job"]["artifacts"][0]["sha256"].clone()
    };
    // Reading the log is not enough while there is an artifact.
    f.call("me", "get-log", json!({"job_id": ids[1], "offset": 0}), &[])
        .unwrap();
    assert_eq!(kept(&f, &ids), [0, 1, 2]);
    let body = json!({"job_id": ids[1], "sha256": sha(1)});
    let (_, bytes) = f.call("me", "get-blob", body, &[]).unwrap();
    assert_eq!(bytes, b"result 1");
    assert_eq!(kept(&f, &ids), [0, 2]);
    assert!(!f
        .dir
        .join(format!("state/collected/{}.json", ids[1]))
        .exists());
}

/// A collected job can still be asked about for a while: with a thousand
/// uncollected ones on the server it vanished in the moment it was read.
#[test]
fn a_collected_job_stays_for_the_stated_time() {
    let f = Farm::new(
        "retain-collected",
        &["--retain-terminal-jobs", "1", "--keep-ended-ms", "4000"],
    );
    let ids = ended_in_order(&f, 2, &[0, 1], false);
    f.call("me", "get-log", json!({"job_id": ids[0], "offset": 0}), &[])
        .unwrap();
    assert!(f
        .dir
        .join(format!("state/collected/{}.json", ids[0]))
        .exists());
    assert_eq!(kept(&f, &ids), [0, 1]);
    wait_until("the stated time passes", || {
        (kept(&f, &ids) == [1]).then_some(())
    });
}

/// Nobody collects: the oldest go at three times the bound, or after the
/// stated time.
#[test]
fn uncollected_jobs_are_bounded_too() {
    let f = Farm::new("retain-held-bound", &["--retain-terminal-jobs", "1"]);
    let ids = ended_in_order(&f, 5, &[4, 3, 2, 1, 0], false);
    assert_eq!(kept(&f, &ids), [0, 1, 2]);
    let g = Farm::new(
        "retain-held-time",
        &[
            "--retain-terminal-jobs",
            "1",
            "--hold-uncollected-ms",
            "1500",
            "--keep-ended-ms",
            "0",
        ],
    );
    let ids = ended_in_order(&g, 2, &[0, 1], false);
    assert_eq!(kept(&g, &ids), [0, 1]);
    wait_until("the stated time passes", || {
        (kept(&g, &ids) == [1]).then_some(())
    });
}

/// 2027-01-01: six validations started together on one machine. One held the
/// lock of the build cache; five slept on it for up to 80 minutes, each with
/// 8 CPUs and 16 GB reserved, while other work waited for that room.
#[test]
fn a_job_does_not_start_while_its_writable_cache_is_in_use() {
    let f = Farm::new("cache-writers", &["--lease-ms", "30000"]);
    let image = format!("localhost/ci@sha256:{}", "a".repeat(64));
    let ad = |running: u64, writers: Option<u64>| {
        let mut ad = raw_ad();
        ad["ad"]["slots"] = json!(8);
        ad["ad"]["running"] = json!(running);
        ad["ad"]["cached_oci_digests"] = json!(["a".repeat(64)]);
        ad["ad"]["oci_runner"] = json!({"runtime": "podman-oci", "classes": ["ci"],
            "placements": ["foreground"], "networks": ["none"],
            "allowed_image_prefixes": ["localhost/ci@"],
            "cache_pools": {"target": "rw"}});
        if let Some(n) = writers {
            ad["ad"]["oci_runner"]["cache_max_writers"] = json!({"target": n});
        }
        ad
    };
    for w in ["w1", "w2"] {
        f.call(w, "claim", ad(0, Some(1)), &[]).unwrap(); // register
    }
    let job = |key: &str, mode: &str| {
        let mut s = spec(key, "podman-oci");
        s["oci_image"] = json!(image);
        s["caches"] = json!([{"name": "target", "mode": mode}]);
        f.submit(s, &[])["job"]["id"].clone()
    };
    let (first, second) = (job("first", "rw"), job("second", "rw"));
    let reader = job("fresh", "fresh");
    let claim = |w: &str, running: u64, writers: Option<u64>| {
        f.call(w, "claim", ad(running, writers), &[]).unwrap().0
    };
    let got = claim("w1", 0, Some(1));
    assert_eq!(got["job"]["id"], first, "{got}");
    // The second writer stays queued; a job with its own folder passes it.
    assert_eq!(claim("w1", 1, Some(1))["job"]["id"], reader);
    assert!(claim("w1", 2, Some(1))["job"].is_null());
    let why = |id: &Value| f.status(id.as_str().unwrap())["explain"].to_string();
    // Another machine has its own cache.
    assert_eq!(claim("w2", 0, Some(1))["job"]["id"], second);
    // Two places: two writers, not three.
    let (third, fourth) = (job("third", "rw"), job("fourth", "rw"));
    assert_eq!(claim("w1", 2, Some(2))["job"]["id"], third);
    assert!(claim("w1", 3, Some(2))["job"].is_null());
    assert!(why(&fourth).contains("cache in use"), "{}", why(&fourth));
    // The end of a writer lets the next one in.
    let done = json!({"job_id": first, "generation": got["generation"],
        "outcome": "succeeded", "exit_code": 0, "reason": "done"});
    f.call("w1", "report", done, &[]).unwrap();
    assert_eq!(claim("w1", 2, Some(2))["job"]["id"], fourth);
    // No stated number: no limit, as before.
    let fifth = job("fifth", "rw");
    assert_eq!(claim("w1", 3, None)["job"]["id"], fifth);
}

/// The same with a profile whose jobs share one lasting checkout, which the
/// job itself doesn't name.
#[test]
fn a_job_does_not_start_while_the_checkout_of_its_profile_is_in_use() {
    let f = Farm::new("profile-checkout", &["--lease-ms", "30000"]);
    let ad = |running: u64| {
        let mut ad = raw_ad();
        ad["ad"]["slots"] = json!(8);
        ad["ad"]["running"] = json!(running);
        let mut other = ad["ad"]["profiles"][0].clone();
        assert_eq!(other["name"], "check");
        ad["ad"]["profiles"][0]["holds"] = json!("checkout");
        let mut engine = ad["ad"]["profiles"][0].clone();
        engine["name"] = json!("engine");
        other["name"] = json!("other");
        let profiles = ad["ad"]["profiles"].as_array_mut().unwrap();
        profiles.extend([engine, other]);
        ad
    };
    for w in ["w1", "w2"] {
        f.call(w, "claim", ad(0), &[]).unwrap(); // register
    }
    let first = submit_at(&f, "first", 1, 1000);
    // Of another profile, but on the same checkout.
    let second = f.submit(spec("second", "engine"), &[])["job"].clone();
    let other = f.submit(spec("other", "other"), &[])["job"].clone();
    let claim = |w: &str, running: u64| f.call(w, "claim", ad(running), &[]).unwrap().0;
    let got = claim("w1", 0);
    assert_eq!(got["job"]["id"], first["id"], "{got}");
    let urgent = json!({"job_id": second["id"], "priority": 1000});
    f.call("me", "reorder", urgent, &[]).unwrap();
    // The second holds nothing back, however urgent, and work of another
    // kind passes it.
    assert_eq!(claim("w1", 1)["job"]["id"], other["id"]);
    assert!(claim("w1", 2)["job"].is_null());
    let third = submit_at(&f, "third", 1, 0);
    assert_eq!(claim("w2", 0)["job"]["id"], second["id"]);
    let why = f.status(third["id"].as_str().unwrap())["explain"].to_string();
    assert!(why.contains("cache in use"), "{why}");
    let done = json!({"job_id": first["id"], "generation": got["generation"],
        "outcome": "succeeded", "exit_code": 0, "reason": "done"});
    f.call("w1", "report", done, &[]).unwrap();
    assert_eq!(claim("w1", 1)["job"]["id"], third["id"]);
}

/// 2027-01-01: 1,000 of the 1,041 jobs in the queue had ended, and a client
/// across an ocean read them in 11 connections, ten seconds a time.
#[test]
fn the_active_queue_leaves_out_jobs_that_ended() {
    let f = Farm::new("active-queue", &[]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap(); // register
    let id = |v: Value| v["job"]["id"].as_str().unwrap().to_string();
    let ended = id(f.submit(spec("ended", "check"), &[]));
    f.call("me", "cancel", json!({"job_id": ended}), &[])
        .unwrap();
    let open = id(f.submit(spec("open", "check"), &[]));
    let read = |args: &[&str]| -> Vec<String> {
        let token = f.dir.join("me.token");
        std::fs::write(&token, &f.tokens["me"]).unwrap();
        std::fs::set_permissions(&token, PermissionsExt::from_mode(0o600)).unwrap();
        let token = token.to_str().unwrap();
        let reach = [
            "--server",
            &f.addr,
            "--server-key",
            &f.key,
            "--token-file",
            token,
        ];
        let out = f.cli(&[args, reach.as_slice()].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(body["workers"].as_array().unwrap().len(), 1);
        let rows = body["jobs"].as_array().unwrap();
        rows.iter().map(|r| id(r.clone())).collect()
    };
    assert_eq!(read(&["--json", "queue"]), [ended, open.clone()]);
    assert_eq!(
        read(&["--json", "queue", "--active"]),
        std::slice::from_ref(&open)
    );
    // The server itself leaves them out, so a page isn't spent on them.
    let page = f
        .call("me", "queue", json!({"active": true}), &[])
        .unwrap()
        .0;
    assert_eq!(page["jobs_total"], 1, "{page}");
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
        let bogus = json!({"schema": "farmd/wire/v4", "signature": "0".repeat(128)});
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
        let c = json!({"schema": "farmd/wire/v4", "challenge": "0".repeat(64)});
        s.write_all(format!("{c}\n").as_bytes()).unwrap();
        let mut proof = String::new();
        BufReader::new(s.try_clone().unwrap())
            .read_line(&mut proof)
            .unwrap();
        let h = json!({"schema": "farmd/wire/v4", "verb": "submit", "token": token,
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
    let r = Farm::new(
        "retain",
        &["--retain-terminal-jobs", "3", "--keep-ended-ms", "0"],
    );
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

/// A raw connection past the server proof, for withholding bytes a real
/// client would send.
fn raw_proven(addr: &str) -> (std::net::TcpStream, BufReader<std::net::TcpStream>) {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let c = json!({"schema": "farmd/wire/v4", "challenge": "0".repeat(64)});
    s.write_all(format!("{c}\n").as_bytes()).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut proof = String::new();
    r.read_line(&mut proof).unwrap();
    assert!(proof.contains("signature"), "{proof}");
    (s, r)
}

fn raw_header(s: &mut std::net::TcpStream, token: &str, verb: &str, body: &Value, blob: &[u8]) {
    let h = json!({"schema": "farmd/wire/v4", "verb": verb, "token": token,
        "body_len": body.to_string().len(), "blob_len": blob.len(),
        "blob_sha256": if blob.is_empty() { Value::Null } else { json!(farmd::sha256_hex(blob)) }});
    s.write_all(format!("{h}\n").as_bytes()).unwrap();
}

type StubHandler = Box<dyn FnMut(&str, &Value, &[u8]) -> Result<(Value, Vec<u8>), String> + Send>;

/// A hostile-but-pinned endpoint: it signs correctly (as a relay would
/// arrange) and then says whatever the handler says.
struct Stub {
    addr: String,
    key: String,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

fn stub(handler: StubHandler) -> Stub {
    use ed25519_dalek::Signer as _;
    let signing = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
    let key: String = signing
        .verifying_key()
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let records = seen.clone();
    let handler = Arc::new(Mutex::new(handler));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let (signing, records, handler) = (signing.clone(), records.clone(), handler.clone());
            std::thread::spawn(move || {
                s.set_read_timeout(Some(Duration::from_secs(10))).ok();
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let c: Value = serde_json::from_str(line.trim()).unwrap();
                let nonce: Vec<u8> = (0..32)
                    .map(|i| {
                        u8::from_str_radix(&c["challenge"].as_str().unwrap()[2 * i..2 * i + 2], 16)
                            .unwrap()
                    })
                    .collect();
                let mut msg = b"farmd/wire/v4 server-auth\n".to_vec();
                msg.extend_from_slice(&nonce);
                let sig: String = signing
                    .sign(&msg)
                    .to_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                let _ = s.write_all(
                    format!("{}\n", json!({"schema": "farmd/wire/v4", "signature": sig}))
                        .as_bytes(),
                );
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let h: Value = serde_json::from_str(line.trim()).unwrap();
                let mut body = vec![0u8; h["body_len"].as_u64().unwrap() as usize];
                r.read_exact(&mut body).unwrap();
                let mut blob = vec![0u8; h["blob_len"].as_u64().unwrap() as usize];
                r.read_exact(&mut blob).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                let verb = h["verb"].as_str().unwrap().to_string();
                records.lock().unwrap().push((verb.clone(), body.clone()));
                let result = handler.lock().unwrap()(&verb, &body, &blob);
                let (ok, error, body, blob) = match result {
                    Ok((b, b2)) => (true, Value::Null, b, b2),
                    Err(e) => (false, json!(e), json!({}), vec![]),
                };
                let body = body.to_string();
                let resp = json!({"schema": "farmd/wire/v4", "ok": ok, "error": error,
                    "body_len": body.len(), "blob_len": blob.len(),
                    "blob_sha256": if blob.is_empty() { Value::Null } else { json!(farmd::sha256_hex(&blob)) }});
                let _ = s.write_all(format!("{resp}\n{body}").as_bytes());
                let _ = s.write_all(&blob);
            });
        }
    });
    Stub { addr, key, seen }
}

fn running_job(id: &str, profile: &str) -> Value {
    json!({"schema": "farmd/job/v1", "id": id, "sequence": 1, "submitter": "me",
        "body_sha256": "0".repeat(64), "spec": spec(id, profile), "state": "running",
        "submitted_ms": 1, "updated_ms": 1,
        "attempts": [{"worker": "w1", "generation": 1, "lease_expires_ms": 9999999999999u64,
                      "started_ms": 1, "outcome": null, "reason": null}],
        "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
        "artifacts": [], "missing_outputs": [], "stale_rejections": [],
        "result_reason": null, "exit_code": null, "progress": null})
}

fn grant(job: Value) -> Value {
    json!({"job": job, "generation": 1, "lease_ms": 30000,
           "log_cap_bytes": 1048576, "artifact_cap_bytes": 1048576})
}

/// Start a worker (slots, profiles, pre-existing veto) against a stub.
fn stub_worker(
    f: &mut Farm,
    st: &Stub,
    slots: u64,
    vetoed: bool,
    profiles: Vec<(&str, Vec<String>)>,
) {
    let veto = f.dir.join("stub.veto");
    if vetoed {
        std::fs::write(&veto, "no").unwrap();
    }
    let profiles: BTreeMap<&str, Value> = profiles
        .into_iter()
        .map(|(n, a)| (n, json!({"argv": a, "classes": ["ci"]})))
        .collect();
    let cfg = json!({"state_dir": f.dir.join("stub-state"), "slots": slots, "cpus": 8,
        "memory_bytes": 8000000000u64, "disk_bytes": 20000000000u64, "labels": ["linux"],
        "veto_file": veto, "poll_ms": 50, "renew_ms": 100, "profiles": profiles});
    let path = f.dir.join("stub.json");
    std::fs::write(&path, cfg.to_string()).unwrap();
    let err = std::fs::File::create(f.dir.join("stub.err")).unwrap();
    let child = Command::new(BIN)
        .args(["worker", "--config"])
        .arg(&path)
        .args([
            "--server",
            &st.addr,
            "--server-key",
            &st.key,
            "--token-file",
        ])
        .arg(f.dir.join("w1.token"))
        .stderr(err)
        .spawn()
        .unwrap();
    f.workers.push(("stub".into(), child));
}

fn stub_verb(verb: &str, body: &Value, blob: &[u8]) -> Option<Result<(Value, Vec<u8>), String>> {
    if verb == "report-usage" {
        return Some(Err("unknown-verb: report-usage".into()));
    }
    Some(Ok(match verb {
        "renew" => (
            json!({"cancel_requested": false, "lease_expires_ms": 1}),
            vec![],
        ),
        "append-log" => (
            json!({"log_bytes": body["offset"].as_u64().unwrap_or(0) + blob.len() as u64,
                   "truncated": false}),
            vec![],
        ),
        "upload" | "report" => (json!({}), vec![]),
        // An idle worker checks for a signed self-update before its first
        // claim (auto_update defaults on), so a stub that doesn't answer
        // `releases` hands that check to the test's handler, whose
        // fall-through treats it as the first claim and spends the grant
        // the test is waiting on. Nothing published is the real server's
        // answer for an empty releases directory, and the worker moves
        // straight on to claiming.
        "releases" => (
            json!({"schema": farmd::self_update::RELEASE_SCHEMA,
                   "server_version": env!("CARGO_PKG_VERSION"), "releases": []}),
            vec![],
        ),
        _ => return None,
    }))
}

#[test]
fn relayed_claim_cannot_override_veto_slots_or_collect_id() {
    // Veto: a pinned endpoint that hands a vetoed worker a job anyway
    // gets a refusal report (no attempt consumed), and nothing spawns.
    let mut f = Farm::new("relayveto", &[]);
    let sentinel = f.dir.join("ran");
    let s = f.script(
        "run.sh",
        &format!("touch {}; printf ok > \"$2/out.txt\"", sentinel.display()),
    );
    let mut claims = 0;
    let st = stub(Box::new(move |verb, body, blob| {
        if let Some(r) = stub_verb(verb, body, blob) {
            return r;
        }
        claims += 1;
        Ok((
            if claims == 1 {
                grant(running_job("job-veto", "check"))
            } else {
                json!({"job": null, "why": "none"})
            },
            vec![],
        ))
    }));
    stub_worker(&mut f, &st, 1, true, vec![("check", argv(&s, "w1"))]);
    let report = wait_until("veto report", || {
        st.seen
            .lock()
            .unwrap()
            .iter()
            .find(|(v, _)| v == "report")
            .map(|(_, b)| b.clone())
    });
    assert_eq!(report["outcome"], "refused", "{report}");
    assert!(
        report["reason"].as_str().unwrap().contains("veto"),
        "{report}"
    );
    assert!(!sentinel.exists(), "vetoed worker spawned the profile");
    f.kill_worker("stub");

    // Slots: a second job for a one-slot worker already running one.
    let mut g = Farm::new("relayslots", &[]);
    let sentinel = g.dir.join("extra-ran");
    let long = g.script("long.sh", "sleep 3; printf ok > \"$2/out.txt\"");
    let extra = g.script(
        "extra.sh",
        &format!("touch {}; printf ok > \"$2/out.txt\"", sentinel.display()),
    );
    let mut claims = 0;
    let st = stub(Box::new(move |verb, body, blob| {
        if let Some(r) = stub_verb(verb, body, blob) {
            return r;
        }
        claims += 1;
        Ok((
            match claims {
                1 => grant(running_job("job-long", "long")),
                2 => grant(running_job("job-extra", "extra")),
                _ => json!({"job": null, "why": "none"}),
            },
            vec![],
        ))
    }));
    stub_worker(
        &mut g,
        &st,
        1,
        false,
        vec![("long", argv(&long, "w1")), ("extra", argv(&extra, "w1"))],
    );
    let report = wait_until("slots report", || {
        st.seen
            .lock()
            .unwrap()
            .iter()
            .find(|(v, b)| v == "report" && b["job_id"] == "job-extra")
            .map(|(_, b)| b.clone())
    });
    assert_eq!(report["outcome"], "refused", "{report}");
    assert!(
        report["reason"].as_str().unwrap().contains("slot"),
        "{report}"
    );
    assert!(!sentinel.exists(), "one-slot worker ran a second job");
    g.kill_worker("stub");

    // Collect: a record for another job is refused before any write, and
    // a small verb may not carry a bulk blob back.
    let st = stub(Box::new(|verb, _, _| match verb {
        "status" => Ok((json!({"job": running_job("job-other", "check")}), vec![])),
        "queue" => Ok((json!({"jobs": []}), vec![b'x'; 2 << 20])),
        _ => Ok((json!({}), vec![])),
    }));
    let out = g.dir.join("collected");
    let o = g.cli(&[
        "collect",
        "--job",
        "job-wanted",
        "--out",
        out.to_str().unwrap(),
        "--server",
        &st.addr,
        "--server-key",
        &st.key,
        "--token-file",
        g.dir.join("me.token").to_str().unwrap(),
    ]);
    assert!(
        !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("record-id-mismatch"),
        "{o:?}"
    );
    assert!(!out.exists());
    let e = farmd::request(&st.addr, &st.key, Some("t"), "queue", json!({}), &[]).unwrap_err();
    assert!(e.contains("blob-too-large"), "{e}");
}

#[test]
fn peaks_persist_only_on_a_fenced_post_spawn_report() {
    let f = Farm::new("peaks", &["--lease-ms", "30000"]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let claim = |key: &str| {
        let id = f.submit(spec(key, "check"), &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
            .as_u64()
            .unwrap();
        (id, gen)
    };
    let report = |id: &str, gen: u64, outcome: &str, peaks: Value| {
        f.call(
            "w1",
            "report",
            json!({"job_id": id, "generation": gen, "outcome": outcome,
                   "reason": "exit 0", "exit_code": 0, "peaks": peaks}),
            &[],
        )
    };
    let real = json!({"memory_bytes": 123456, "pids": 42, "cpu_usec": 789});

    // Fencing comes first, and every bad shape refuses by name at the
    // write boundary, leaving the attempt running rather than bricked.
    let (id, gen) = claim("a");
    let e = report(&id, gen + 9, "succeeded", real.clone()).unwrap_err();
    assert!(e.starts_with("stale-generation"), "{e}");
    for (peaks, name) in [
        (json!({}), "bad-peaks"),
        (json!({"pids": 1_000_001}), "bad-peaks"),
        (json!({"memory_bytes": (1u64 << 55) + 1}), "bad-peaks"),
        (json!({"cpu_usec": u64::MAX}), "bad-peaks"),
        (json!({"gpu": 1}), "malformed-report"),
    ] {
        let e = report(&id, gen, "succeeded", peaks).unwrap_err();
        assert!(e.starts_with(name), "{name}: {e}");
        let job = &f.status(&id)["job"];
        assert_eq!(job["state"], "running");
        assert!(job["attempts"][0].get("peaks").is_none(), "{job}");
    }
    report(&id, gen, "succeeded", real.clone()).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "succeeded");
    assert_eq!(job["attempts"][0]["peaks"], real, "reloaded from disk");

    // Nothing that failed to spawn carries numbers, and the report
    // still lands: a could-not-run with peaks used to fail the save as
    // a corrupt record, which the worker retries instead of accepting.
    let (id, gen) = claim("b");
    report(&id, gen, "could_not_run", real.clone()).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "queued");
    assert!(job["attempts"][0].get("peaks").is_none(), "{job}");
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    report(&id, gen, "refused", real.clone()).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "queued");
    assert!(job["attempts"][1].get("peaks").is_none(), "{job}");

    // A cancellation tombstone judges peaks on what was reported: a
    // payload that really ran keeps its numbers as it aborts...
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    report(&id, gen, "succeeded", real.clone()).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "aborted");
    assert_eq!(job["attempts"][2]["peaks"], real, "{job}");

    // ...while a cancelled refusal doesn't gain any in the conversion.
    let (id, gen) = claim("c");
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    report(&id, gen, "refused", real).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "aborted");
    assert!(job["attempts"][0].get("peaks").is_none(), "{job}");
}

#[test]
fn memory_loss_counts_terminal_jobs_and_measured_compute() {
    let f = Farm::new("memory-loss", &["--lease-ms", "30000"]);
    let submit = |key: &str| {
        f.submit(spec(key, "check"), &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let finish = |id: &str, verb: &str, outcome: &str, peaks: Value, measurements: Value| {
        let grant = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
        assert_eq!(grant["job"]["id"], id);
        f.call(
            "w1",
            verb,
            json!({"job_id": id, "generation": grant["generation"], "outcome": outcome,
                   "reason": "test completion", "peaks": peaks, "measurements": measurements}),
            &[],
        )
        .unwrap();
    };
    let oom = submit("oom");
    finish(
        &oom,
        "report-usage",
        "failed",
        json!({"memory_bytes": 1024, "cpu_usec": 3_000_000}),
        json!({"memory_failure": "gpu-oom", "peak_cpu_millicores": 500,
               "requested_vram_bytes": 2048, "peak_vram_bytes": 2304, "vram_source": "framework-allocator"}),
    );
    let success = submit("success");
    finish(
        &success,
        "report",
        "succeeded",
        json!({"cpu_usec": 9_000_000}),
        Value::Null,
    );
    let cancelled = submit("cancelled");
    f.call("me", "cancel", json!({"job_id": cancelled}), &[])
        .unwrap();
    let accounting = f.dir.join("state/accounting");
    let orphan = accounting.join("job-999999.json");
    let temp = accounting.join(".tmp-test");
    std::fs::write(&orphan, b"uncommitted").unwrap();
    std::fs::write(&temp, b"incomplete").unwrap();
    let mut queued = spec("queued-only", "check");
    queued["class"] = json!("backfill");
    f.submit(queued, &[]);
    assert!(!orphan.exists() && !temp.exists());
    assert!(accounting.join(format!("{oom}.json")).exists());
    assert!(f
        .call("me", "memory-loss", json!({"hours": 24}), &[])
        .unwrap_err()
        .starts_with("wrong-role"));

    let cli = |option, value| {
        let out = f.cli(&[
            "memory-loss",
            option,
            value,
            "--server",
            &f.addr,
            "--server-key",
            &f.key,
            "--token-file",
            f.dir.join("root.token").to_str().unwrap(),
        ]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let report = cli("--window", "7d");
    assert_eq!(report["hours"], 168);
    assert_eq!(report["groups"].as_array().unwrap().len(), 1);
    let row = &report["groups"][0];
    assert_eq!(row["terminal_jobs"], 3);
    assert_eq!(row["terminal_jobs_with_known_cause"], 3);
    assert_eq!(row["memory_limit_jobs"], 1);
    assert_eq!(row["finished_attempts"], 2);
    assert_eq!(row["attempts_with_cpu"], 2);
    assert_eq!(row["memory_limit_core_seconds"], 3.0);
    assert_eq!(row["memory_limit_measured_compute_percent"], 25.0);
    let job = cli("--job", &oom);
    assert_eq!(job["job"]["cause"], "gpu-oom");
    assert_eq!(job["job"]["requested_wall_ms"], 60_000);
    assert_eq!(job["job"]["attempts"][0]["peak_memory_bytes"], 1024);
    assert_eq!(
        job["job"]["attempts"][0]["measurements"]["peak_vram_bytes"],
        2304
    );
    assert!(f.status(&oom)["job"]["attempts"][0]
        .get("measurements")
        .is_none());
    assert!(
        cli("--job", &success)["job"]["attempts"][0]["measurements"]["peak_vram_bytes"].is_null()
    );
}

#[test]
fn gpu_profile_receipt_is_collected_after_payload_exit() {
    let mut f = Farm::new("gpu-accounting", &["--lease-ms", "30000"]);
    let script = f.script("gpu-fail.sh", r#"
printf '%s\n' '{"requested_vram_bytes":4096,"peak_vram_bytes":5000,"source":"process-sample","gpu_oom":true}' > "$2/farmd-gpu-usage.json"
exit 1
"#);
    f.worker("w1", 1, vec![("check-gpu", argv(&script, "w1"))]);
    let submitted = f.submit(spec("gpu-payload", "check-gpu"), &[]);
    let id = submitted["job"]["id"].as_str().unwrap();
    f.wait_state(id, &["failed"]);
    let receipt = f
        .call("root", "memory-loss", json!({"hours":24,"job_id":id}), &[])
        .unwrap()
        .0;
    assert_eq!(receipt["job"]["cause"], "gpu-oom");
    let usage = &receipt["job"]["attempts"][0]["measurements"];
    assert_eq!(usage["requested_vram_bytes"], 4096);
    assert_eq!(usage["peak_vram_bytes"], 5000);
}

#[test]
fn owner_pause_requeues_same_pins_without_spending_an_attempt() {
    let f = Farm::new("owner-pause-requeue", &["--lease-ms", "30000"]);
    let mut spec = spec("pause-requeue", "check");
    spec["max_attempts"] = json!(1);
    let job = f.submit(spec, &[])["job"].clone();
    let id = job["id"].as_str().unwrap();
    let first = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(first["generation"], 1);
    let body = json!({"job_id":id,"generation":1,"outcome":"evicted",
                      "reason":"owner-pause-requeued: verified payload empty",
                      "peaks":{"cpu_usec":2500000,"memory_bytes":4096}});

    let e = f.call("w1", "report", body.clone(), &[]).unwrap_err();
    assert!(e.starts_with("bad-outcome"), "{e}");
    let queued = f.call("w1", "report-usage", body, &[]).unwrap().0["job"].clone();
    assert_eq!(queued["state"], "queued");
    assert_eq!(queued["spec"], job["spec"]);
    assert!(queued["attempts"][0].get("peaks").is_none());
    let second = f.call("w1", "claim", raw_ad(), &[]).unwrap().0;
    assert_eq!(second["generation"], 2);
    assert_eq!(second["job"]["spec"], job["spec"]);
    let error = f
        .call("w1", "renew", json!({"job_id":id,"generation":1}), &[])
        .unwrap_err();
    assert!(error.starts_with("stale-generation"), "{error}");

    let usage = f
        .call("root", "memory-loss", json!({"hours":24,"job_id":id}), &[])
        .unwrap()
        .0;
    let previous = &usage["job"]["attempts"][0];
    assert_eq!(previous["cause"], "owner-pause-requeued");
    assert_eq!(previous["cpu_usec"], 2500000);
    let finished_ms = previous["finished_ms"].as_u64().unwrap();
    let loss = wait_until("report clock covers the recorded attempt", || {
        let report = f
            .call("root", "memory-loss", json!({"hours":24}), &[])
            .ok()?
            .0;
        (report["to_ms"].as_u64()? >= finished_ms).then_some(report)
    });
    let group = &loss["groups"][0];
    assert_eq!(
        group["owner_pause_requeued_core_seconds"], 2.5,
        "loss={loss}; attempt={previous}"
    );
    assert_eq!(group["memory_limit_jobs"], 0);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated delegated scope inside farm.slice"]
fn kernel_pause_freezes_a_draining_job_and_resumes_the_same_attempt() {
    let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let scope = Path::new("/sys/fs/cgroup").join(
        membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .unwrap(),
    );
    assert!(scope.parent().is_some_and(|p| p.ends_with("farm.slice")));
    let expected = std::env::var("FARMD_TEST_PAUSE_SCOPE").expect("name the disposable scope");
    assert_eq!(
        scope.file_name().and_then(|name| name.to_str()),
        Some(expected.as_str())
    );
    let mut f = Farm::new("kernel-pause", &["--lease-ms", "6000"]);
    let presence = f.dir.join("presence.json");
    let done = f.dir.join("done");
    let runner = f.script(
        "ticks.sh",
        "while [ ! -f \"$1\" ]; do echo tick >> \"$2/out.txt\"; sleep 0.05; done",
    );
    let publish = |mode: &str, kind: Option<&str>| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        farmd::atomic_write(
            &presence,
            &serde_json::to_vec(&json!({
                "schema":"farmd/presence/v1","state":"present","mode":mode,
                "pause_kind":kind,"budget_percent":if mode == "paused" { 0 } else { 50 },
                "budget_reason":"test","observed_ms":now,"source":"test"
            }))
            .unwrap(),
        )
        .unwrap();
    };
    publish("light", None);
    f.worker_full(
        "w1",
        1,
        vec![(
            "check",
            vec![
                "/bin/sh".into(),
                runner,
                done.to_string_lossy().into_owned(),
                "{work}".into(),
            ],
        )],
        &[("FARMD_SKIP_SLICE_APPLY", "1".into())],
        json!({"presence_files":[presence]}),
    );
    let job = f.submit(spec("kernel-pause", "check"), &[])["job"].clone();
    let id = job["id"].as_str().unwrap();
    let ticks = f
        .dir
        .join(format!("w1-state/attempts/{id}-g1/work/out.txt"));
    let size = || std::fs::metadata(&ticks).map_or(0, |m| m.len());
    let first = wait_until("payload writes a tick", || (size() > 0).then(size));
    publish("paused", Some("drain"));
    wait_until("drain is advertised", || {
        let queue = f.call("root", "queue", json!({}), &[]).ok()?.0;
        let ad = &queue["workers"][0]["ad"];
        (ad["vetoed"] == true && ad["budget_reason"] == "paused").then_some(())
    });
    wait_until("draining job keeps writing", || {
        (size() > first).then_some(())
    });

    publish("paused", Some("now"));
    let job_scope = scope.join(format!("owner-pause-{id}-g1"));
    wait_until("kernel freezes the owned job scope", || {
        let events = std::fs::read_to_string(job_scope.join("cgroup.events")).ok()?;
        events.lines().any(|l| l == "frozen 1").then_some(())
    });
    let frozen_size = size();
    let expiry = f.status(id)["job"]["attempts"][0]["lease_expires_ms"]
        .as_u64()
        .unwrap();
    wait_until("frozen attempt renews its lease", || {
        let status = f.status(id);
        let lease = status["job"]["attempts"][0]["lease_expires_ms"].as_u64()?;
        (lease > expiry).then_some(())
    });
    assert_eq!(size(), frozen_size);
    publish("light", None);
    wait_until("thawed job resumes writing", || {
        (size() > frozen_size).then_some(())
    });
    std::fs::write(done, b"finish").unwrap();
    let finished = f.wait_state(id, &["succeeded"]);
    assert_eq!(finished["job"]["attempts"].as_array().unwrap().len(), 1);
}

#[test]
fn timings_persist_only_through_a_fenced_bounded_report() {
    let f = Farm::new("timings", &["--lease-ms", "30000"]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let claim = |key: &str| {
        let id = f.submit(spec(key, "check"), &[])["job"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
            .as_u64()
            .unwrap();
        (id, gen)
    };
    let report = |id: &str, gen: u64, outcome: &str, timings: Value| {
        f.call(
            "w1",
            "report",
            json!({"job_id": id, "generation": gen, "outcome": outcome,
            "reason": "x", "exit_code": 0, "timings": timings}),
            &[],
        )
    };
    let real = json!({"cache":"miss","bundle_bytes":10,"fetch_ms":1,"hash_ms":2,
        "clone_ms":3,"checkout_ms":4,"verify_ms":5,"run_ms":6,"collect_ms":7,"artifact_bytes":8});
    let (id, gen) = claim("a");
    assert!(report(&id, gen + 9, "succeeded", real.clone())
        .unwrap_err()
        .starts_with("stale-generation"));
    for bad in [
        json!({"cache":"invented","bundle_bytes":0,"fetch_ms":0,"hash_ms":0,"clone_ms":0,"checkout_ms":0,"verify_ms":0}),
        json!({"cache":"miss","bundle_bytes":0,"fetch_ms":(1u64<<40)+1,"hash_ms":0,"clone_ms":0,"checkout_ms":0,"verify_ms":0}),
        json!({"cache":"miss","bundle_bytes":0,"fetch_ms":0,"hash_ms":0,"clone_ms":0,"checkout_ms":0,"verify_ms":0,"collect_ms":1}),
    ] {
        assert!(report(&id, gen, "succeeded", bad)
            .unwrap_err()
            .starts_with("bad-timings"));
        assert_eq!(f.status(&id)["job"]["state"], "running");
    }
    report(&id, gen, "succeeded", real.clone()).unwrap();
    assert_eq!(f.status(&id)["job"]["attempts"][0]["timings"], real);
    let (id, gen) = claim("b");
    let setup = json!({"cache":"hit","bundle_bytes":10,"fetch_ms":0,"hash_ms":1,"clone_ms":2,"checkout_ms":3,"verify_ms":4});
    assert!(report(&id, gen, "could_not_run", real.clone())
        .unwrap_err()
        .starts_with("bad-timings"));
    report(&id, gen, "could_not_run", setup.clone()).unwrap();
    assert_eq!(f.status(&id)["job"]["attempts"][0]["timings"], setup);
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    f.call("me", "cancel", json!({"job_id": id}), &[]).unwrap();
    report(&id, gen, "refused", real).unwrap();
    let job = &f.status(&id)["job"];
    assert_eq!(job["state"], "aborted");
    assert!(job["attempts"][1].get("timings").is_none(), "{job}");
}

#[test]
fn own_writes_stay_valid_and_quota_covers_logs_gc_and_temps() {
    let f = Farm::new("ownwrites", &["--lease-ms", "30000"]);
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    // Every field the loader rejects is refused at the write boundary;
    // none of them bricks the farm for the next verb.
    let e = f
        .call(
            "w1",
            "renew",
            json!({"job_id": id, "generation": gen, "progress": "a\u{1}b"}),
            &[],
        )
        .unwrap_err();
    assert!(e.starts_with("bad-progress"), "{e}");
    for (body, name) in [
        (
            json!({"job_id": id, "generation": gen, "outcome": "succeeded",
                   "reason": "ok", "exit_code": 99999}),
            "bad-exit-code",
        ),
        (
            json!({"job_id": id, "generation": gen, "outcome": "succeeded",
                   "reason": "x\u{1b}[31my"}),
            "bad-reason",
        ),
        (
            json!({"job_id": id, "generation": gen, "outcome": "succeeded",
                   "reason": "ok", "missing_outputs": ["out.txt", "out.txt"]}),
            "bad-report",
        ),
    ] {
        let e = f.call("w1", "report", body, &[]).unwrap_err();
        assert!(e.starts_with(name), "{name}: {e}");
        assert_eq!(f.status(&id)["job"]["state"], "running", "farm bricked");
    }
    f.call(
        "w1",
        "report",
        json!({"job_id": id, "generation": gen, "outcome": "succeeded",
               "reason": "exit 0", "exit_code": 0}),
        &[],
    )
    .unwrap();
    assert_eq!(f.status(&id)["job"]["state"], "succeeded");

    // Logs count against the state quota; GC (orphans and crash temps)
    // runs before the quota decision, not after it.
    let g = Farm::new(
        "logquota",
        &["--lease-ms", "30000", "--max-state-bytes", "2000"],
    );
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = g.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = g.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    let e = g
        .call(
            "w1",
            "append-log",
            json!({"job_id": id, "generation": gen, "offset": 0}),
            &vec![b'x'; 50_000],
        )
        .unwrap_err();
    assert!(e.starts_with("quota:"), "{e}");
    g.call(
        "w1",
        "append-log",
        json!({"job_id": id, "generation": gen, "offset": 0}),
        &[b'x'; 100],
    )
    .unwrap();
    let orphan = g.dir.join(format!("state/blobs/{}", "a".repeat(64)));
    let temps = [
        g.dir.join("state/blobs/.tmp-crash"),
        g.dir.join("state/logs/.tmp-crash"),
    ];
    std::fs::write(&orphan, vec![b'o'; 10_000]).unwrap();
    for t in &temps {
        std::fs::write(t, vec![b't'; 10_000]).unwrap();
    }
    g.call(
        "w1",
        "upload",
        json!({"job_id": id, "generation": gen, "path": "out.txt"}),
        &vec![b'y'; 500],
    )
    .unwrap();
    assert!(!orphan.exists() && temps.iter().all(|t| !t.exists()));

    // A reclaim clears artifacts; their blobs must not wedge the quota.
    let h = Farm::new(
        "reclaimquota",
        &["--lease-ms", "400", "--max-state-bytes", "1000"],
    );
    h.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = h.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = h.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    h.call(
        "w1",
        "upload",
        json!({"job_id": id, "generation": gen, "path": "out.txt"}),
        &vec![b'a'; 800],
    )
    .unwrap();
    h.wait_state(&id, &["queued"]);
    let gen = h.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    h.call(
        "w1",
        "upload",
        json!({"job_id": id, "generation": gen, "path": "out.txt"}),
        &vec![b'b'; 800],
    )
    .unwrap();
}

#[test]
fn drain_and_preauth_drips_cannot_hold_the_farm() {
    let f = Farm::new("drips", &["--connection-deadline-ms", "10000"]);
    // Post-response drain: dripping a byte per inactivity window after a
    // refusal still gets the socket closed on the overall deadline.
    let mut s = std::net::TcpStream::connect(&f.addr).unwrap();
    s.write_all(b"nope\n").unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("malformed-challenge"), "{line}");
    let mut body = [0u8; 2];
    r.read_exact(&mut body).unwrap();
    // The write side is already half-closed, so EOF proves nothing:
    // the slot is free only when the socket itself refuses more drips.
    let stop = Arc::new(AtomicBool::new(false));
    let (mut drip, flag) = (s.try_clone().unwrap(), stop.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    let dripper = std::thread::spawn(move || {
        let start = Instant::now();
        while !flag.load(Ordering::SeqCst) {
            if drip.write_all(b"x").is_err() {
                let _ = tx.send(start.elapsed());
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let closed = rx.recv_timeout(Duration::from_secs(3));
    stop.store(true, Ordering::SeqCst);
    dripper.join().unwrap();
    assert!(
        closed.is_ok_and(|d| d < Duration::from_secs(3)),
        "drain held the slot past 3s of dripping"
    );
    // Forty unauthenticated partial challenges (past the old 32-slot
    // pool) leave a legitimate client its own way in.
    let mut drips = Vec::new();
    for _ in 0..40 {
        let mut s = std::net::TcpStream::connect(&f.addr).unwrap();
        s.write_all(b"{").unwrap();
        drips.push(s);
    }
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    f.call("me", "queue", json!({}), &[]).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "pre-auth drips wedged the farm for {:?}",
        start.elapsed()
    );
    drop(drips);
    // Thirty-two authenticated small connections withholding their
    // bodies fill that pool, not the lease pool a renewal needs.
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    let mut held = Vec::new();
    for _ in 0..32 {
        let (mut s, _r) = raw_proven(&f.addr);
        raw_header(&mut s, &f.tokens["me"], "queue", &json!({}), &[]);
        held.push(s);
    }
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    f.call("w1", "renew", json!({"job_id": id, "generation": gen}), &[])
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "renewal queued behind small verbs"
    );
    drop(held);
}

#[test]
fn downloads_take_bulk_permits_and_revocation_reaches_the_transaction() {
    let f = Farm::new(
        "bulkdl",
        &["--lease-ms", "30000", "--connection-deadline-ms", "10000"],
    );
    let mut s = spec("j", "check");
    s["input"] = json!({"kind": "git-bundle", "commit": "0".repeat(40), "tree": "0".repeat(40)});
    let job = f.submit(s, &vec![b'b'; 1000])["job"].clone();
    let (id, sha) = (
        job["id"].as_str().unwrap().to_string(),
        job["spec"]["input"]["blob_sha256"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    // Two get-blob connections withholding their bodies hold both bulk
    // permits; a third download queues, a small verb does not.
    let body = json!({"job_id": id, "sha256": sha});
    let mut held = Vec::new();
    for _ in 0..2 {
        let (mut s, _r) = raw_proven(&f.addr);
        raw_header(&mut s, &f.tokens["me"], "get-blob", &body, &[]);
        held.push(s);
    }
    std::thread::sleep(Duration::from_millis(300));
    let (tx, rx) = std::sync::mpsc::channel();
    let (addr, key, token, b) = (
        f.addr.clone(),
        f.key.clone(),
        f.tokens["me"].clone(),
        body.clone(),
    );
    std::thread::spawn(move || {
        let _ = tx.send(farmd::request(
            &addr,
            &key,
            Some(&token),
            "get-blob",
            b,
            &[],
        ));
    });
    let start = Instant::now();
    f.call("me", "queue", json!({}), &[]).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "small verb queued"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(700)).is_err(),
        "third download ran beside two bulk permits"
    );
    drop(held.pop());
    let got = rx
        .recv_timeout(Duration::from_secs(8))
        .expect("download after a permit freed")
        .unwrap();
    assert_eq!(got.1.len(), 1000);
    drop(held);

    // A token revoked while the blob is still arriving does not transact.
    let blob = vec![b'z'; 100_000];
    let mut s2 = spec("revoked", "check");
    s2["input"] = json!({"kind": "git-bundle", "commit": "0".repeat(40), "tree": "0".repeat(40)});
    let (mut s, mut r) = raw_proven(&f.addr);
    raw_header(&mut s, &f.tokens["me"], "submit", &s2, &blob);
    s.write_all(s2.to_string().as_bytes()).unwrap();
    s.write_all(&blob[..1000]).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    std::fs::remove_file(f.dir.join("state/tokens/me.json")).unwrap();
    s.write_all(&blob[1000..]).unwrap();
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    assert!(line.contains("bad-token"), "{line}");
}

#[test]
fn bulk_bytes_move_outside_the_transaction_lock() {
    let f = Farm::new("bulklock", &["--connection-deadline-ms", "10000"]);
    // With the transaction lock held by someone else, a bundle is still
    // received and staged whole; only the short publish waits.
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(f.dir.join("state/transaction.lock"))
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let (addr, key, token) = (f.addr.clone(), f.key.clone(), f.tokens["me"].clone());
    std::thread::spawn(move || {
        let mut s = spec("big", "check");
        s["input"] =
            json!({"kind": "git-bundle", "commit": "0".repeat(40), "tree": "0".repeat(40)});
        let _ = tx.send(farmd::request(
            &addr,
            &key,
            Some(&token),
            "submit",
            s,
            &vec![b'b'; 4 << 20],
        ));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let staged = loop {
        let n = std::fs::read_dir(f.dir.join("state/staging"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .max()
            .unwrap_or(0);
        if n >= 4 << 20 || Instant::now() > deadline {
            break n;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    let job = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("submit after unlock")
        .unwrap()
        .0["job"]
        .clone();
    assert_eq!(staged, 4 << 20, "bundle not staged outside the lock");

    // A download opens its blob under the lock but reads after it: a
    // FIFO reader stuck in the read holds no lock, and unlinking the
    // path (reclaim/GC) cannot lose the authorised bytes.
    let sha = job["spec"]["input"]["blob_sha256"]
        .as_str()
        .unwrap()
        .to_string();
    let id = job["id"].as_str().unwrap().to_string();
    let path = f.dir.join(format!("state/blobs/{sha}"));
    std::fs::remove_file(&path).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap()
        .success());
    let (opened_tx, opened_rx) = std::sync::mpsc::channel();
    let (go_tx, go_rx) = std::sync::mpsc::channel();
    let fifo = path.clone();
    std::thread::spawn(move || {
        // Blocks until the server opens the reader under the lock.
        let mut w = std::fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        let _ = opened_tx.send(());
        let _ = go_rx.recv();
        let _ = w.write_all(b"fifo-bytes");
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let (addr, key, token) = (f.addr.clone(), f.key.clone(), f.tokens["me"].clone());
    std::thread::spawn(move || {
        let _ = tx.send(farmd::request(
            &addr,
            &key,
            Some(&token),
            "get-blob",
            json!({"job_id": id, "sha256": sha}),
            &[],
        ));
    });
    opened_rx
        .recv_timeout(Duration::from_secs(8))
        .expect("server opened the blob");
    let start = Instant::now();
    let queued = f.call("me", "queue", json!({}), &[]);
    let elapsed = start.elapsed();
    std::fs::remove_file(&path).unwrap();
    let _ = go_tx.send(());
    let got = rx.recv_timeout(Duration::from_secs(10)).expect("download");
    assert!(
        queued.is_ok() && elapsed < Duration::from_secs(3),
        "download held the lock: {queued:?} after {elapsed:?}"
    );
    assert_eq!(got.unwrap().1, b"fifo-bytes");
}

#[test]
fn queue_pages_are_byte_bounded_cursors() {
    // Cursor, not offset: a record pruned between pages skips nothing.
    let f = Farm::new("cursor", &[]);
    let mut ids = Vec::new();
    for i in 0..3 {
        ids.push(
            f.submit(spec(&format!("j{i}"), "check"), &[])["job"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let page = f
        .call(
            "me",
            "queue",
            json!({"limit": 2, "after_sequence": 0, "after_worker": ""}),
            &[],
        )
        .unwrap()
        .0;
    assert_eq!(page["jobs"].as_array().unwrap().len(), 2, "{page}");
    let next = page["next_after_sequence"].as_u64().expect("cursor");
    std::fs::remove_file(f.dir.join(format!("state/jobs/{}.json", ids[0]))).unwrap();
    let page = f
        .call(
            "me",
            "queue",
            json!({"limit": 2, "after_sequence": next, "after_worker": ""}),
            &[],
        )
        .unwrap()
        .0;
    let got: Vec<&str> = page["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["job"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(got, vec![ids[2].as_str()], "{page}");

    // Bytes, not just count: maximal valid records (escaped quotes
    // everywhere a bound allows) whose hundredth page would pass the
    // client response cap still list whole through the CLI.
    let g = Farm::new("bigpages", &[]);
    let q = |n: usize| "\"".repeat(n);
    let outputs: Vec<String> = (0..64)
        .map(|i| format!("{}/{}/{}-{i:02}", q(200), q(200), q(100)))
        .collect();
    for n in 1..=64u64 {
        let job = json!({"schema": "farmd/job/v1", "id": format!("job-{n:06}"),
            "sequence": n, "submitter": "me", "body_sha256": "0".repeat(64),
            "spec": {"idempotency_key": format!("k{n}"), "label": q(256), "class": "ci",
                "profile": "check", "input": {"kind": "none"},
                "resources": {"cpus": 1, "memory_bytes": 0, "disk_bytes": 0, "exclusive": false},
                "requirements": (0..32).map(|i| format!("{}-{i}", q(120))).collect::<Vec<_>>(),
                "timeout_secs": 60, "max_attempts": 20, "outputs": outputs},
            "state": "queued", "submitted_ms": 1, "updated_ms": 1,
            "attempts": (1..=20).map(|i| json!({"worker": "w1", "generation": i,
                "lease_expires_ms": 1, "started_ms": 1, "outcome": "could_not_run",
                "reason": q(4096)})).collect::<Vec<_>>(),
            "cancel_requested": false, "log_bytes": 0, "log_truncated": false,
            "artifacts": outputs.iter().map(|p| json!({"path": p,
                "sha256": "0".repeat(64), "bytes": 0})).collect::<Vec<_>>(),
            "missing_outputs": outputs,
            "stale_rejections": vec![q(1024); 100],
            "result_reason": q(4096), "exit_code": null, "progress": q(512)});
        std::fs::write(
            g.dir.join(format!("state/jobs/job-{n:06}.json")),
            job.to_string(),
        )
        .unwrap();
    }
    let out = g.cli(&[
        "queue",
        "--server",
        &g.addr,
        "--server-key",
        &g.key,
        "--token-file",
        g.dir.join("me.token").to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let all: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(all["jobs"].as_array().unwrap().len(), 64);
}

#[test]
fn setsid_log_flooder_cannot_hold_the_slot() {
    let mut f = Farm::new(
        "setsid",
        &["--lease-ms", "5000", "--log-cap-bytes", "65536"],
    );
    let pid_file = f.dir.join("flood.pid");
    let s = f.script(
        "flood.sh",
        &format!(
            "setsid dd if=/dev/zero bs=65536 status=none & echo $! > {}; \
             printf ok > \"$2/out.txt\"",
            pid_file.display()
        ),
    );
    let quick = f.script("quick.sh", QUICK);
    f.worker(
        "w1",
        1,
        vec![("flood", argv(&s, "w1")), ("check", argv(&quick, "w1"))],
    );
    f.wait_workers(1);
    let id = f.submit(spec("j", "flood"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Bounded log-drain shutdown, not cgroup custody: the setsid writer
    // itself survives (the test kills it), but neither collection nor
    // the slot waits for it.
    let deadline = Instant::now() + Duration::from_secs(12);
    let done = loop {
        let s = f.status(&id);
        if s["job"]["state"] != "running" && s["job"]["state"] != "queued" {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if let Ok(pid) = std::fs::read_to_string(&pid_file) {
        if let Ok(pid) = pid.trim().parse::<i32>() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    let done = done.expect("setsid flooder held collection past 12s");
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    let id = f.submit(spec("next", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        f.wait_state(&id, &["succeeded"])["job"]["state"],
        "succeeded"
    );
}

#[test]
fn client_overall_deadline_report_retry_log_failure_and_retention() {
    // A squatter dripping the proof a byte per inactivity window is cut
    // off by the caller's overall deadline, not a per-read timeout.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(s.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        while s.write_all(b"x").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let f = Farm::new("clientdl", &[]);
    let start = Instant::now();
    let e = farmd::request_with_deadline(
        &addr,
        &f.key,
        Some("t"),
        "renew",
        json!({}),
        &[],
        Duration::from_millis(500),
    )
    .unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(3) && e.contains("deadline"),
        "{e} after {:?}",
        start.elapsed()
    );
    drop(f);

    // One transient report refusal is retried, not lost to lease expiry.
    let mut g = Farm::new("reportretry", &[]);
    let s = g.script("q.sh", QUICK);
    let (mut claims, mut reports) = (0, 0);
    let st = stub(Box::new(move |verb, body, blob| {
        if verb == "report" {
            reports += 1;
            return if reports == 1 {
                Err("busy: try again".into())
            } else {
                Ok((json!({}), vec![]))
            };
        }
        if let Some(r) = stub_verb(verb, body, blob) {
            return r;
        }
        claims += 1;
        Ok((
            if claims == 1 {
                grant(running_job("job-retry", "check"))
            } else {
                json!({"job": null, "why": "none"})
            },
            vec![],
        ))
    }));
    stub_worker(&mut g, &st, 1, false, vec![("check", argv(&s, "w1"))]);
    wait_until("report retried", || {
        (st.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| v == "report")
            .count()
            >= 2)
            .then_some(())
    });
    g.kill_worker("stub");
    let seen = st.seen.lock().unwrap();
    assert!(seen.iter().any(|(verb, _)| verb == "report-usage"));
    assert!(seen
        .iter()
        .filter(|(verb, _)| verb == "report")
        .all(|(_, body)| body.get("measurements").is_none()));
    drop(seen);

    // A quota-refused final log is a failure naming the push, never a
    // success with a silently incomplete log; old attempt directories
    // are pruned at worker start.
    let mut h = Farm::new(
        "logfail",
        &["--lease-ms", "5000", "--max-state-bytes", "10"],
    );
    let attempts = h.dir.join("w1-state/attempts");
    std::fs::create_dir_all(&attempts).unwrap();
    std::fs::set_permissions(
        h.dir.join("w1-state"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    for i in 0..25 {
        std::fs::create_dir_all(attempts.join(format!("old-{i}"))).unwrap();
    }
    let s = h.script(
        "q.sh",
        "echo a-log-line-longer-than-the-quota; printf ok > \"$2/out.txt\"",
    );
    h.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    h.wait_workers(1);
    assert!(std::fs::read_dir(&attempts).unwrap().count() <= 20);
    let id = h.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = h.wait_state(&id, &["failed", "succeeded"]);
    assert_eq!(done["job"]["state"], "failed", "{done}");
    assert!(
        done["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("final log push failed"),
        "{done}"
    );
}

#[test]
fn duplicate_claim_and_refusals_touch_no_live_attempt_and_back_off() {
    // A relayed endpoint returns the running job again, then a job that
    // only fits if the duplicate erased the live accounting.
    let mut f = Farm::new("dupclaim", &[]);
    let sentinel = f.dir.join("extra-ran");
    let marker = f.dir.join("stub-state/attempts/job-a-g1/work/started");
    // Held by a release file that is never written (the worker is
    // killed below), not a sleep: job-a is live however long a loaded
    // machine takes to get from its marker to the later claims.
    let release = f.dir.join("release-a");
    let long = f.script(
        "long.sh",
        &format!(
            "echo started > \"$2/started\"; \
             while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf ok > \"$2/out.txt\"",
            release.display()
        ),
    );
    let extra = f.script(
        "extra.sh",
        &format!("touch {}; printf ok > \"$2/out.txt\"", sentinel.display()),
    );
    let (mut stage, seen_marker) = (0, marker.clone());
    let st = stub(Box::new(move |verb, body, blob| {
        if let Some(r) = stub_verb(verb, body, blob) {
            return r;
        }
        let big = |id: &str, profile: &str| {
            let mut j = running_job(id, profile);
            j["spec"]["resources"]["cpus"] = json!(5);
            // The test's hang backstop, not the job wall clock, bounds
            // this: a slow machine must not time job-a out mid-verdict.
            j["spec"]["timeout_secs"] = json!(3600);
            grant(j)
        };
        // Never wait in the handler: `stub` serialises it under one
        // lock, and job-a cannot spawn (so its marker cannot appear)
        // until its pre-spawn lease renewal gets that same lock.
        // Blocking a claim on the marker therefore deadlocked until
        // the claim and renewal deadlines raced, and the loser could
        // end job-a before job-b was admitted. Answer "none" and let
        // the worker's next poll re-check the marker instead. The
        // claim loop is sequential, so job-b is only granted on a
        // claim made after the duplicate was handled.
        Ok((
            match stage {
                0 => {
                    stage = 1;
                    big("job-a", "long")
                }
                1 if !seen_marker.exists() => json!({"job": null, "why": "none"}),
                1 => {
                    stage = 2;
                    big("job-a", "long")
                }
                2 => {
                    stage = 3;
                    big("job-b", "extra")
                }
                _ => json!({"job": null, "why": "none"}),
            },
            vec![],
        ))
    }));
    stub_worker(
        &mut f,
        &st,
        2,
        false,
        vec![("long", argv(&long, "w1")), ("extra", argv(&extra, "w1"))],
    );
    let report = wait_until("resources refusal", || {
        st.seen
            .lock()
            .unwrap()
            .iter()
            .find(|(v, b)| v == "report" && b["job_id"] == "job-b")
            .map(|(_, b)| b.clone())
    });
    assert_eq!(report["outcome"], "refused", "{report}");
    assert!(
        report["reason"].as_str().unwrap().contains("resources"),
        "{report}"
    );
    assert!(marker.exists(), "duplicate claim deleted the live attempt");
    assert!(
        !st.seen
            .lock()
            .unwrap()
            .iter()
            .any(|(v, b)| v == "report" && b["job_id"] == "job-a"),
        "duplicate claim reported against the live attempt"
    );
    assert!(!sentinel.exists(), "job past free capacity ran");
    assert!(
        !f.dir.join("stub-state/attempts/job-b-g1").exists(),
        "refusal created an attempt directory"
    );
    f.kill_worker("stub");

    // A vetoed worker granted a job on every poll: synchronous refusals
    // with no lease, log, or directory, at most one per poll interval.
    let mut g = Farm::new("refusalrate", &[]);
    let sentinel = g.dir.join("ran");
    let script = g.script(
        "run.sh",
        &format!("touch {}; printf ok > \"$2/out.txt\"", sentinel.display()),
    );
    let st = stub(Box::new(move |verb, body, blob| {
        if let Some(r) = stub_verb(verb, body, blob) {
            return r;
        }
        Ok((grant(running_job("job-veto", "check")), vec![]))
    }));
    stub_worker(&mut g, &st, 1, true, vec![("check", argv(&script, "w1"))]);
    wait_until("two refusals", || {
        (st.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| v == "report")
            .count()
            >= 2)
            .then_some(())
    });
    let count = |verb: &str| {
        st.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| v == verb)
            .count()
    };
    let before = count("claim");
    std::thread::sleep(Duration::from_millis(550));
    let delta = count("claim") - before;
    assert!(
        delta <= 16,
        "{delta} claims in 550ms at a 50ms poll: no backpressure"
    );
    assert_eq!(
        count("renew") + count("append-log"),
        0,
        "refusal started a lease or log"
    );
    assert!(!g.dir.join("stub-state/attempts/job-veto-g1").exists());
    assert!(!sentinel.exists());
    g.kill_worker("stub");
}

#[test]
fn authenticated_waiters_bounded_and_lease_verbs_are_lease_sized() {
    let f = Farm::new(
        "waiters",
        &["--lease-ms", "30000", "--connection-deadline-ms", "10000"],
    );
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    // Both bulk holders (withholding bodies) and all six waiters.
    let body = json!({"job_id": id, "sha256": "0".repeat(64)});
    let mut held = Vec::new();
    for _ in 0..8 {
        let (mut s, _r) = raw_proven(&f.addr);
        raw_header(&mut s, &f.tokens["me"], "get-blob", &body, &[]);
        held.push(s);
    }
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    let e = f.call("me", "get-blob", body.clone(), &[]).unwrap_err();
    assert!(
        e.starts_with("busy:") && start.elapsed() < Duration::from_secs(3),
        "ninth bulk connection parked instead of shed: {e} after {:?}",
        start.elapsed()
    );
    let start = Instant::now();
    f.call("w1", "renew", json!({"job_id": id, "generation": gen}), &[])
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "renewal queued behind bulk"
    );
    drop(held);

    // Claim pool/body/lock waits share a lease-sized slice, not the
    // connection bound: with the transaction lock held, a claim refuses
    // promptly and claims nothing after the client has given up.
    let g = Farm::new(
        "claimdl",
        &["--lease-ms", "600", "--connection-deadline-ms", "10000"],
    );
    g.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = g.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(g.dir.join("state/transaction.lock"))
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let start = Instant::now();
    let e = g.call("w1", "claim", raw_ad(), &[]).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    assert!(
        elapsed < Duration::from_secs(5) && (e.contains("timeout") || e.starts_with("busy:")),
        "{e} after {elapsed:?}"
    );
    assert_eq!(
        g.status(&id)["job"]["state"],
        "queued",
        "claimed after disconnect"
    );
}

#[test]
fn crash_left_logs_reconciled_and_queue_cursor_must_progress() {
    let f = Farm::new(
        "loggc",
        &["--lease-ms", "30000", "--max-state-bytes", "2000"],
    );
    f.call("w1", "claim", raw_ad(), &[]).unwrap();
    let id = f.submit(spec("j", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let gen = f.call("w1", "claim", raw_ad(), &[]).unwrap().0["generation"]
        .as_u64()
        .unwrap();
    // Crash after a 1000-byte log fsync but before its record save, plus
    // a retention-crash log whose record is already gone.
    std::fs::write(f.dir.join(format!("state/logs/{id}.log")), vec![b'x'; 1000]).unwrap();
    let ghost = f.dir.join("state/logs/job-ghost.log");
    std::fs::write(&ghost, vec![b'g'; 1500]).unwrap();
    let done = f
        .call(
            "w1",
            "append-log",
            json!({"job_id": id, "generation": gen, "offset": 0}),
            &vec![b'y'; 2000],
        )
        .unwrap()
        .0;
    assert_eq!(done["log_bytes"], 2000, "exact retry refused: {done}");
    assert!(!ghost.exists(), "unreferenced log kept its quota");

    // A relayed endpoint repeating a worker page is refused, not looped.
    let st = stub(Box::new(|verb, _, _| match verb {
        "queue" => Ok((
            json!({"jobs": [], "workers": [{"id": "w1"}],
                   "next_after_sequence": null, "next_after_worker": "w1"}),
            vec![],
        )),
        _ => Ok((json!({}), vec![])),
    }));
    let o = f.cli(&[
        "queue",
        "--server",
        &st.addr,
        "--server-key",
        &st.key,
        "--token-file",
        f.dir.join("me.token").to_str().unwrap(),
    ]);
    assert!(
        !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("no progress"),
        "{o:?}"
    );
}

/// A process is live when `/proc` has it in a state that is not a
/// zombie: `kill(pid, 0)` finds a zombie too.
fn live_pid(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|t| t.rsplit_once(") ").map(|(_, r)| r.to_string()))
        .is_some_and(|r| !r.starts_with(['Z', 'X', 'x']))
}

#[test]
fn killed_worker_orphan_is_reaped_by_the_successor_before_the_retry() {
    let mut f = Farm::new("hostorphan", &["--lease-ms", "600"]);
    let d = f.dir.display().to_string();
    // Any payload whose argv[0] forks: the shell leader dies with the
    // worker, the sleeper it forked has no parent-death signal (fork
    // clears it) and never left the group. The retry says in its
    // output whether that sleeper was still there when it ran.
    let script = f.script(
        "fork.sh",
        &format!(
            "if [ -e {d}/ran ]; then pid=$(cat {d}/orphan.pid); \
             if [ -r /proc/$pid/stat ] && [ \"$(cut -d' ' -f3 /proc/$pid/stat)\" != Z ]; \
             then echo alive > \"$2/out.txt\"; else echo dead > \"$2/out.txt\"; fi; \
             else touch {d}/ran; sleep 90 & echo $! > {d}/orphan.pid; wait; fi"
        ),
    );
    let stale = "a".repeat(32);
    let veto = f.worker_env(
        "w1",
        1,
        vec![("check", argv(&script, "w1"))],
        &[("FARMD_HOST_CUSTODY", stale.clone())],
    );
    f.wait_workers(1);
    let id = f.submit(spec("o1", "check"), &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let orphan = wait_until("orphan pid", || {
        std::fs::read_to_string(f.dir.join("orphan.pid"))
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    });
    let generation = f.status(&id)["job"]["attempts"][0]["generation"]
        .as_u64()
        .unwrap();
    let record_path = f.dir.join(format!(
        "w1-state/attempts/{id}-g{generation}/host-group.json"
    ));
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(&record_path).unwrap()).unwrap();
    assert_eq!(record["version"], 1, "{record}");
    let (leader, token) = (
        record["pgid"].as_i64().unwrap().to_string(),
        record["token"].as_str().unwrap().to_string(),
    );
    assert_eq!(token.len(), 32);
    assert_ne!(token, stale, "an inherited token is overwritten");
    assert!(record["leader_start_ticks"].as_u64().is_some(), "{record}");
    assert!(!record["boot_id"].as_str().unwrap().is_empty(), "{record}");
    let environ = std::fs::read(format!("/proc/{orphan}/environ")).unwrap();
    assert!(
        environ
            .split(|b| *b == 0)
            .any(|e| e == format!("FARMD_HOST_CUSTODY={token}").as_bytes()),
        "the forked member carries the token"
    );
    for pid in [&leader, &orphan] {
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap();
        assert!(
            !String::from_utf8_lossy(&cmdline).contains(&token),
            "the token is in no argv"
        );
    }

    f.kill_worker("w1"); // SIGKILL: no cleanup of its own runs
    wait_until("leader dead", || (!live_pid(&leader)).then_some(()));
    assert!(live_pid(&orphan), "the bug: the tree outlives the worker");
    assert!(record_path.exists(), "the record is what is left");

    // Vetoed, so the successor can claim nothing: what it does to the
    // orphan happens at startup, before any retry exists.
    std::fs::write(&veto, "").unwrap();
    f.worker("w1", 1, vec![("check", argv(&script, "w1"))]);
    wait_until("successor reaps the orphan", || {
        (!live_pid(&orphan) && !record_path.exists()).then_some(())
    });
    assert_eq!(
        f.status(&id)["job"]["attempts"].as_array().unwrap().len(),
        1,
        "reaped before the retry was claimed"
    );
    std::fs::remove_file(&veto).unwrap();
    let done = f.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
    assert_eq!(done["job"]["attempts"].as_array().unwrap().len(), 2);
    let (_, out) = f
        .call(
            "me",
            "get-blob",
            json!({"job_id": id, "sha256": done["job"]["artifacts"][0]["sha256"]}),
            &[],
        )
        .unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "dead\n");
    // Normal completion leaves no record either.
    let left: Vec<_> = std::fs::read_dir(f.dir.join("w1-state/attempts"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().join("host-group.json").exists())
        .collect();
    assert!(left.is_empty(), "a finished attempt kept its record");
}

#[test]
fn exec_custody_refuses_a_cgroup_and_a_record_it_cannot_write() {
    let f = Farm::new("custodyexec", &[]);
    let marker = f.dir.join("ran");
    let payload = format!("touch {}", marker.display());
    let run = |args: Vec<String>| {
        Command::new(BIN)
            .args(&args)
            .args(["--", "/bin/sh", "-c", &payload])
            .process_group(0)
            .output()
            .unwrap()
    };
    // No host record beside a cgroup, host or governed-container
    // runtime (whose second custody is the container record) alike.
    for runtime in [vec![], vec!["--runtime".to_string()]] {
        let mut args = vec![
            "__exec".into(),
            "--network".into(),
            "host".into(),
            "--cgroup".into(),
            "/sys/fs/cgroup/nope".into(),
        ];
        args.extend(runtime);
        args.extend([
            "--custody".into(),
            f.dir.join("host-group.json").display().to_string(),
        ]);
        let o = run(args);
        assert!(!o.status.success(), "{o:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("--custody with a job cgroup"),
            "{o:?}"
        );
        assert!(!f.dir.join("host-group.json").exists(), "{o:?}");
    }
    // A record that cannot be written means the payload never runs:
    // no unrecorded payload can exist.
    std::fs::write(f.dir.join("blocker"), "").unwrap();
    let o = run(vec![
        "__exec".into(),
        "--network".into(),
        "host".into(),
        "--custody".into(),
        f.dir.join("blocker/host-group.json").display().to_string(),
    ]);
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("host-custody-unproven"),
        "{o:?}"
    );
    assert!(!marker.exists(), "a refused trampoline ran the payload");
}

/// Detail logs are declared outputs (#3112 farmd-executor-idmap): a
/// failed job still returns them, and compression is what keeps a log
/// bigger than the whole artifact cap from being dropped as
/// `artifact-cap` the way an oversized plain build log was.
#[test]
fn failed_job_returns_declared_compressed_detail_logs() {
    let mut f = Farm::new("detail-logs", &["--artifact-cap-bytes", "4096"]);
    // The wrapper shape the guide names: copy the named logs after any
    // exit code, compress the ones that can approach the cap, and
    // keep the build's own exit.
    let s = f.script(
        "build.sh",
        "mkdir -p \"$2/out\"; i=0; while [ $i -lt 4000 ]; do echo \"configure check: the same long line again and again\"; i=$((i+1)); done > \"$2/build.log\"; echo 'FAIL: testsuite/panic-tests' > \"$2/test-suite.log\"; echo 'checking mknod... no' > \"$2/config.log\"; rc=2; gzip -n -c \"$2/build.log\" > \"$2/out/build.log.gz\"; cp \"$2/test-suite.log\" \"$2/config.log\" \"$2/out/\"; exit $rc",
    );
    f.worker("w1", 1, vec![("check", argv(&s, "w1"))]);
    f.wait_workers(1);
    let mut job = spec("logs", "check");
    job["max_attempts"] = json!(1);
    job["outputs"] = json!(["out/build.log.gz", "out/test-suite.log", "out/config.log"]);
    let id = f.submit(job, &[])["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&id, &["failed", "succeeded", "could_not_run"]);
    assert_eq!(done["job"]["state"], "failed", "{done}");
    assert_eq!(done["job"]["missing_outputs"], json!([]), "{done}");
    let out = f.dir.join("collected-logs");
    let r = f.cli(&[
        "collect",
        "--job",
        &id,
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
    let gz = std::fs::read(out.join("out/build.log.gz")).unwrap();
    assert!(
        gz.len() < 4096 && gz.starts_with(&[0x1f, 0x8b]),
        "{} bytes",
        gz.len()
    );
    let plain = Command::new("gzip")
        .args(["-dc"])
        .arg(out.join("out/build.log.gz"))
        .output()
        .unwrap();
    assert!(plain.stdout.len() > 100_000, "the whole log came back");
    assert!(std::fs::read_to_string(out.join("out/test-suite.log"))
        .unwrap()
        .contains("panic-tests"));
    assert!(std::fs::read_to_string(out.join("out/config.log"))
        .unwrap()
        .contains("mknod"));
}
