//! `farmd health` (#3008 job-farm-prototype): the schema in every
//! verdict, no mutation on either backend, scope, leakage canaries,
//! deadlines, and the local governor while the server is down.

// Not on Windows: real reference and HTCondor backends with a local governor; the unit tests keep the client's snapshot.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn dir(name: &str) -> Dir {
    let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let p = Path::new(&base).join(format!(
        "farmd-health-{}-{name}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    Dir(p)
}

fn run(args: &[String]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}
fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}
fn health(args: &[String]) -> (i32, Value, String) {
    let out = run(args);
    let stdout = String::from_utf8(out.stdout).unwrap();
    let v: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "health stdout not JSON: {e}: {stdout} / {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    schema_keys(&v);
    (out.status.code().unwrap(), v, stdout)
}

fn keys(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    k.sort();
    k
}
/// Every v1 key always present; absence of knowledge is null.
fn schema_keys(v: &Value) {
    assert_eq!(v["schema"], "farmd/health/v1");
    assert_eq!(
        keys(v),
        [
            "backend",
            "client",
            "generated_ms",
            "jobs",
            "limits",
            "local",
            "problems",
            "schema",
            "status",
            "storage",
            "tray",
            "workers"
        ]
    );
    assert_eq!(
        keys(&v["backend"]),
        [
            "jobs_freshness",
            "kind",
            "reachable",
            "scope",
            "snapshot",
            "started_ms",
            "uptime_ms",
            "version",
            "wire"
        ]
    );
    assert_eq!(
        keys(&v["local"]),
        [
            "executor_kinds",
            "governor",
            "images",
            "profiles",
            "status",
            "vetoed",
            "worker_process"
        ]
    );
    assert_eq!(keys(&v["tray"]), ["actions", "icon", "summary"]);
    if v["jobs"].is_object() {
        assert_eq!(
            keys(&v["jobs"]),
            [
                "by_class",
                "by_state",
                "oldest_queued_age_ms",
                "protected_queued",
                "total",
                "unconfirmed",
                "unreconciled_expired"
            ]
        );
        assert_eq!(keys(&v["jobs"]["by_state"]).len(), 7);
        assert_eq!(
            keys(&v["jobs"]["by_class"]),
            ["backfill", "batch", "benchmark", "ci", "soak"]
        );
        let mut worker_keys = vec![
            "can_claim",
            "capacity_fresh",
            "fresh",
            "frozen",
            "governed",
            "items",
            "items_omitted",
            "running_reported",
            "stale",
            "total",
            "vetoed",
        ];
        if v["backend"]["kind"] == "reference" {
            worker_keys.splice(
                0..0,
                [
                    "allocated_fresh_cpu_millicores",
                    "allocated_fresh_memory_bytes",
                ],
            );
        }
        assert_eq!(keys(&v["workers"]), worker_keys);
        assert_eq!(
            keys(&v["storage"]),
            [
                "bulk_bytes",
                "cap_bytes",
                "gc_last_run_ms",
                "gc_mode",
                "kind",
                "log_bytes",
                "object_bytes",
                "object_count",
                "reason",
                "status"
            ]
        );
    }
}
fn codes(v: &Value) -> Vec<&str> {
    v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["code"].as_str().unwrap())
        .collect()
}
fn no_canaries(stdout: &str, canaries: &[&str]) {
    for c in canaries {
        assert!(!stdout.contains(c), "leaked {c}: {stdout}");
    }
}

fn job(seq: u64, submitter: &str, state: &str, class: &str, submitted: u64) -> Value {
    let attempt = |outcome: Value, lease: u64| {
        json!({"worker": "w1", "generation": 1, "lease_expires_ms": lease,
               "started_ms": submitted, "outcome": outcome, "reason": null})
    };
    let attempts = match state {
        "queued" => json!([]),
        "running" => json!([attempt(Value::Null, submitted)]),
        other => json!([attempt(json!(other), submitted)]),
    };
    json!({
        "schema": "farmd/job/v1", "id": format!("job-{seq:06}"), "sequence": seq,
        "submitter": submitter, "body_sha256": "a".repeat(64),
        "spec": {"idempotency_key": format!("canarykey{seq}"), "label": "CANARYlabel",
                 "class": class, "profile": "canaryprofile",
                 "input": {"kind": "none", "blob_sha256": null, "commit": null, "tree": null},
                 "resources": {"cpus": 1, "memory_bytes": 0, "disk_bytes": 0, "exclusive": false},
                 "requirements": ["canarylabel"], "timeout_secs": 3600, "max_attempts": 3,
                 "outputs": []},
        "state": state, "submitted_ms": submitted, "updated_ms": submitted,
        "attempts": attempts, "cancel_requested": false, "log_bytes": 0,
        "log_truncated": false, "artifacts": [], "missing_outputs": [],
        "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null
    })
}

fn worker(id: &str, last_seen: u64, can_claim: bool, governed: bool) -> Value {
    json!({
        "id": id, "last_seen_ms": last_seen,
        "ad": {"labels": ["canarylabel"],
               "profiles": [{"name": "canaryprofile", "classes": ["ci"]}],
               "allowed_submitters": [], "slots": 2, "cpus": 4,
               "memory_bytes": 8000, "disk_bytes": 9000, "free_cpus": 2,
               "free_memory_bytes": 4000, "free_disk_bytes": 9000,
               "running": 1, "vetoed": false, "can_claim": can_claim,
               "governor": if governed { json!({
                   "profile": "desktop", "state": "ramping", "presence": "idle",
                   "source": "canarysource", "cpu_percent": 45, "memory_percent": 45,
                   "envelope_cpu_millicores": 1800, "envelope_memory_bytes": 3600,
                   "frozen": false, "memory_shedding": false, "external_cpu_percent": 4,
                   "disk_quota": "ext4-image",
                   "reason": "probe unknown x3: /CANARYprobe unreadable"}) } else { Value::Null }}
    })
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}
/// Every file's bytes and mtime under a state directory.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            // The server's own load sampler writes here on its own clock,
            // whether or not anybody asks for health.
            if e.path() == root.join("fleet") {
                continue;
            }
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.insert(
                    e.path().strip_prefix(root).unwrap().to_path_buf(),
                    (
                        std::fs::read(e.path()).unwrap(),
                        e.metadata().unwrap().modified().unwrap(),
                    ),
                );
            }
        }
    }
    out
}

struct Server {
    child: Child,
    addr: String,
    key: String,
    tokens: BTreeMap<String, String>,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    /// Mint tokens first, seed through `seed`, then serve.
    fn new(d: &Path, extra: &[&str], seed: impl Fn(&Path)) -> Server {
        let state = d.join("state");
        let mut tokens = BTreeMap::new();
        for (id, role) in [
            ("root", "admin"),
            ("canarysubmitter", "submitter"),
            ("wtok", "worker"),
        ] {
            let token = farmd::server::mint(&state, id, role).unwrap();
            write(&d.join(format!("{id}.token")), &token);
            std::fs::set_permissions(
                d.join(format!("{id}.token")),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            tokens.insert(id.into(), token);
        }
        seed(&state);
        let mut child = Command::new(BIN)
            .args(["serve", "--state"])
            .arg(&state)
            .args(["--listen", "127.0.0.1:0"])
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        Server {
            addr: v["listening"].as_str().unwrap().into(),
            key: v["server_key"].as_str().unwrap().into(),
            child,
            tokens,
        }
    }
    fn args(&self, d: &Path, who: &str) -> Vec<String> {
        vec![
            "health".into(),
            "--server".into(),
            self.addr.clone(),
            "--server-key".into(),
            self.key.clone(),
            "--token-file".into(),
            d.join(format!("{who}.token")).display().to_string(),
        ]
    }
}

#[test]
fn reference_admin_effective_counts_and_no_mutation() {
    let d = dir("admin");
    let now = farmd::now_ms();
    let srv = Server::new(
        &d.0,
        &[
            "--retain-terminal-jobs",
            "1",
            "--hold-uncollected-ms",
            "0",
            "--keep-ended-ms",
            "0",
            "--worker-stale-ms",
            "3600000",
        ],
        |state| {
            for j in [
                job(1, "canarysubmitter", "queued", "ci", now - 2_000_000),
                // Lease already expired at submission: effective queued.
                job(2, "canarysubmitter", "running", "batch", now - 10_000),
                job(3, "canarysubmitter", "succeeded", "ci", now - 9_000),
                job(4, "canarysubmitter", "failed", "ci", now - 8_000),
                job(5, "othersub", "succeeded", "ci", now - 7_000),
            ] {
                write(
                    &state
                        .join("jobs")
                        .join(format!("{}.json", j["id"].as_str().unwrap())),
                    &j.to_string(),
                );
            }
            write(
                &state.join("workers/desk1.json"),
                &worker("desk1", now, true, true).to_string(),
            );
            // A worker token's arbitrary bounded text in every
            // governor field health might pass through.
            let mut old = worker("old3", now - 86_400_000, true, true);
            old["ad"]["governor"]["state"] = json!("CANARYstate");
            old["ad"]["governor"]["presence"] = json!("CANARYpresence");
            old["ad"]["governor"]["reason"] = json!("/CANARYreason free text");
            write(&state.join("workers/old3.json"), &old.to_string());
            write(&state.join("blobs").join("b".repeat(64)), "12345");
            write(&state.join("blobs/.tmp-crash"), "123");
            write(&state.join("logs/job-000003.log"), "1234");
        },
    );
    let before = snapshot(&d.0.join("state"));
    let (code, v, stdout) = health(&srv.args(&d.0, "root"));
    assert_eq!(code, 2, "{stdout}");
    assert_eq!(v["status"], "degraded");
    assert_eq!(codes(&v), ["protected-jobs-waiting"]);
    assert_eq!(v["backend"]["kind"], "reference");
    assert_eq!(v["backend"]["scope"], "admin");
    assert_eq!(v["backend"]["snapshot"], "transaction-lock");
    assert_eq!(v["backend"]["jobs_freshness"], "effective");
    assert!(v["backend"]["uptime_ms"].is_u64());
    assert_eq!(v["jobs"]["total"], 5);
    assert_eq!(v["jobs"]["by_state"]["queued"], 2);
    assert_eq!(v["jobs"]["by_state"]["running"], 0);
    assert_eq!(v["jobs"]["by_state"]["succeeded"], 2);
    assert_eq!(v["jobs"]["by_class"]["batch"]["queued"], 1);
    assert_eq!(v["jobs"]["protected_queued"], 1);
    assert_eq!(v["jobs"]["unreconciled_expired"], 1);
    assert_eq!(v["jobs"]["unconfirmed"], Value::Null);
    assert!(v["jobs"]["oldest_queued_age_ms"].as_u64().unwrap() >= 2_000_000);
    assert_eq!(v["workers"]["fresh"], 1);
    assert_eq!(v["workers"]["stale"], 1);
    assert_eq!(v["workers"]["can_claim"], 1, "stale ad is not capacity");
    assert_eq!(v["workers"]["governed"], 1);
    assert_eq!(v["workers"]["running_reported"], 1);
    assert!(v["tray"]["summary"]
        .as_str()
        .unwrap()
        .contains("running 1 job, 2 queued"));
    assert_eq!(v["workers"]["items"][0]["id"], "desk1");
    assert_eq!(v["workers"]["items"][0]["governor"]["state"], "ramping");
    assert_eq!(
        v["workers"]["items"][0]["governor"]["reason"], "probe-unknown",
        "closed code, never the probe path"
    );
    let stale_gov = &v["workers"]["items"][1]["governor"];
    assert_eq!(stale_gov["state"], "unknown");
    assert_eq!(stale_gov["presence"], "unknown");
    assert_eq!(stale_gov["reason"], "unknown");
    assert_eq!(v["storage"]["object_count"], 2);
    assert_eq!(v["storage"]["bulk_bytes"], 12);
    assert_eq!(v["storage"]["gc_last_run_ms"], Value::Null);
    assert_eq!(v["limits"]["lease_ms"], 15_000);
    assert_eq!(v["limits"]["upload_quota_files"], Value::Null);
    assert_eq!(v["local"]["status"], "not-configured");
    assert_eq!(v["local"]["vetoed"], Value::Null);
    assert_eq!(v["tray"]["icon"], "degraded");
    assert_eq!(v["tray"]["actions"], json!(["refresh", "view-queue"]));
    no_canaries(
        &stdout,
        &[
            &srv.tokens["root"],
            &srv.key,
            &srv.addr,
            &d.0.display().to_string(),
            "CANARYlabel",
            "canarykey",
            "canaryprofile",
            "canarylabel",
            "canarysubmitter",
            "canarysource",
            "CANARYprobe",
            "CANARYstate",
            "CANARYpresence",
            "CANARYreason",
            "job-000001",
        ],
    );
    assert_eq!(snapshot(&d.0.join("state")), before, "health mutated state");
    // An ordinary verb still sweeps, retains, and collects.
    let mut ping = srv.args(&d.0, "root");
    ping[0] = "ping".into();
    assert!(run(&ping).status.success());
    assert!(!d.0.join("state/blobs").join("b".repeat(64)).exists());
    let swept: Value = serde_json::from_str(
        &std::fs::read_to_string(d.0.join("state/jobs/job-000002.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(swept["state"], "queued");
    assert_eq!(
        std::fs::read_dir(d.0.join("state/jobs")).unwrap().count(),
        3
    );
}

#[test]
fn reference_scope_auth_busy_and_usage() {
    use std::os::unix::io::AsRawFd;
    let d = dir("scope");
    let now = farmd::now_ms();
    let srv = Server::new(&d.0, &["--worker-stale-ms", "3600000"], |state| {
        for j in [
            job(1, "canarysubmitter", "queued", "ci", now),
            job(2, "othersub", "queued", "ci", now),
            job(3, "canarysubmitter", "failed", "ci", now),
        ] {
            write(
                &state
                    .join("jobs")
                    .join(format!("{}.json", j["id"].as_str().unwrap())),
                &j.to_string(),
            );
        }
        write(
            &state.join("workers/w1.json"),
            &worker("w1", now, true, false).to_string(),
        );
        write(
            &state.join("workers/old.json"),
            &worker("old", now - 86_400_000, true, false).to_string(),
        );
    });
    // Stale record plus failed history plus admin-only storage: ok.
    let (code, v, stdout) = health(&srv.args(&d.0, "canarysubmitter"));
    assert_eq!((code, v["status"].as_str().unwrap()), (0, "ok"), "{stdout}");
    assert_eq!(v["jobs"]["total"], 2, "own jobs only");
    assert_eq!(v["storage"]["reason"], "admin-only");
    assert_eq!(v["storage"]["bulk_bytes"], Value::Null);
    assert_eq!(v["limits"], Value::Null);
    assert_eq!(v["tray"]["icon"], "busy");
    assert!(codes(&v).is_empty());

    // A worker token can inspect health scoped to its own assigned jobs
    // (never other submitters' queued jobs) and receives admin-only storage.
    let (code, v, stdout) = health(&srv.args(&d.0, "wtok"));
    assert_eq!((code, v["status"].as_str().unwrap()), (0, "ok"), "{stdout}");
    assert_eq!(v["backend"]["scope"], "worker");
    assert_eq!(v["jobs"]["total"], 0, "worker sees no other submitter jobs");
    assert_eq!(v["storage"]["reason"], "admin-only");
    assert_eq!(v["limits"], Value::Null);
    no_canaries(&stdout, &[&srv.tokens["wtok"], "wtok"]);

    // A bogus token is still refused as backend-auth.
    let bad_tok = d.0.join("bad.token");
    write(&bad_tok, "not-a-real-token\n");
    std::fs::set_permissions(&bad_tok, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (code, v, stdout) = health(&s(&[
        "health",
        "--server",
        &srv.addr,
        "--server-key",
        &srv.key,
        "--token-file",
        bad_tok.to_str().unwrap(),
    ]));
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["backend-auth"]);
    assert_eq!(v["jobs"], Value::Null);
    assert_eq!(v["tray"]["icon"], "down");
    no_canaries(&stdout, &["not-a-real-token"]);

    // The transaction lock held elsewhere sheds health as busy well
    // inside the ordinary connection deadline.
    let lock = std::fs::File::open(d.0.join("state/transaction.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let started = Instant::now();
    let mut args = srv.args(&d.0, "root");
    args.extend(s(&["--timeout-ms", "10000"]));
    let (code, v, _) = health(&args);
    let elapsed = started.elapsed();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["backend-busy"]);
    assert!(elapsed.as_secs() < 10, "health parked {elapsed:?}");

    for extra in [
        s(&["--format", "text"]),
        s(&["--timeout-ms", "99"]),
        s(&["--timeout-ms", "10001"]),
        s(&["--nope", "x"]),
    ] {
        let mut args = srv.args(&d.0, "root");
        args.extend(extra);
        let out = run(&args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty(), "usage carries no JSON");
    }
    // Both backend selections refuse, through the shared choice.
    let mut args = srv.args(&d.0, "root");
    args.extend(s(&["--backend-config", "x.json"]));
    assert_eq!(run(&args).status.code(), Some(1));
}

#[test]
fn server_down_still_reports_the_local_governor() {
    let d = dir("local");
    let now = farmd::now_ms();
    let key = farmd::server::identity(&d.0.join("state")).unwrap();
    let addr = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().to_string()
    };
    write(&d.0.join("a.token"), "CANARYtoken");
    std::fs::set_permissions(d.0.join("a.token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    write(&d.0.join("veto"), "");
    let config = d.0.join("worker.json");
    write(
        &config,
        &json!({"state_dir": d.0.join("w-state"), "slots": 2, "cpus": 4,
                "memory_bytes": 8000000000u64, "disk_bytes": 20000000000u64,
                "veto_file": d.0.join("veto"),
                "profiles": {"canaryprofile": {"argv": ["/bin/true", "CANARYargv"],
                                                "classes": ["ci"]}},
                "governor": {"profile": "desktop", "disk_quota": "ext4-image",
                             "poll_ms": 10000, "presence_uids": [424242]}})
        .to_string(),
    );
    let published = |published_ms: u64, shedding: bool| {
        write(
            &d.0.join("w-state/governor.json"),
            &json!({"profile": "desktop", "state": "ramping", "presence": "idle",
                    "source": "canarysource", "cpu_percent": 45, "memory_percent": 45,
                    "envelope_cpu_millicores": 1800, "envelope_memory_bytes": 3600,
                    "frozen": false, "memory_shedding": shedding,
                    "external_cpu_percent": 4, "disk_quota": "ext4-image",
                    "reason": "probe unknown x3: /CANARYprobe CANARYstderr",
                    "published_ms": published_ms,
                    "cgroup": "/CANARYcgroup", "jobs_cgroup": "/CANARYjobs"})
            .to_string(),
        );
    };
    let args = |token: &Path, config: &Path| {
        vec![
            "health".into(),
            "--config".into(),
            config.display().to_string(),
            "--server".into(),
            addr.clone(),
            "--server-key".into(),
            key.clone(),
            "--token-file".into(),
            token.display().to_string(),
        ]
    };
    published(now, false);
    let (code, v, stdout) = health(&args(&d.0.join("a.token"), &config));
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["backend-unreachable"]);
    assert_eq!(v["backend"]["reachable"], false);
    assert_eq!(v["jobs"], Value::Null);
    assert_eq!(v["local"]["vetoed"], true);
    assert_eq!(v["local"]["worker_process"], "unknown");
    assert_eq!(v["local"]["governor"]["status"], "ok");
    assert_eq!(v["local"]["governor"]["reason"], "probe-unknown");
    assert_eq!(v["local"]["governor"]["limits"]["cpu_ceiling_percent"], 90);
    assert_eq!(v["local"]["images"]["presence"], "not-probed");
    assert_eq!(
        v["tray"]["actions"],
        json!(["refresh", "view-queue", "run-doctor"])
    );
    no_canaries(
        &stdout,
        &[
            "CANARYtoken",
            "CANARYargv",
            "CANARYcgroup",
            "CANARYprobe",
            "CANARYstderr",
            "canaryprofile",
            "canarysource",
            "424242",
            &key,
            &d.0.display().to_string(),
        ],
    );
    // Arbitrary bounded state/presence/reason in the publish: the
    // enums null and the reason closes, nothing passes through.
    let mut gov: Value =
        serde_json::from_str(&std::fs::read_to_string(d.0.join("w-state/governor.json")).unwrap())
            .unwrap();
    gov["state"] = json!("CANARYstate");
    gov["presence"] = json!("CANARYpresence");
    gov["reason"] = json!("governor-cgroup: write /CANARYreason: nope");
    write(&d.0.join("w-state/governor.json"), &gov.to_string());
    let (_, v, stdout) = health(&args(&d.0.join("a.token"), &config));
    assert_eq!(v["local"]["governor"]["state"], Value::Null);
    assert_eq!(v["local"]["governor"]["presence"], Value::Null);
    assert_eq!(v["local"]["governor"]["reason"], "unknown");
    no_canaries(&stdout, &["CANARYstate", "CANARYpresence", "CANARYreason"]);
    published(now, false);
    // Missing token file: unavailable JSON, no path.
    let (code, v, stdout) = health(&args(&d.0.join("absent.token"), &config));
    assert_eq!(code, 3);
    assert_eq!(codes(&v)[0], "backend-auth");
    no_canaries(&stdout, &[&d.0.display().to_string()]);
    // Stale, missing, and corrupt publishes degrade by name.
    published(now - 3_600_000, true);
    let (_, v, _) = health(&args(&d.0.join("a.token"), &config));
    assert_eq!(v["local"]["governor"]["status"], "stale");
    assert!(codes(&v).contains(&"local-governor-stale"));
    assert!(codes(&v).contains(&"local-memory-shedding"));
    std::fs::remove_file(d.0.join("w-state/governor.json")).unwrap();
    let (_, v, _) = health(&args(&d.0.join("a.token"), &config));
    assert_eq!(v["local"]["governor"]["status"], "missing");
    assert_eq!(v["local"]["governor"]["age_ms"], Value::Null);
    assert_eq!(v["local"]["governor"]["profile"], "desktop");
    write(&d.0.join("w-state/governor.json"), "{nope");
    let (_, v, _) = health(&args(&d.0.join("a.token"), &config));
    assert_eq!(v["local"]["governor"]["status"], "corrupt");
    // A pinned container profile counts, without its image.
    let container = d.0.join("container.json");
    write(
        &container,
        &json!({"state_dir": d.0.join("c-state"), "slots": 1, "cpus": 2,
                "memory_bytes": 8000, "disk_bytes": 9000,
                "profiles": {"p": {"argv": ["/bin/true"], "classes": ["ci"],
                    "executor": {"kind": "podman",
                                 "image": format!("canary.example/img@sha256:{}", "c".repeat(64))}}}})
        .to_string(),
    );
    let (_, v, stdout) = health(&args(&d.0.join("a.token"), &container));
    assert_eq!(v["local"]["images"]["pinned_profiles"], 1);
    assert_eq!(v["local"]["images"]["gc"], "unwired");
    assert_eq!(v["local"]["governor"], Value::Null);
    no_canaries(&stdout, &["canary.example", &"c".repeat(64)]);
    // An unreadable config is the tray's own bug: usage, no JSON.
    let out = run(&args(&d.0.join("a.token"), &d.0.join("absent.json")));
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
}

#[test]
fn htcondor_last_reconciled_one_status_call_and_deadline() {
    let d = dir("condor");
    let now = farmd::now_ms();
    let state = d.0.join("state");
    for (j, cluster) in [
        (job(1, "me", "queued", "ci", now), Value::Null),
        (job(2, "me", "succeeded", "ci", now), json!(41)),
        (job(3, "othersub", "queued", "ci", now), Value::Null),
    ] {
        write(
            &state
                .join("records")
                .join(format!("{}.json", j["id"].as_str().unwrap())),
            &json!({"job": j, "cluster": cluster, "proc_id": 0,
                    "submit_error": null, "upload": null})
            .to_string(),
        );
    }
    write(&state.join("cas/objects").join("d".repeat(64)), "1234567");
    write(&state.join("logs/job-000002.log"), "123");
    write(&state.join("spool/job-000001/upload.bin"), &"x".repeat(100));
    write(&d.0.join("condor_config"), "# fake\n");
    let tool = |name: &str, body: &str| {
        let p = d.0.join("bin").join(name);
        write(&p, body);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // A generated node's foreground partitionable ad, since that's
    // the one ad the reader builds a record from. A static slot with
    // no tier or CCB contact is a named not-ready node, not capacity.
    let ads = json!([{"Name": "slot1@ep", "FarmNode": "ep1",
        "FarmProfiles": "canaryprofile:ci:foreground:none", "FarmLabels": "canarylabel",
        "FarmDataTier": "internal", "PartitionableSlot": true, "SlotTypeId": 1,
        "MyAddress": "<127.0.0.1:20020?CCBID=127.0.0.1:20018#1&PrivNet=ep1-private&addrs=127.0.0.1-20020>",
        "FarmSlots": 4, "FarmVetoed": false, "FarmCapacityObserved": now / 1000,
        "Cpus": 4, "TotalCpus": 4, "Memory": 8192, "TotalMemory": 8192,
        "Disk": 20000000, "TotalDisk": 20000000, "State": "Unclaimed",
        "LastHeardFrom": now / 1000}]);
    tool(
        "condor_status",
        &format!(
            "#!/bin/sh\necho condor_status >> {}\ncat <<'EOF'\n{ads}\nEOF\n",
            d.0.join("calls").display()
        ),
    );
    tool(
        "condor_q",
        &format!(
            "#!/bin/sh\necho condor_q >> {}\necho '[]'\n",
            d.0.join("calls").display()
        ),
    );
    let backend = |name: &str, state: &Path| {
        let p = d.0.join(name);
        write(
            &p,
            &json!({"backend": "htcondor", "state_dir": state, "submitter": "me",
                    "condor_config": d.0.join("condor_config"),
                    "condor_bin_dir": d.0.join("bin"), "schedd": "canaryschedd",
                    "inventory": ["ep1"], "upload_quota_bytes": 1048576,
                    "upload_quota_files": 8})
            .to_string(),
        );
        vec![
            "health".into(),
            "--backend-config".into(),
            p.display().to_string(),
        ]
    };
    let before = snapshot(&state);
    let (code, v, stdout) = health(&backend("backend.json", &state));
    assert_eq!(code, 2, "{stdout}");
    assert_eq!(v["backend"]["kind"], "htcondor");
    assert_eq!(v["backend"]["scope"], "coordinator");
    assert_eq!(v["backend"]["snapshot"], "per-record-atomic");
    assert_eq!(v["backend"]["jobs_freshness"], "last-reconciled");
    assert_eq!(v["backend"]["version"], Value::Null);
    assert_eq!(v["jobs"]["total"], 2);
    assert_eq!(v["jobs"]["unconfirmed"], 1);
    assert_eq!(v["jobs"]["protected_queued"], Value::Null);
    assert_eq!(v["workers"]["fresh"], 1);
    assert_eq!(v["storage"]["kind"], "htcondor-cas");
    assert_eq!(v["storage"]["bulk_bytes"], 10, "spool excluded");
    assert_eq!(v["storage"]["cap_bytes"], Value::Null);
    assert_eq!(v["storage"]["gc_mode"], "none");
    assert_eq!(v["limits"]["lease_ms"], Value::Null);
    assert_eq!(v["limits"]["artifact_cap_bytes"], 1_048_576);
    assert_eq!(v["limits"]["upload_quota_files"], 8);
    assert!(codes(&v).contains(&"jobs-not-reconciled"));
    assert!(codes(&v).contains(&"unconfirmed-submissions"));
    no_canaries(
        &stdout,
        &[
            "canaryschedd",
            "canaryprofile",
            "CANARYlabel",
            &d.0.display().to_string(),
        ],
    );
    assert_eq!(snapshot(&state), before, "health mutated coordinator state");
    assert_eq!(
        std::fs::read_to_string(d.0.join("calls")).unwrap(),
        "condor_status\n",
        "exactly one status call, never condor_q"
    );
    // Tool stderr never reaches the snapshot.
    tool(
        "condor_status",
        "#!/bin/sh\necho CANARYstderr >&2\nexit 1\n",
    );
    let (code, v, stdout) = health(&backend("backend.json", &state));
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["scheduler-unreachable"]);
    no_canaries(&stdout, &["CANARYstderr"]);
    // A slow tool gets only the health deadline, not the 60 s config.
    tool("condor_status", "#!/bin/sh\nsleep 30\n");
    let started = Instant::now();
    let mut args = backend("backend.json", &state);
    args.extend(s(&["--timeout-ms", "200"]));
    let (code, v, _) = health(&args);
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["scheduler-timeout"]);
    assert!(
        started.elapsed().as_secs() < 10,
        "poll parked {:?}",
        started.elapsed()
    );
    // A descendant inheriting stdout and outliving the leader must
    // not hold health for pipe EOF.
    tool("condor_status", "#!/bin/sh\nsleep 30 &\necho '[]'\n");
    let started = Instant::now();
    let (code, v, _) = health(&backend("backend.json", &state));
    assert_eq!(code, 2, "no fresh workers, but an answer: {v}");
    assert!(
        started.elapsed().as_secs() < 10,
        "health waited for pipe EOF {:?}",
        started.elapsed()
    );
    // Output far past a pipe buffer still arrives whole. The name
    // keeps its `@` root: an unparseable one would make the node
    // ambiguous and drop it, which is a different test.
    let mut big = ads.clone();
    big[0]["Name"] = json!(format!("{}@ep", "x".repeat(300_000)));
    write(&d.0.join("big-ads.json"), &big.to_string());
    tool(
        "condor_status",
        &format!("#!/bin/sh\ncat {}\n", d.0.join("big-ads.json").display()),
    );
    let (code, v, _) = health(&backend("backend.json", &state));
    assert_eq!(code, 2);
    assert_eq!(v["workers"]["fresh"], 1);
    // Absent state is named, never created.
    let absent = d.0.join("absent-state");
    let (code, v, _) = health(&backend("absent.json", &absent));
    assert_eq!(code, 3);
    assert_eq!(codes(&v), ["state-absent"]);
    assert!(!absent.exists());
}
