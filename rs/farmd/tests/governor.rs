//! Governor, Unix transport, and network proof: real server/workers,
//! bounded own burners only, cgroup accounting printed. The cgroup tests
//! skip loudly without a delegated user scope unless
//! `FARMD_GOVERNOR_REQUIRED=1`.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);

struct Farm {
    dir: PathBuf,
    server: Option<Child>,
    worker: Option<Child>,
    addr: String,
    key: String,
    me: String,
    w1: String,
    probe: PathBuf,
}
impl Drop for Farm {
    fn drop(&mut self) {
        // Kill the recorded scope itself: the worker re-exec'd into it.
        if let Ok(v) = std::fs::read_to_string(self.dir.join("w-state/governor.json")) {
            if let Ok(v) = serde_json::from_str::<Value>(&v) {
                if let Some(cg) = v["cgroup"].as_str() {
                    // Thaw job leaves so frozen work can die.
                    if let Ok(es) = std::fs::read_dir(format!("{cg}/jobs")) {
                        for e in es.flatten() {
                            let _ = std::fs::write(e.path().join("cgroup.freeze"), "0");
                        }
                    }
                    let _ = std::fs::write(format!("{cg}/cgroup.kill"), "1");
                }
            }
        }
        for c in [&mut self.worker, &mut self.server].into_iter().flatten() {
            let _ = c.kill();
            let _ = c.wait();
        }
        std::thread::sleep(Duration::from_millis(200));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "hang backstop: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
impl Farm {
    fn new(name: &str, unix: bool) -> Farm {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = PathBuf::from(base).join(format!(
            "farmd-gov-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mint = |id: &str, role: &str| {
            let out = Command::new(BIN)
                .args(["token", "mint", "--state"])
                .arg(dir.join("state"))
                .args(["--id", id, "--role", role])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let t = String::from_utf8(out.stdout).unwrap().trim().to_string();
            std::fs::write(dir.join(format!("{id}.token")), &t).unwrap();
            std::fs::set_permissions(
                dir.join(format!("{id}.token")),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            t
        };
        let (me, w1) = (mint("me", "submitter"), mint("w1", "worker"));
        let listen = if unix {
            format!("unix:{}", dir.join("farmd.sock").display())
        } else {
            "127.0.0.1:0".into()
        };
        let err = std::fs::File::create(dir.join("server.err")).unwrap();
        let mut server = Command::new(BIN)
            .args(["serve", "--state"])
            .arg(dir.join("state"))
            .args(["--listen", &listen, "--lease-ms", "3000"])
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("server: {line}"));
        let probe = dir.join("probe.json");
        std::fs::write(&probe, r#"{"state":"present"}"#).unwrap();
        Farm {
            addr: v["listening"].as_str().unwrap().into(),
            key: v["server_key"].as_str().unwrap().into(),
            dir,
            server: Some(server),
            worker: None,
            me,
            w1,
            probe,
        }
    }
    fn call(&self, token: &str, verb: &str, body: Value) -> Result<(Value, Vec<u8>), String> {
        farmd::request(&self.addr, &self.key, Some(token), verb, body, &[])
    }
    fn status(&self, id: &str) -> Value {
        self.call(&self.me.clone(), "status", json!({"job_id": id}))
            .unwrap()
            .0
    }
    fn wait_state(&self, id: &str, states: &[&str]) -> Value {
        wait_until(&format!("{id} {states:?}"), || {
            let s = self.status(id);
            states.contains(&s["job"]["state"].as_str()?).then_some(s)
        })
    }
    fn presence(&self, v: &str) {
        std::fs::write(&self.probe, v).unwrap();
    }
    fn governor(&self) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(self.dir.join("w-state/governor.json")).unwrap_or_default(),
        )
        .unwrap_or(json!({}))
    }
    fn start_worker(&mut self, cfg: Value) {
        std::fs::write(self.dir.join("w.json"), cfg.to_string()).unwrap();
        let err = std::fs::File::create(self.dir.join("w.err")).unwrap();
        self.worker = Some(
            Command::new(BIN)
                .args(["worker", "--config"])
                .arg(self.dir.join("w.json"))
                .args([
                    "--server",
                    &self.addr,
                    "--server-key",
                    &self.key,
                    "--token-file",
                ])
                .arg(self.dir.join("w1.token"))
                .stderr(err)
                .spawn()
                .unwrap(),
        );
        wait_until("worker registered", || {
            let q = self.call(&self.me.clone(), "queue", json!({})).ok()?.0;
            (!q["workers"].as_array()?.is_empty()).then_some(())
        });
    }
}

fn script(f: &Farm, name: &str, body: &str) -> String {
    let p = f.dir.join(name);
    std::fs::write(&p, body).unwrap();
    p.display().to_string()
}
fn governed_cfg(f: &Farm, profile: &str, profiles: Value, extra: Value) -> Value {
    let mut g = json!({"profile": profile,
        "probe": {"kind": "file", "path": f.probe}, "probe_max_age_secs": 600,
        "idle_after_secs": 1, "ramp_interval_secs": 1, "poll_ms": 100,
        "external_cpu_block_percent": 100, "host_memory_reserve_percent": 0,
        "host_lock_file": f.dir.join("gov.lock")});
    for (k, v) in extra.as_object().unwrap() {
        g[k] = v.clone();
    }
    json!({"state_dir": f.dir.join("w-state"), "slots": 4, "cpus": 4,
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 1024*1024*1024u64,
        "poll_ms": 50, "renew_ms": 200, "profiles": profiles, "governor": g})
}
fn spec(key: &str, profile: &str, milli: u64, memory: u64, disk: u64) -> Value {
    json!({"idempotency_key": key, "label": key, "class": "ci", "profile": profile,
        "input": {"kind": "none"},
        "resources": {"cpus": milli.div_ceil(1000), "cpu_millicores": milli,
            "memory_bytes": memory, "disk_bytes": disk, "exclusive": false},
        "requirements": [], "timeout_secs": 90, "max_attempts": 1, "outputs": []})
}
fn cpu_stat(cg: &str, key: &str) -> u64 {
    std::fs::read_to_string(format!("{cg}/cpu.stat"))
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}
fn measure(cg: &str, label: &str) -> f64 {
    let (u0, t0) = (cpu_stat(cg, "usage_usec "), Instant::now());
    std::thread::sleep(Duration::from_secs(2));
    let cores = (cpu_stat(cg, "usage_usec ") - u0) as f64 / t0.elapsed().as_micros() as f64;
    println!(
        "MEASURED {label}: {cores:.3} cores throttled_usec={}",
        cpu_stat(cg, "throttled_usec ")
    );
    cores
}
fn scope_available() -> bool {
    let ok = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--slice-inherit",
            "--slice=farmd",
            "-p",
            "Delegate=yes",
            "--",
            "/bin/true",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
            "governor required but no delegated scope"
        );
        eprintln!("SKIP governor: no delegated systemd user scope here");
    }
    ok
}
const SPIN: &str = "import os,time
for _ in range(4):
 if os.fork()==0:
  while True: pass
time.sleep(60)
";

#[test]
fn governed_present_idle_return_measured() {
    if !scope_available() {
        return;
    }
    let mut f = Farm::new("ramp", false);
    let s = script(&f, "spin.py", SPIN);
    let profiles = json!({"spin": {"argv": ["python3", s], "classes": ["ci"]}});
    f.start_worker(governed_cfg(
        &f,
        "devserver",
        profiles,
        json!({"cpu_ceiling_percent": 100, "memory_ceiling_percent": 100, "ramp_step_percent": 50}),
    ));
    let a = f
        .call(
            &f.me.clone(),
            "submit",
            spec("a", "spin", 1500, 128 << 20, 0),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let b = f
        .call(
            &f.me.clone(),
            "submit",
            spec("b", "spin", 1500, 128 << 20, 0),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&a, &["running"]);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        f.status(&b)["job"]["state"],
        "queued",
        "1.5+1.5 over 50% of 4: {}",
        f.status(&b)
    );
    let cg = f.governor()["jobs_cgroup"].as_str().unwrap().to_string();
    assert_eq!(
        std::fs::read_to_string(format!("{cg}/cpu.max"))
            .unwrap()
            .trim(),
        "200000 100000"
    );
    let present = measure(&cg, "present 50% one 1.5-core job");
    assert!(present <= 1.75 && present > 0.5, "present {present}");
    f.presence(r#"{"state":"idle","idle_secs":999}"#);
    f.wait_state(&b, &["running"]);
    wait_until("ceiling", || {
        (f.governor()["cpu_percent"] == 100).then_some(())
    });
    let idle = measure(&cg, "idle 100% two 1.5-core jobs");
    assert!(idle <= 3.35, "idle {idle}");
    f.presence(r#"{"state":"present"}"#);
    wait_until("shed", || (f.governor()["cpu_percent"] == 50).then_some(()));
    std::thread::sleep(Duration::from_millis(500));
    let back = measure(&cg, "return 50% both throttled, none killed");
    assert!(back <= 2.25, "return {back}");
    assert_eq!(f.status(&a)["job"]["state"], "running");
    assert_eq!(f.status(&b)["job"]["state"], "running");
    for id in [&a, &b] {
        f.call(&f.me.clone(), "cancel", json!({"job_id": id}))
            .unwrap();
        f.wait_state(id, &["aborted"]);
    }
}

#[test]
fn governed_memory_oom_and_disk_image() {
    if !scope_available() {
        return;
    }
    let mut f = Farm::new("memdisk", false);
    let hog = script(
        &f,
        "hog.py",
        "x=bytearray(384*1024*1024)\nfor i in range(0,len(x),4096): x[i]=1\nprint(len(x))\n",
    );
    let disk = script(&f, "disk.py", "import os,sys\nn=0\ntry:\n with open(os.path.join(sys.argv[1],'big'),'wb') as fh:\n  while True:\n   fh.write(b'x'*1048576); fh.flush(); os.fsync(fh.fileno()); n+=1048576\nexcept OSError as e:\n print(f'ENOSPC={e.errno} wrote={n}',flush=True)\n");
    let profiles = json!({
        "hog": {"argv": ["python3", hog], "classes": ["ci"]},
        "disk": {"argv": ["python3", disk, "{work}"], "classes": ["ci"]}});
    f.start_worker(governed_cfg(
        &f,
        "devserver",
        profiles,
        json!({
        "cpu_floor_percent": 100, "cpu_ceiling_percent": 100,
        "memory_floor_percent": 100, "memory_ceiling_percent": 100,
        "disk_quota": "ext4-image"}),
    ));
    let j = f
        .call(
            &f.me.clone(),
            "submit",
            spec("hog", "hog", 500, 128 << 20, 0),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&j, &["failed", "succeeded", "could_not_run"]);
    println!("MEASURED oom: {}", done["job"]["result_reason"]);
    assert_eq!(done["job"]["state"], "failed", "{done}");
    let oom: u64 = done["job"]["result_reason"]
        .as_str()
        .unwrap()
        .split("oom_kill ")
        .nth(1)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(oom > 0, "{done}");
    if Command::new("fuse2fs")
        .arg("-V")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("SKIP disk image: no fuse2fs");
        return;
    }
    let j = f
        .call(
            &f.me.clone(),
            "submit",
            spec("disk", "disk", 500, 128 << 20, 32 << 20),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&j, &["failed", "succeeded", "could_not_run"]);
    let (_, log) = f
        .call(&f.me.clone(), "get-log", json!({"job_id": j, "offset": 0}))
        .unwrap();
    let log = String::from_utf8_lossy(&log).into_owned();
    println!(
        "MEASURED disk 32MiB image: state={} log={log}",
        done["job"]["state"]
    );
    assert_eq!(done["job"]["state"], "succeeded", "{done} {log}");
    assert!(log.contains("ENOSPC=28"), "{log}");
    let wrote: u64 = log.split("wrote=").nth(1).unwrap().trim().parse().unwrap();
    assert!(wrote < 32 << 20, "wrote {wrote} into 32 MiB");
}

#[test]
fn desktop_freeze_and_frozen_cancel() {
    if !scope_available() {
        return;
    }
    let mut f = Farm::new("desktop", false);
    let heart = script(&f, "heart.py", "import os,sys,time\nn=0\nwhile True:\n n+=1\n open(os.path.join(sys.argv[1],'heart'),'w').write(str(n))\n time.sleep(0.05)\n");
    let profiles = json!({"heart": {"argv": ["python3", heart, "{work}"], "classes": ["ci"]}});
    f.start_worker(governed_cfg(
        &f,
        "desktop",
        profiles,
        json!({
        "cpu_ceiling_percent": 100, "memory_ceiling_percent": 100, "ramp_step_percent": 100}),
    ));
    let j = f
        .call(
            &f.me.clone(),
            "submit",
            spec("h", "heart", 500, 64 << 20, 0),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::sleep(Duration::from_millis(600));
    let s = f.status(&j);
    assert_eq!(
        s["job"]["state"], "queued",
        "desktop present claims nothing: {s}"
    );
    assert!(s["explain"].as_str().unwrap().contains("frozen"), "{s}");
    f.presence(r#"{"state":"idle","idle_secs":999}"#);
    f.wait_state(&j, &["running"]);
    let heart_path = f.dir.join(format!("w-state/attempts/{j}-g1/work/heart"));
    wait_until("heartbeat", || {
        std::fs::read_to_string(&heart_path)
            .ok()
            .filter(|v| v.parse::<u64>().unwrap_or(0) > 3)
    });
    f.presence(r#"{"state":"present"}"#);
    wait_until("frozen", || (f.governor()["frozen"] == true).then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    let (n0, lease0) = (
        std::fs::read_to_string(&heart_path).unwrap(),
        f.status(&j)["job"]["attempts"][0]["lease_expires_ms"]
            .as_u64()
            .unwrap(),
    );
    std::thread::sleep(Duration::from_secs(1));
    println!("MEASURED desktop frozen: heartbeat {n0} unchanged, lease renews");
    assert_eq!(
        std::fs::read_to_string(&heart_path).unwrap(),
        n0,
        "frozen job ran"
    );
    assert!(
        f.status(&j)["job"]["attempts"][0]["lease_expires_ms"]
            .as_u64()
            .unwrap()
            > lease0,
        "supervisor must renew at 0%"
    );
    f.call(&f.me.clone(), "cancel", json!({"job_id": j}))
        .unwrap();
    f.wait_state(&j, &["aborted"]);
}

#[test]
fn unix_ping_tokens_units_and_network() {
    let mut f = Farm::new("unix", true);
    let ping = f.call(&f.w1.clone(), "ping", json!({})).unwrap().0;
    assert_eq!(
        (ping["id"].as_str(), ping["role"].as_str()),
        (Some("w1"), Some("worker"))
    );
    let sock = script(&f, "sock.py", "import socket\ntry:\n socket.socket(socket.AF_INET); print('IP-ALLOWED')\nexcept OSError as e: print(f'IP-BLOCKED {e.errno}')\n");
    let cfg = json!({"state_dir": f.dir.join("w-state"), "slots": 2, "cpus": 2,
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 0, "poll_ms": 50, "renew_ms": 200,
        "profiles": {
            "isolated": {"argv": ["python3", sock], "classes": ["ci"]},
            "onhost": {"argv": ["python3", sock], "classes": ["ci"], "network": "host"}}});
    f.start_worker(cfg);
    let j = f
        .call(&f.me.clone(), "submit", spec("n", "isolated", 500, 0, 0))
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&j, &["succeeded"]);
    let (_, log) = f
        .call(&f.me.clone(), "get-log", json!({"job_id": j, "offset": 0}))
        .unwrap();
    assert!(
        String::from_utf8_lossy(&log).contains("IP-BLOCKED"),
        "{}",
        String::from_utf8_lossy(&log)
    );
    // host needs the admin-configured profile AND the job declaration.
    let mut s = spec("h", "onhost", 500, 0, 0);
    s["network"] = json!("host");
    let j = f.call(&f.me.clone(), "submit", s).unwrap().0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&j, &["succeeded"]);
    let (_, log) = f
        .call(&f.me.clone(), "get-log", json!({"job_id": j, "offset": 0}))
        .unwrap();
    assert!(String::from_utf8_lossy(&log).contains("IP-ALLOWED"));
    let mut s = spec("x", "isolated", 500, 0, 0);
    s["network"] = json!("host");
    assert!(
        f.call(&f.me.clone(), "submit", s)
            .unwrap_err()
            .starts_with("no-worker-can-fit"),
        "submitter alone cannot grant host"
    );
    // Token list/revoke and print-only units.
    let out = Command::new(BIN)
        .args(["token", "list", "--state"])
        .arg(f.dir.join("state"))
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("w1\tworker"));
    let out = Command::new(BIN)
        .args(["token", "revoke", "--state"])
        .arg(f.dir.join("state"))
        .args(["--id", "w1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(f
        .call(&f.w1.clone(), "ping", json!({}))
        .unwrap_err()
        .starts_with("bad-token"));
    let out = Command::new(BIN).arg("unit-templates").output().unwrap();
    let units = String::from_utf8_lossy(&out.stdout);
    for want in [
        "farmd-server.service",
        "StreamLocalBindUnlink=yes",
        "ExitOnForwardFailure=yes",
        "farmd-worker.service",
        "Restart=on-failure",
    ] {
        assert!(units.contains(want), "{want}");
    }
    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("farmd "));
    // A regular file where a socket should be refuses by name.
    std::fs::write(f.dir.join("plain"), "x").unwrap();
    let e = farmd::request(
        &format!("unix:{}", f.dir.join("plain").display()),
        &f.key,
        Some(&f.me),
        "ping",
        json!({}),
        &[],
    )
    .unwrap_err();
    assert!(e.starts_with("unix-socket-path"), "{e}");
}

#[test]
fn governed_config_refusals() {
    let dir = std::env::temp_dir().join(format!("farmd-govcfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let load = |cfg: Value| {
        std::fs::write(dir.join("w.json"), cfg.to_string()).unwrap();
        farmd::worker::load_config(&dir.join("w.json"))
    };
    let base = |profiles: Value, gov: Value| {
        json!({
        "state_dir": dir.join("s"), "slots": 1, "cpus": 4,
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 0,
        "profiles": profiles, "governor": gov})
    };
    let d = "a".repeat(64);
    let e = load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"],
        "executor": {"kind": "podman", "image": format!("x/y@sha256:{d}")}}}),
        json!({"profile": "devserver"}),
    ))
    .unwrap_err();
    assert!(e.starts_with("governor-container-nesting-unproven"), "{e}");
    let e = load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"], "network": "egress"}}),
        json!({"profile": "devserver"}),
    ))
    .unwrap_err();
    assert!(e.starts_with("network-egress-unenforceable"), "{e}");
    let e = load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"]}}),
        json!({"profile": "devserver", "disk_quota": "polling"}),
    ))
    .unwrap_err();
    assert!(e.starts_with("governor-config"), "{e}");
    assert!(load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"]}}),
        json!({"profile": "desktop"})
    ))
    .is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
