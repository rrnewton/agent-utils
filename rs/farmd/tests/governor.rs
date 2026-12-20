//! Governor, Unix transport, and network proof: real server/workers,
//! bounded own burners only, cgroup accounting printed. The cgroup tests
//! skip loudly without a delegated user scope unless
//! `FARMD_GOVERNOR_REQUIRED=1`.

// Not on Windows: the governor, Unix transport, and cgroups are all Linux worker ground.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_farmd");
static N: AtomicU64 = AtomicU64::new(0);
/// Governed tests burn real cores; never against each other.
static GOVERNED: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// A pinned fuse2fs for a box whose system stack the probe refuses:
/// the gate probes it and every governed config names it, so the
/// suite proves `fuse2fs_path`, not a `PATH` arrangement. Unset is
/// the old discovery.
fn test_fuse2fs() -> Option<PathBuf> {
    std::env::var_os("FARMD_TEST_FUSE2FS_PATH").map(PathBuf::from)
}
fn serial() -> std::sync::MutexGuard<'static, ()> {
    GOVERNED.lock().unwrap_or_else(|e| e.into_inner())
}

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
                            if let Ok(ls) = std::fs::read_dir(e.path()) {
                                for l in ls.flatten() {
                                    let _ = std::fs::write(l.path().join("cgroup.freeze"), "0");
                                }
                            }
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
        "external_cpu_block_percent": 95, "host_memory_reserve_percent": 0,
        "disk_quota": "ext4-image",
        "host_lock_file": f.dir.join("gov.lock")});
    if let Some(p) = test_fuse2fs() {
        g["fuse2fs_path"] = json!(p);
    }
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
fn scope_available(cpuset: bool) -> bool {
    // Delegation must carry every controller this test requires --
    // cpuset only where a profile opts in -- or this host is the
    // environment, not a failure.
    let scope = Command::new("systemd-run")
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
            "python3",
            "-c",
            "rel=[l[3:].strip() for l in open('/proc/self/cgroup') if l.startswith('0::')][0]; print(open('/sys/fs/cgroup'+rel+'/cgroup.controllers').read())",
        ])
        .stderr(Stdio::null())
        .output();
    let ok = scope.is_ok_and(|o| {
        o.status.success()
            && ["cpu", "memory", "pids"]
                .iter()
                .chain(cpuset.then_some(&"cpuset"))
                .all(|c| {
                    String::from_utf8_lossy(&o.stdout)
                        .split_whitespace()
                        .any(|x| x == *c)
                })
    });
    // The expectations are for a 4-core / 512 MiB base with a disk
    // mechanism: an ancestor cap below that, or no FUSE tools, is the
    // environment, not the code — skip loudly (or fail if required).
    let own = std::fs::read_to_string("/proc/self/cgroup")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("0::").map(str::to_string))
        .unwrap_or_default();
    let (milli, memory, _) = farmd::governor::base(
        4000,
        512 * 1024 * 1024,
        &PathBuf::from("/sys/fs/cgroup").join(own.trim_start_matches('/')),
    );
    let on_path = |t: &str| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .any(|d| d.join(t).exists())
    };
    let tools = PathBuf::from("/dev/fuse").exists()
        && (test_fuse2fs().is_some() || on_path("fuse2fs"))
        && (on_path("fusermount3") || on_path("fusermount"))
        && (PathBuf::from("/usr/sbin/mkfs.ext4").exists()
            || std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .any(|d| d.join("mkfs.ext4").exists()));
    let ok = ok && tools && milli >= 4000 && memory >= 512 * 1024 * 1024;
    // Tools resolving is not a correct filesystem: one measured
    // fuse2fs stack ignores O_TRUNC, and farmd now refuses every
    // such mount by design. Ask the mount-time probe itself, once,
    // so that host skips by name and a correct stack still runs the
    // full assertions. FARMD_GOVERNOR_REQUIRED still fails: it
    // asserts this host can prove the governor, and it cannot.
    if ok {
        static PROBE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        let probe = PROBE.get_or_init(|| {
            let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
            farmd::governor::probe_ext4_image(&PathBuf::from(base), test_fuse2fs().as_deref())
        });
        if let Err(e) = probe {
            assert!(
                std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
                "governor required but the ext4-image probe refuses: {e}"
            );
            eprintln!("SKIP governor: ext4-image probe refuses on this host: {e}");
            return false;
        }
    }
    if !ok {
        assert!(
            std::env::var("FARMD_GOVERNOR_REQUIRED").is_err(),
            "governor required but scope/tools/base unfit (base {milli} millicores {memory} bytes, tools {tools})"
        );
        eprintln!(
            "SKIP governor: no delegated scope, disk tools, or 4-core/512MiB base (base {milli}/{memory}, tools {tools})"
        );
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
    let _serial = serial();
    if !scope_available(true) {
        return;
    }
    let mut f = Farm::new("ramp", false);
    let s = script(&f, "spin.py", SPIN);
    let profiles = json!({"spin": {"argv": ["python3", s], "classes": ["ci"]},
        "spin-pinned": {"argv": ["python3", s], "classes": ["ci"], "cpuset": true}});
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
            spec("a", "spin", 1500, 192 << 20, 32 << 20),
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
            spec("b", "spin-pinned", 1500, 192 << 20, 32 << 20),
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
    // Upper bound is the cap; the lower only proves it ran (a loaded
    // host may give a weight-10 scope little).
    assert!(present <= 1.75 && present > 0.1, "present {present}");
    f.presence(r#"{"state":"idle","idle_secs":999}"#);
    f.wait_state(&b, &["running"]);
    wait_until("ceiling", || {
        (f.governor()["cpu_percent"] == 100).then_some(())
    });
    // Deterministic, not just an upper bound a frozen job would pass.
    assert_eq!(
        std::fs::read_to_string(format!("{cg}/cpu.max"))
            .unwrap()
            .trim(),
        "400000 100000"
    );
    let idle = measure(&cg, "idle 100% two 1.5-core jobs");
    assert!(idle <= 3.35, "idle {idle}");
    // Same shape, two widths. Both 1.5-core jobs carry their quota
    // and the thread caps at two; the default job wrote no set even
    // though its pinned neighbour made the controller available
    // (nproc there may report the host), and the opted-in job sees
    // two CPUs, its payload allowed exactly that set.
    let payload = |id: &str| {
        let root = format!("{cg}/job-{id}-g1");
        assert_eq!(
            std::fs::read_to_string(format!("{root}/cpu.max"))
                .unwrap()
                .trim(),
            "150000 100000"
        );
        let pid = std::fs::read_to_string(format!("{root}/supervisor/cgroup.procs"))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        let env: Vec<String> = std::fs::read(format!("/proc/{pid}/environ"))
            .unwrap()
            .split(|b| *b == 0)
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .collect();
        for want in [
            "OMP_NUM_THREADS=2",
            "RAYON_NUM_THREADS=2",
            "TOKIO_WORKER_THREADS=2",
            "CARGO_BUILD_JOBS=2",
            "MAKEFLAGS=-j2",
        ] {
            assert!(
                env.iter().any(|v| v == want),
                "{id} missing {want}: {env:?}"
            );
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let allowed = farmd::cpuset::parse(
            status
                .lines()
                .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
                .unwrap(),
        )
        .unwrap();
        (root, allowed)
    };
    let (root_a, allowed_a) = payload(&a);
    assert_eq!(
        std::fs::read_to_string(format!("{root_a}/cpuset.cpus"))
            .unwrap()
            .trim(),
        "",
        "default job was pinned"
    );
    let (root_b, allowed_b) = payload(&b);
    let set = farmd::cpuset::parse(
        &std::fs::read_to_string(format!("{root_b}/cpuset.cpus.effective")).unwrap(),
    )
    .unwrap();
    assert_eq!(set.len(), 2, "{b}: {set:?}");
    assert_eq!(allowed_b, set, "{b} payload affinity");
    println!(
        "MEASURED governed 1500 millicores: default affinity {} CPUs no set, pinned {set:?}",
        allowed_a.len()
    );
    f.presence(r#"{"state":"present"}"#);
    wait_until("shed", || (f.governor()["cpu_percent"] == 50).then_some(()));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        std::fs::read_to_string(format!("{cg}/cpu.max"))
            .unwrap()
            .trim(),
        "200000 100000"
    );
    for id in [&a, &b] {
        assert_eq!(
            std::fs::read_to_string(format!("{cg}/job-{id}-g1/supervisor/cgroup.freeze"))
                .unwrap()
                .trim(),
            "0",
            "devserver return throttles, never freezes"
        );
    }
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
    let _serial = serial();
    if !scope_available(false) {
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
            spec("hog", "hog", 500, 128 << 20, 32 << 20),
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
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(oom > 0, "{done}");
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
    let _serial = serial();
    if !scope_available(false) {
        return;
    }
    let mut f = Farm::new("desktop", false);
    // The heartbeat is a setsid child that migrates into a nested
    // sibling of the payload leaf, as a delegated dagrun does: freeze
    // or kill aimed at the leaf alone would leave it running.
    let heart = script(&f, "heart.py", "import os,sys,time\nif os.fork()==0:\n os.setsid()\n nested=os.path.join(os.environ['DAGRUN_DELEGATED_CGROUP'],'nested-run-1')\n os.mkdir(nested)\n open(os.path.join(nested,'cgroup.procs'),'w').write(str(os.getpid()))\n n=0\n while True:\n  n+=1\n  open(os.path.join(sys.argv[1],'heart'),'w').write(str(n))\n  time.sleep(0.05)\ntime.sleep(120)\n");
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
            spec("h", "heart", 500, 128 << 20, 32 << 20),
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
    let root = format!(
        "{}/job-{j}-g1",
        f.governor()["jobs_cgroup"].as_str().unwrap()
    );
    assert!(PathBuf::from(format!("{root}/nested-run-1")).exists());
    f.call(&f.me.clone(), "cancel", json!({"job_id": j}))
        .unwrap();
    let done = f.wait_state(&j, &["aborted"]);
    assert!(
        done["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("populated=0: true"),
        "{done}"
    );
    // The empty nested run does not leak the job root.
    wait_until("job root removed", || {
        (!PathBuf::from(&root).exists()).then_some(())
    });
}

#[test]
fn unix_ping_tokens_units_and_network() {
    let mut f = Farm::new("unix", true);
    let ping = f.call(&f.w1.clone(), "ping", json!({})).unwrap().0;
    assert_eq!(
        (ping["id"].as_str(), ping["role"].as_str()),
        (Some("w1"), Some("worker"))
    );
    let sock = script(&f, "sock.py", "import socket\nfor n,d in [('IP',socket.AF_INET),('VSOCK',socket.AF_VSOCK),('NETLINK',socket.AF_NETLINK),('UNIX',socket.AF_UNIX)]:\n try:\n  socket.socket(d); print(f'{n}-ALLOWED')\n except OSError as e: print(f'{n}-BLOCKED {e.errno}')\n");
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
    let log = String::from_utf8_lossy(&log).into_owned();
    for want in [
        "IP-BLOCKED 1",
        "VSOCK-BLOCKED 1",
        "NETLINK-BLOCKED 1",
        "UNIX-ALLOWED",
    ] {
        assert!(log.contains(want), "{want} in {log}");
    }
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
fn memory_grows_inside_declaration_after_shed() {
    let _serial = serial();
    if !scope_available(false) {
        return;
    }
    let mut f = Farm::new("grow", false);
    // 272 MiB of payload: past the 256 MiB floor of the 512 MiB
    // config, so the shed aggregate must honour the declaration,
    // with room for what else the declaration charges -- measured,
    // the pinned fuse2fs daemon alone holds about 36 MiB RSS (its
    // 32 MB disk cache) inside the job root, against about 2 MiB
    // for the older system stack, and 300 MiB of payload OOMed.
    let s = script(&f, "grow.py", "import os,sys,time\nw=sys.argv[1]\na=bytearray(64*1024*1024)\nfor i in range(0,len(a),4096): a[i]=1\nopen(os.path.join(w,'ready'),'w').write('1')\nwhile not os.path.exists(os.path.join(w,'go')): time.sleep(0.05)\nb=bytearray(208*1024*1024)\nfor i in range(0,len(b),4096): b[i]=1\nprint(f'GREW {len(a)+len(b)}',flush=True)\n");
    let profiles = json!({"grow": {"argv": ["python3", s, "{work}"], "classes": ["ci"]}});
    f.presence(r#"{"state":"idle","idle_secs":999}"#);
    f.start_worker(governed_cfg(
        &f,
        "devserver",
        profiles,
        json!({"cpu_ceiling_percent": 100, "memory_ceiling_percent": 100, "ramp_step_percent": 50}),
    ));
    wait_until("ceiling", || {
        (f.governor()["cpu_percent"] == 100).then_some(())
    });
    let j = f
        .call(
            &f.me.clone(),
            "submit",
            spec("g", "grow", 500, 384 << 20, 32 << 20),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let work = std::fs::canonicalize(&f.dir)
        .unwrap()
        .join(format!("w-state/attempts/{j}-g1/work"));
    wait_until("resident 64MiB", || {
        work.join("ready").exists().then_some(())
    });
    f.presence(r#"{"state":"present"}"#);
    wait_until("shed", || {
        (f.governor()["cpu_percent"] == 50 && f.governor()["memory_shedding"] == true).then_some(())
    });
    let cg = f.governor()["jobs_cgroup"].as_str().unwrap().to_string();
    let read = |n: &str| -> u64 {
        std::fs::read_to_string(format!("{cg}/{n}"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    println!(
        "MEASURED shed: memory.max={} memory.high={} declared={}",
        read("memory.max"),
        read("memory.high"),
        384u64 << 20
    );
    assert!(
        read("memory.max") >= 384 << 20,
        "aggregate cap below declaration"
    );
    assert!(
        read("memory.high") >= 384 << 20,
        "high below declaration stalls anon"
    );
    std::fs::write(work.join("go"), "1").unwrap();
    let done = f.wait_state(&j, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(
        done["job"]["state"], "succeeded",
        "growth inside declaration OOMed: {done}"
    );
}

#[test]
fn killed_worker_disk_job_successor_claims() {
    let _serial = serial();
    if !scope_available(false) {
        return;
    }
    let mut f = Farm::new("successor", false);
    let long = script(&f, "long.py", "import time\ntime.sleep(60)\n");
    let quick = script(&f, "quick.py", "print('quick')\n");
    let profiles = json!({
        "long": {"argv": ["python3", long], "classes": ["ci"]},
        "quick": {"argv": ["python3", quick], "classes": ["ci"]}});
    let cfg = governed_cfg(
        &f,
        "devserver",
        profiles,
        json!({"cpu_floor_percent": 100, "cpu_ceiling_percent": 100,
               "memory_floor_percent": 100, "memory_ceiling_percent": 100}),
    );
    f.start_worker(cfg.clone());
    let j = f
        .call(
            &f.me.clone(),
            "submit",
            spec("l", "long", 500, 128 << 20, 32 << 20),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    f.wait_state(&j, &["running"]);
    let scope = f.governor()["cgroup"].as_str().unwrap().to_string();
    // The storage daemon is in the job, not the supervisor.
    let storage = format!("{scope}/jobs/job-{j}-g1/storage/cgroup.procs");
    wait_until("fuse in storage leaf", || {
        (!std::fs::read_to_string(&storage)
            .unwrap_or_default()
            .trim()
            .is_empty())
        .then_some(())
    });
    println!("MEASURED fuse daemon in {storage}");
    let daemon = std::fs::read_to_string(&storage)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let work = std::fs::canonicalize(&f.dir)
        .unwrap()
        .join(format!("w-state/attempts/{j}-g1/work"));
    let mounted = |work: &PathBuf| {
        std::fs::read_to_string("/proc/self/mountinfo")
            .unwrap_or_default()
            .lines()
            .any(|l| {
                l.split_whitespace()
                    .nth(4)
                    .is_some_and(|m| std::path::Path::new(m) == work)
            })
    };
    assert!(mounted(&work), "the disk image is mounted");
    // Kill the whole scope and let systemd reap it, the `--collect`
    // crash path: the scope is gone and only the stale FUSE mount
    // remains for the successor to detach.
    std::fs::write(format!("{scope}/cgroup.kill"), "1").unwrap();
    if let Some(mut w) = f.worker.take() {
        let _ = w.kill();
        let _ = w.wait();
    }
    fn rmdir_tree(p: &PathBuf) {
        if let Ok(es) = std::fs::read_dir(p) {
            for e in es.flatten() {
                if e.path().is_dir() {
                    rmdir_tree(&e.path());
                }
            }
        }
        let _ = std::fs::remove_dir(p);
    }
    wait_until("scope empty", || {
        (!PathBuf::from(&scope).exists()
            || std::fs::read_to_string(format!("{scope}/cgroup.events"))
                .unwrap_or_default()
                .contains("populated 0"))
        .then_some(())
    });
    rmdir_tree(&PathBuf::from(format!("{scope}/jobs")));
    rmdir_tree(&PathBuf::from(format!("{scope}/supervisor")));
    let unit = scope.rsplit('/').next().unwrap().to_string();
    let _ = Command::new("systemctl")
        .args(["--user", "stop", &unit])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    wait_until("scope reaped", || {
        (!PathBuf::from(&scope).exists()).then_some(())
    });
    assert!(
        mounted(&work),
        "stale mount survives the scope, or this test is vacuous"
    );
    f.start_worker(cfg);
    assert!(
        !PathBuf::from(format!("/proc/{daemon}")).exists()
            || !std::fs::read_to_string(format!("/proc/{daemon}/cmdline"))
                .unwrap_or_default()
                .contains("fuse2fs"),
        "predecessor storage daemon {daemon} still alive"
    );
    assert!(!mounted(&work), "stale mount not detached by successor");
    let j2 = f
        .call(
            &f.me.clone(),
            "submit",
            spec("q", "quick", 500, 128 << 20, 32 << 20),
        )
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = f.wait_state(&j2, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(
        done["job"]["state"],
        "succeeded",
        "successor refused or failed: {done}; worker err: {}",
        std::fs::read_to_string(f.dir.join("w.err")).unwrap_or_default()
    );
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
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 1024*1024*1024u64,
        "profiles": profiles, "governor": gov})
    };
    let d = "a".repeat(64);
    // The refusal narrows: governed podman network none loads
    // (disk mechanism and all); every other container shape, and a
    // pids limit the root cannot hold beside the runtime, refuse.
    let boxed = |ex: Value, extra: Value| {
        let mut p = json!({"argv": ["/bin/true"], "classes": ["ci"], "executor": ex});
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        json!({"c": p})
    };
    let gov = json!({"profile": "desktop", "disk_quota": "ext4-image"});
    let img = format!("x/y@sha256:{d}");
    assert!(load(base(
        boxed(json!({"kind": "podman", "image": img}), json!({})),
        gov.clone()
    ))
    .is_ok());
    for (profiles, g, why) in [
        (
            boxed(json!({"kind": "docker", "image": img}), json!({})),
            gov.clone(),
            "governor-container-nesting-unproven",
        ),
        (
            boxed(
                json!({"kind": "oci-runner", "image": img, "binary": "/bin/true"}),
                json!({}),
            ),
            gov.clone(),
            "governor-container-nesting-unproven",
        ),
        (
            boxed(
                json!({"kind": "podman", "image": img}),
                json!({"network": "egress"}),
            ),
            gov.clone(),
            "governor-container-network-unproven",
        ),
        (
            boxed(
                json!({"kind": "podman", "image": img}),
                json!({"network": "host"}),
            ),
            gov.clone(),
            "governor-container-network-unproven",
        ),
        (
            boxed(
                json!({"kind": "podman", "image": img, "pids": 65}),
                json!({}),
            ),
            json!({"profile": "desktop", "disk_quota": "ext4-image", "pids_per_job": 128}),
            "governor-container-pids-over-root",
        ),
    ] {
        let e = load(base(profiles, g)).unwrap_err();
        assert!(e.starts_with(why), "{why}: {e}");
    }
    // Exactly at the root minus the runtime headroom loads.
    assert!(load(base(
        boxed(
            json!({"kind": "podman", "image": img, "pids": 64}),
            json!({})
        ),
        json!({"profile": "desktop", "disk_quota": "ext4-image", "pids_per_job": 128}),
    ))
    .is_ok());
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
    let e = load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"]}}),
        json!({"profile": "desktop"}),
    ))
    .unwrap_err();
    assert!(e.starts_with("disk-quota-unenforceable"), "{e}");
    assert!(load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"]}}),
        json!({"profile": "desktop", "disk_quota": "ext4-image"})
    ))
    .is_ok());
    // A governed host profile may opt into a cpuset; without the
    // opt-in no scope is asked for the controller.
    let cfg = load(base(
        json!({"c": {"argv": ["/bin/true"], "classes": ["ci"], "cpuset": true}}),
        json!({"profile": "desktop", "disk_quota": "ext4-image"}),
    ))
    .unwrap();
    assert!(cfg.profiles["c"].cpuset && cfg.cpuset_wanted());
    // Unit templates: a custom socket's own parent, values quoted.
    let out = Command::new(BIN)
        .args([
            "unit-templates",
            "--socket",
            "/run/my dir/f.sock",
            "--ssh-host",
            "h$1",
        ])
        .output()
        .unwrap();
    let units = String::from_utf8_lossy(&out.stdout);
    assert!(
        units.contains("install -d -m 700 \"/run/my dir\""),
        "{units}"
    );
    assert!(units.contains("\"h$$1\""), "{units}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn admission_refusals_requeue_without_consuming_an_attempt() {
    // No worker process: claim as w1 by hand, refuse admission twice
    // (a shed between advertise and admission, twice), then run it.
    // max_attempts is 1, so a refusal that consumed one would end it.
    let f = Farm::new("refused", false);
    let j = f
        .call(&f.me.clone(), "submit", spec("r", "check", 500, 0, 0))
        .unwrap()
        .0["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let ad = json!({"labels": [], "profiles": [{"name": "check", "classes": ["ci"]}],
        "allowed_submitters": [], "slots": 1, "cpus": 4,
        "memory_bytes": 512*1024*1024u64, "disk_bytes": 1024*1024*1024u64,
        "free_cpus": 4, "free_memory_bytes": 512*1024*1024u64,
        "free_disk_bytes": 1024*1024*1024u64, "running": 0, "vetoed": false,
        "can_claim": true, "cpu_millicores": 4000, "free_cpu_millicores": 4000});
    for generation in 1..=2 {
        let grant = f.call(&f.w1.clone(), "claim", json!({"ad": ad})).unwrap().0;
        assert_eq!(grant["generation"], generation, "{grant}");
        let done = f
            .call(
                &f.w1.clone(),
                "report",
                json!({"job_id": j, "generation": generation, "outcome": "refused",
                    "reason": "governor-shed: foreground returned", "exit_code": null,
                    "missing_outputs": []}),
            )
            .unwrap()
            .0;
        assert_eq!(done["job"]["state"], "queued", "{done}");
        // Only the newest refusal is kept, fencing generation included.
        assert_eq!(
            done["job"]["attempts"].as_array().unwrap().len(),
            1,
            "{done}"
        );
        assert_eq!(done["job"]["attempts"][0]["generation"], generation);
    }
    let grant = f.call(&f.w1.clone(), "claim", json!({"ad": ad})).unwrap().0;
    assert_eq!(grant["generation"], 3, "{grant}");
    let done = f
        .call(
            &f.w1.clone(),
            "report",
            json!({"job_id": j, "generation": 3, "outcome": "succeeded",
                "reason": "exit 0", "exit_code": 0, "missing_outputs": []}),
        )
        .unwrap()
        .0;
    assert_eq!(done["job"]["state"], "succeeded", "{done}");
}

/// Printed units, parsed as units and sections rather than searched
/// as substrings: a start-limit key in the wrong section contains
/// exactly the same substring as one in the right section, and
/// systemd ignored `StartLimitIntervalSec` in `[Service]` (the
/// burst there is a legacy key it still accepts) while the runbook
/// promised a brake that could not trip. The token default is
/// pinned here too: credentials are state, not synced config.
#[test]
fn unit_templates_start_limits_in_unit_and_token_in_state() {
    let out = Command::new(BIN).arg("unit-templates").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    // (unit, [(section, [(key, value)])]) in printed order.
    let mut units = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# farmd-") {
            let name = rest.split_whitespace().next().unwrap();
            units.push((format!("farmd-{name}"), Vec::new()));
        } else if line.starts_with('[') && line.ends_with(']') {
            units
                .last_mut()
                .unwrap()
                .1
                .push((line[1..line.len() - 1].to_string(), Vec::new()));
        } else if !line.is_empty() && !line.starts_with('#') {
            let (k, v) = line.split_once('=').unwrap();
            units
                .last_mut()
                .unwrap()
                .1
                .last_mut()
                .unwrap()
                .1
                .push((k.to_string(), v.to_string()));
        }
    }
    let names: Vec<&str> = units.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "farmd-server.service",
            "farmd-tunnel.service",
            "farmd-worker.service"
        ],
        "{text}"
    );
    let get = |unit: &str, section: &str, key: &str| -> Vec<String> {
        units
            .iter()
            .find(|(n, _)| n == unit)
            .unwrap()
            .1
            .iter()
            .filter(|(s, _)| s == section)
            .flat_map(|(_, kv)| kv.iter())
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .collect()
    };
    for (unit, interval, burst) in [
        ("farmd-server.service", "60", Some("10")),
        ("farmd-tunnel.service", "0", None),
        ("farmd-worker.service", "60", Some("10")),
    ] {
        assert_eq!(
            get(unit, "Unit", "StartLimitIntervalSec"),
            [interval],
            "{unit}:\n{text}"
        );
        assert_eq!(
            get(unit, "Unit", "StartLimitBurst"),
            burst.map(str::to_string).into_iter().collect::<Vec<_>>(),
            "{unit}:\n{text}"
        );
        let service: Vec<&str> = units
            .iter()
            .find(|(n, _)| n == unit)
            .unwrap()
            .1
            .iter()
            .filter(|(s, _)| s == "Service")
            .flat_map(|(_, kv)| kv.iter())
            .map(|(k, _)| k.as_str())
            .collect();
        assert!(
            !service.iter().any(|k| k.starts_with("StartLimit")),
            "{unit} [Service] {service:?}:\n{text}"
        );
    }
    let exec = get("farmd-worker.service", "Service", "ExecStart");
    assert_eq!(exec.len(), 1, "{text}");
    assert!(
        exec[0].contains("--token-file \"%h/.local/state/farmd/credentials/worker.token\"")
            && exec[0].contains("--config \"%h/.config/farmd/worker.json\""),
        "token in state, non-secret config in config: {exec:?}"
    );
    assert!(!text.contains(".config/farmd/worker.token"), "{text}");
}
