//! Per-job container proof (#3008 job-farm-prototype): a locally built
//! scratch image (no pull, isolated Podman storage) run by pinned digest
//! through a real farm, custody on cancel/timeout, named negatives, a
//! fake-Docker CLI contract (Docker is unproven live), and doctor.
//! Skips by name where Podman or a C compiler is absent.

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
    server: Option<Child>,
    addr: String,
    key: String,
    tokens: BTreeMap<String, String>,
    workers: Vec<Child>,
}
impl Drop for Farm {
    fn drop(&mut self) {
        for c in &mut self.workers {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(c) = &mut self.server {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Rootless overlay files carry mapped uids; unshare removes them.
        let _ = Command::new("podman")
            .args(["unshare", "rm", "-rf"])
            .arg(&self.dir)
            .env_remove("CONTAINERS_STORAGE_CONF")
            .env_remove("CONTAINERS_CONF_OVERRIDE")
            .status();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn wait_until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "hang backstop: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
impl Farm {
    fn new(name: &str) -> Farm {
        let base = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let dir = Path::new(&base).join(format!(
            "farmd-box-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut farm = Farm {
            dir,
            server: None,
            addr: String::new(),
            key: String::new(),
            tokens: BTreeMap::new(),
            workers: vec![],
        };
        for (id, role) in [("me", "submitter"), ("w1", "worker")] {
            let out = Command::new(BIN)
                .args(["token", "mint", "--state"])
                .arg(farm.dir.join("state"))
                .args(["--id", id, "--role", role])
                .output()
                .unwrap();
            assert!(out.status.success());
            let token = String::from_utf8(out.stdout).unwrap().trim().to_string();
            let f = farm.dir.join(format!("{id}.token"));
            std::fs::write(&f, &token).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
            farm.tokens.insert(id.into(), token);
        }
        let err = std::fs::File::create(farm.dir.join("server.err")).unwrap();
        let mut child = Command::new(BIN)
            .args(["serve", "--state"])
            .arg(farm.dir.join("state"))
            .args(["--listen", "127.0.0.1:0", "--lease-ms", "8000"])
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        farm.addr = v["listening"].as_str().unwrap().into();
        farm.key = v["server_key"].as_str().unwrap().into();
        farm.server = Some(child);
        farm
    }
    fn call(&self, verb: &str, body: Value) -> Value {
        farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens["me"]),
            verb,
            body,
            &[],
        )
        .unwrap()
        .0
    }
    fn config(&self, profiles: Value) -> PathBuf {
        let cfg = json!({"state_dir": self.dir.join("w1-state"), "slots": 2, "cpus": 8,
            "memory_bytes": 8_000_000_000u64, "disk_bytes": 20_000_000_000u64,
            "poll_ms": 50, "renew_ms": 100, "profiles": profiles});
        let f = self.dir.join("w1.json");
        std::fs::write(&f, cfg.to_string()).unwrap();
        f
    }
    fn worker(&mut self, profiles: Value) {
        let f = self.config(profiles);
        let c = self.spawn_worker(&f, None);
        self.workers.push(c);
    }
    fn spawn_worker(&self, f: &Path, cwd: Option<&Path>) -> Child {
        let err = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("w1.err"))
            .unwrap();
        let mut c = Command::new(BIN);
        c.args(["worker", "--config"])
            .arg(f)
            .args([
                "--server",
                &self.addr,
                "--server-key",
                &self.key,
                "--token-file",
            ])
            .arg(self.dir.join("w1.token"))
            .stderr(err);
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        // Ambient runtime env is a test's explicit subject or absent.
        clean_env(&mut c);
        // A proxy environment the worker must never pass to a job:
        // Podman copies it in by default, networkless included.
        for k in ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"] {
            c.env(k, "http://user:secret@proxy.invalid:8080");
        }
        c.env("NO_PROXY", "internal.invalid")
            .env("no_proxy", "internal.invalid");
        c.spawn().unwrap()
    }
    fn submit(&self, key: &str, profile: &str, timeout: u64) -> String {
        self.submit_milli(key, profile, timeout, 1000)
    }
    fn submit_milli(&self, key: &str, profile: &str, timeout: u64, milli: u64) -> String {
        self.call(
            "submit",
            json!({"idempotency_key": key, "label": key, "class": "ci", "profile": profile,
                "input": {"kind": "none"},
                "resources": {"cpus": milli.div_ceil(1000), "cpu_millicores": milli,
                    "memory_bytes": 67_108_864u64, "disk_bytes": 0, "exclusive": false},
                "requirements": [], "timeout_secs": timeout, "max_attempts": 1, "outputs": ["out.txt"]}),
        )["job"]["id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn out_text(&self, id: &str, s: &Value) -> String {
        let (_, bytes) = farmd::request(
            &self.addr,
            &self.key,
            Some(&self.tokens["me"]),
            "get-blob",
            json!({"job_id": id, "sha256": s["job"]["artifacts"][0]["sha256"]}),
            &[],
        )
        .unwrap();
        String::from_utf8(bytes).unwrap()
    }
    fn wait_state(&self, id: &str, states: &[&str]) -> Value {
        wait_until(&format!("{id} in {states:?}"), || {
            let s = self.call("status", json!({"job_id": id}));
            states.contains(&s["job"]["state"].as_str()?).then_some(s)
        })
    }
}
fn profile(argv: Vec<String>, executor: Value) -> Value {
    json!({"argv": argv, "classes": ["ci"], "executor": executor})
}
fn pinned(mut p: Value) -> Value {
    p["cpuset"] = json!(true);
    p
}
fn run(cmd: &mut Command) -> std::process::Output {
    clean_env(cmd).output().unwrap()
}

const GUEST: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <net/if.h>
#include <sys/wait.h>
static void dump(FILE *f, const char *dir, const char *name) {
    char path[640], buf[256] = "unreadable";
    snprintf(path, sizeof path, "%s/%s", dir, name);
    FILE *g = fopen(path, "r");
    if (g) { if (!fgets(buf, sizeof buf, g)) strcpy(buf, "empty"); fclose(g); }
    buf[strcspn(buf, "\n")] = 0;
    fprintf(f, "%s=%s\n", name, buf);
}
int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "long")) {
        FILE *f = fopen("/work/started", "w"); fputs("1", f); fclose(f);
        for (;;) sleep(60);
    }
    if (argc > 1 && !strcmp(argv[1], "nproc")) {
        /* The container's own cgroup: its private root, or the path
           /proc/self/cgroup names where the namespace is shared. */
        char dir[512] = "/sys/fs/cgroup", line[512] = "";
        FILE *c = fopen("/proc/self/cgroup", "r");
        if (c && fgets(line, sizeof line, c) && !strncmp(line, "0::", 3)) {
            line[strcspn(line, "\n")] = 0;
            if (strcmp(line + 3, "/")) snprintf(dir, sizeof dir, "/sys/fs/cgroup%s", line + 3);
        }
        if (c) fclose(c);
        char probe[640]; snprintf(probe, sizeof probe, "%s/cpu.max", dir);
        if (access(probe, R_OK)) strcpy(dir, "/sys/fs/cgroup");
        FILE *f = fopen("/work/out.txt", "w");
        dump(f, dir, "cpu.max"); dump(f, dir, "cpuset.cpus");
        dump(f, dir, "cpuset.cpus.effective");
        fprintf(f, "OMP_NUM_THREADS=%s\nRAYON_NUM_THREADS=%s\n"
                   "TOKIO_WORKER_THREADS=%s\nCARGO_BUILD_JOBS=%s\nMAKEFLAGS=%s\n",
            getenv("OMP_NUM_THREADS") ?: "unset", getenv("RAYON_NUM_THREADS") ?: "unset",
            getenv("TOKIO_WORKER_THREADS") ?: "unset", getenv("CARGO_BUILD_JOBS") ?: "unset",
            getenv("MAKEFLAGS") ?: "unset");
        fprintf(f, "proxy=%s\nhosts=%d\n",
            (getenv("http_proxy") || getenv("HTTP_PROXY") || getenv("https_proxy") ||
             getenv("HTTPS_PROXY") || getenv("NO_PROXY") || getenv("no_proxy"))
                ? "set" : "unset",
            access("/etc/hosts", F_OK) == 0);
        fputs("nproc=", f); fflush(f);
        if (!fork()) { dup2(fileno(f), 1); execl("/nproc", "nproc", (char *)0); _exit(127); }
        int st = 0; wait(&st); fclose(f);
        return WIFEXITED(st) && !WEXITSTATUS(st) ? 0 : 3;
    }
    char ifs[256] = "";
    struct if_nameindex *ix = if_nameindex();
    if (ix) { for (int i = 0; ix[i].if_index; i++) { strcat(ifs, ix[i].if_name); strcat(ifs, ","); } }
    FILE *ro = fopen("/checkout/escape", "w");
    FILE *f = fopen("/work/out.txt", "w");
    fprintf(f, "planted=%d socket=%d checkout_writable=%d ifs=%s\n",
        access(argv[2], F_OK) == 0, access(argv[3], F_OK) == 0, ro != 0, ifs);
    fclose(f); puts("guest-log"); return 0;
}
"#;

/// The host's real `nproc`, copied into the scratch image: the
/// container proof runs the binary a build tool would, not a probe
/// farmd wrote to agree with itself.
fn host_nproc() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join("nproc"))
        .find(|p| p.is_file())
}

/// Build a scratch image locally; None (with the reason printed) where
/// Podman, a compiler, or rootless builds are unavailable. No pull.
fn scratch_image(dir: &Path, storage: &Path) -> Option<String> {
    let ctx = dir.join("ctx");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::write(dir.join("guest.c"), GUEST).unwrap();
    let cc = run(Command::new("cc")
        .args(["-O2", "-o"])
        .arg(ctx.join("guest"))
        .arg(dir.join("guest.c")));
    if !cc.status.success() {
        eprintln!(
            "SKIP container proof: cc: {}",
            String::from_utf8_lossy(&cc.stderr)
        );
        return None;
    }
    // Dynamically linked guest (and nproc where the host has one)
    // plus their loader and libc, at host paths.
    if let Some(n) = host_nproc() {
        std::fs::copy(&n, ctx.join("nproc")).unwrap();
    }
    for bin in ["guest", "nproc"] {
        if !ctx.join(bin).exists() {
            continue;
        }
        let ldd = run(Command::new("ldd").arg(ctx.join(bin)));
        for word in String::from_utf8_lossy(&ldd.stdout).split_whitespace() {
            if word.starts_with('/') {
                let dst = ctx.join(word.trim_start_matches('/'));
                std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
                std::fs::copy(word, &dst).unwrap();
            }
        }
    }
    std::fs::write(ctx.join("Containerfile"), "FROM scratch\nCOPY . /\n").unwrap();
    let podman = |args: &[&str]| {
        let mut c = Command::new("podman");
        c.arg("--root")
            .arg(storage.join("root"))
            .arg("--runroot")
            .arg(storage.join("run"))
            .args(args);
        run(&mut c)
    };
    let b = {
        let mut c = Command::new("podman");
        c.arg("--root")
            .arg(storage.join("root"))
            .arg("--runroot")
            .arg(storage.join("run"))
            .args(["build", "-q", "-t", "localhost/farmd-guest"])
            .arg(&ctx);
        run(&mut c)
    };
    if !b.status.success() {
        eprintln!(
            "SKIP container proof: podman build: {}",
            String::from_utf8_lossy(&b.stderr)
        );
        return None;
    }
    let d = podman(&[
        "image",
        "inspect",
        "localhost/farmd-guest",
        "--format",
        "{{.Digest}}",
    ]);
    let digest = String::from_utf8(d.stdout).unwrap().trim().to_string();
    assert!(digest.starts_with("sha256:"), "{digest}");
    Some(format!("localhost/farmd-guest@{digest}"))
}

fn containers_left(storage: &Path) -> String {
    let mut c = Command::new("podman");
    c.arg("--root")
        .arg(storage.join("root"))
        .arg("--runroot")
        .arg(storage.join("run"))
        .args(["ps", "-a", "--format", "{{.ID}} {{.Image}}"]);
    String::from_utf8(run(&mut c).stdout)
        .unwrap()
        .trim()
        .to_string()
}

/// Controllers the real Podman reports for this storage, from the
/// same `info --format json` call (and `host.cgroupControllers`
/// field) farmd's preflight reads. A probe failure is a test
/// failure, not a skip: the boxed job already ran through it.
fn podman_controllers(storage: &Path) -> Vec<String> {
    let mut c = Command::new("podman");
    c.arg("--root")
        .arg(storage.join("root"))
        .arg("--runroot")
        .arg(storage.join("run"))
        .args(["info", "--format", "json"]);
    let out = run(&mut c);
    assert!(
        out.status.success(),
        "podman info: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).expect("podman info is not JSON");
    v["host"]["cgroupControllers"]
        .as_array()
        .expect("podman info lacks host.cgroupControllers")
        .iter()
        .map(|x| x.as_str().expect("controller not a string").to_string())
        .collect()
}

#[test]
fn podman_job_custody_and_negatives() {
    if Command::new("podman").arg("--version").output().is_err() {
        eprintln!("SKIP container proof: no podman");
        return;
    }
    let mut farm = Farm::new("podman");
    let storage = farm.dir.join("storage");
    let Some(image) = scratch_image(&farm.dir, &storage) else {
        return;
    };
    let planted = farm.dir.join("planted-secret.txt");
    std::fs::write(&planted, "host only").unwrap();
    let sock = farm.dir.join("runtime.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let ex =
        |img: &str| json!({"kind": "podman", "image": img, "pids": 32, "storage_root": storage});
    let argv = |mode: &str| {
        vec![
            "/guest".into(),
            mode.into(),
            planted.to_string_lossy().into_owned(),
            sock.to_string_lossy().into_owned(),
        ]
    };
    let missing = format!("localhost/absent@sha256:{}", "0".repeat(64));
    // A deterministic OCI runner stand-in: inspect works, jobs refuse.
    let oci = farm.dir.join("oci-runner");
    std::fs::write(
        &oci,
        "#!/bin/sh\necho 'reference: pinned'\necho 'digest: sha256:x'\n",
    )
    .unwrap();
    std::fs::set_permissions(&oci, std::fs::Permissions::from_mode(0o755)).unwrap();
    farm.worker(json!({
        "boxed": profile(argv("quick"), ex(&image)),
        "long": profile(argv("long"), ex(&image)),
        "nproc": profile(argv("nproc"), ex(&image)),
        "nproc-pinned": pinned(profile(argv("nproc"), ex(&image))),
        "missing": profile(argv("quick"), ex(&missing)),
        "absent": profile(argv("quick"), json!({"kind": "podman", "image": image,
            "binary": "/nonexistent/podman", "storage_root": storage})),
        "ocirunner": profile(argv("quick"), json!({"kind": "oci-runner", "image": image,
            "binary": oci.to_string_lossy()})),
    }));

    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let art = &s["job"]["artifacts"][0];
    assert_eq!(art["path"], "out.txt");
    let (_, bytes) = farmd::request(
        &farm.addr,
        &farm.key,
        Some(&farm.tokens["me"]),
        "get-blob",
        json!({"job_id": id, "sha256": art["sha256"]}),
        &[],
    )
    .unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert_eq!(farmd::sha256_hex(&bytes), art["sha256"].as_str().unwrap());
    assert!(
        text.contains("planted=0 socket=0 checkout_writable=0"),
        "{text}"
    );
    assert!(!text.contains("eth"), "network interface present: {text}");
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");

    // Fractional CPU inside a real container. Default: the quota
    // bounds CPU time and the thread caps name the ceil width, while
    // nproc is free to report the host (printed, not asserted: an
    // ancestor set may already be narrow). Opted in, the cpuset
    // makes the host's own nproc report that width, not this box.
    // 1500 millicores needs two allowed CPUs to mean anything; 500
    // proves a fraction never reports zero or two. The pinned cases
    // run only where the runtime reports `cpuset`: a cgroup that
    // delegates only memory/cpu/pids (dagrun's per-step scope, #28
    // delegated-cpuset) makes farmd rightly refuse an opted-in
    // profile by name, and `limits_error` is not relaxed to suit
    // the gate. The fake-CLI tests prove that refusal and the
    // no-cpuset default; here the default case and everything
    // after it run either way, so a missing controller costs only
    // the pinned proof, never the custody and negative cases.
    if host_nproc().is_some() {
        let pool = farmd::cpuset::allowed().unwrap().len();
        let mut cases = vec![if pool >= 2 {
            ("nproc", 1500u64, 2usize)
        } else {
            ("nproc", 500, 1)
        }];
        let controllers = podman_controllers(&storage);
        if controllers.iter().any(|c| c == "cpuset") {
            cases.push(("nproc-pinned", 500, 1));
            if pool >= 2 {
                cases.push(("nproc-pinned", 1500, 2));
            } else {
                eprintln!("SKIP container nproc-pinned 1500: only {pool} allowed CPU");
            }
        } else {
            eprintln!(
                "SKIP container nproc-pinned 500/1500: runtime-controllers-missing: \
                 podman cgroup controllers {controllers:?} lack [\"cpuset\"]"
            );
        }
        for (prof, milli, width) in cases {
            let id = farm.submit_milli(&format!("{prof}{milli}"), prof, 60, milli);
            let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
            assert_eq!(s["job"]["state"], "succeeded", "{milli}: {s}");
            let text = farm.out_text(&id, &s);
            println!("MEASURED container {prof} {milli} millicores: {text:?}");
            let field = |k: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(k))
                    .unwrap_or_else(|| panic!("{k} missing in {text:?}"))
                    .trim()
                    .to_string()
            };
            for k in [
                "OMP_NUM_THREADS=",
                "RAYON_NUM_THREADS=",
                "TOKIO_WORKER_THREADS=",
                "CARGO_BUILD_JOBS=",
            ] {
                assert_eq!(field(k), width.to_string(), "{prof} {milli} {k}: {text}");
            }
            assert_eq!(
                field("MAKEFLAGS="),
                format!("-j{width}"),
                "{prof} {milli}: {text}"
            );
            // The worker ran under a credential-bearing proxy env
            // (see spawn_worker); a networkless job sees none of it
            // and no copied host /etc/hosts (the scratch image
            // carries none of its own).
            assert_eq!(field("proxy="), "unset", "{prof} {milli}: {text}");
            assert_eq!(field("hosts="), "0", "{prof} {milli}: {text}");
            if prof == "nproc-pinned" {
                assert_eq!(field("nproc="), width.to_string(), "{milli}: {text}");
                let set = farmd::cpuset::parse(&field("cpuset.cpus.effective="))
                    .unwrap_or_else(|| panic!("cpuset in {text:?}"));
                assert_eq!(set.len(), width, "{milli}: {text}");
            }
            let quota: Vec<u64> = field("cpu.max=")
                .split_whitespace()
                .map(|v| v.parse().unwrap_or_else(|_| panic!("cpu.max in {text:?}")))
                .collect();
            assert_eq!(
                quota[0] * 1000,
                milli * quota[1],
                "{milli}: quota beside the set: {text}"
            );
        }
        assert_eq!(containers_left(&storage), "");
    } else {
        eprintln!("SKIP container nproc: no nproc on PATH");
    }

    for (key, why) in [
        ("missing", "image-absent"),
        ("absent", "runtime-absent"),
        ("ocirunner", "oci-runner-unenforced-limits"),
    ] {
        let id = farm.submit(key, key, 60);
        let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
        assert_eq!(s["job"]["state"], "could_not_run", "{key}: {s}");
        assert!(
            s["job"]["result_reason"]
                .as_str()
                .unwrap_or("")
                .contains(why)
                || s.to_string().contains(why),
            "{key} want {why}: {s}"
        );
    }

    // Timeout and cancel each remove the recorded container.
    let id = farm.submit("timeout", "long", 3);
    let s = farm.wait_state(&id, &["failed"]);
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("timeout"),
        "{s}"
    );
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");

    let id = farm.submit("cancel", "long", 600);
    wait_until("long container started", || {
        let attempts = farm.dir.join("w1-state/attempts");
        std::fs::read_dir(attempts)
            .ok()?
            .flatten()
            .any(|e| {
                e.path().join("work/started").exists()
                    && e.file_name().to_string_lossy().starts_with(&id)
            })
            .then_some(())
    });
    farm.call("cancel", json!({"job_id": id}));
    let s = farm.wait_state(&id, &["aborted"]);
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("recorded container"),
        "{s}"
    );
    assert!(
        s["job"]["result_reason"]
            .as_str()
            .unwrap()
            .contains("gone: true"),
        "{s}"
    );
    assert_eq!(containers_left(&storage), "");
    println!("podman proof image {image} output {text:?}");
}

/// A fake runtime CLI recording every argv: the contract farmd speaks,
/// not evidence about Docker or Podman. `mode` picks the lie it tells.
fn fake_docker(dir: &Path, name: &str, rootless: bool, image: &str) -> (PathBuf, PathBuf) {
    fake_cli(dir, name, if rootless { "ok" } else { "rootful" }, image)
}
fn fake_cli(dir: &Path, name: &str, mode: &str, image: &str) -> (PathBuf, PathBuf) {
    let log = dir.join(format!("{name}.log"));
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys
a, mode = sys.argv[1:], {mode:?}
open({log:?}, "a").write(json.dumps(a) + "\n")
e = {{k: os.environ.get(k) for k in (
    "DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG", "CONTAINER_HOST",
    "CONTAINER_CONNECTION", "CONTAINERS_CONF", "CONTAINERS_CONF_OVERRIDE",
    "CONTAINERS_STORAGE_CONF", "PODMAN_CONNECTIONS_CONF")}}
o = os.environ.get("CONTAINERS_CONF_OVERRIDE")
e["CONTAINERS_CONF_OVERRIDE_CONTENT"] = open(o).read() if o else None
open({log:?} + ".env", "a").write(json.dumps(e) + "\n")
if mode == "daemon-down" and a[:1] in (["rm"], ["container"], ["stop"], ["kill"]):
    print("Cannot connect to the Docker daemon", file=sys.stderr); sys.exit(1)
if a[:1] == ["info"] and mode.startswith("podman"):
    print(json.dumps({{"version": {{"Version": "0-fake"}},
        "host": {{"arch": "amd64", "cgroupVersion": "v2",
                 "cgroupControllers": ([] if mode == "podman-no-cpuset" else ["cpuset"]) + ["cpu", "memory"] + ([] if mode == "podman-no-pids" else ["pids"]),
                 "security": {{"rootless": True}}}},
        "store": {{"graphRoot": "/fake", "graphDriverName": "overlay"}}}}))
elif a[:1] == ["info"]:
    if mode == "helper":  # exits, leaving a helper holding stdout
        subprocess.Popen([sys.executable, "-c", "import time; time.sleep(8)"])
    opts = {{"rootful": [], "seccomp": ["name=seccomp,profile=rootless-hardened"]}}.get(mode, ["name=rootless"])
    print(json.dumps({{"ServerVersion": "0-fake", "Architecture": "x86_64",
        "DockerRootDir": "/fake", "Driver": "overlay2",
        "CgroupVersion": "1" if mode == "v1" else "2",
        "SecurityOptions": opts}}))
elif a[:2] == ["image", "inspect"]:
    print(json.dumps([{{"Id": "sha256:" + "b"*64,
        "Architecture": "" if mode == "empty-arch" else "amd64", "Os": "linux",
        "Digest": "sha256:" + "a"*64,
        "Config": {{"Volumes": {{"/data": {{}}}}}} if mode == "volumes" else {{}},
        "Size": 123, "RepoDigests": [{image:?}]}}]))
elif a[:1] == ["run"]:
    cid = a[a.index("--cidfile") + 1]
    open(cid, "w").write("c" * 64)
    work = [x for x in a if x.endswith(":/work:rw")][0][:-len(":/work:rw")]
    open(work + "/out.txt", "w").write("fake docker\n")
    print("fake-log")
elif a[:2] == ["container", "inspect"]:
    print('Error: No such container: ' + a[2], file=sys.stderr); sys.exit(1)
"#,
        log = log.to_string_lossy(),
        mode = mode,
        image = image
    );
    let p = dir.join(name);
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    (p, log)
}
fn calls(log: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn docker_fake_cli_contract_and_doctor() {
    // amd64 fake; on another arch the preflight rightly refuses.
    if std::env::consts::ARCH != "x86_64" {
        eprintln!("SKIP fake docker: arch {}", std::env::consts::ARCH);
        return;
    }
    let mut farm = Farm::new("docker");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_docker(&farm.dir, "docker", true, &image);
    let (rootful, _) = fake_docker(&farm.dir, "docker-rootful", false, &image);
    let profiles = json!({
        "boxed": profile(vec!["/guest".into(), "{work}".into(), "{checkout}".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(), "pids": 64})),
        "pinned": pinned(profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy(), "pids": 64}))),
        "rootful": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": rootful.to_string_lossy()})),
        "plain": profile(vec!["/bin/true".into()], json!({"kind": "host"})),
    });
    // Doctor before any worker: discovery, named gaps, no container.
    let cfg = farm.config(profiles.clone());
    let mut c = Command::new(BIN);
    c.args(["doctor", "--config"]).arg(&cfg);
    let out = clean_env(&mut c).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    // A rootful profile in the report means jobs cannot all run.
    assert!(!out.status.success(), "{text}");
    for want in [
        "executor docker",
        "rootless=true",
        "storage=/fake",
        "unproven live",
        "runtime-rootful",
        "present",
        "executor host",
        "never pulls",
    ] {
        assert!(text.contains(want), "doctor missing {want:?}:\n{text}");
    }
    farm.worker(profiles);
    let id = farm.submit_milli("boxed", "boxed", 60, 1500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let seen: Vec<Vec<String>> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let run = seen.iter().find(|c| c[0] == "run").expect("run call");
    let joined = run.join(" ");
    for want in [
        "--pull=never",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "no-new-privileges",
        "--cpus=1.500",
        "--memory=67108864",
        "--memory-swap=67108864",
        "--user=0:0",
        "--pids-limit=64",
        ":/work:rw",
        ":/checkout:ro",
        "--entrypoint /guest",
        "/work /checkout",
    ] {
        assert!(joined.contains(want), "run argv missing {want:?}: {joined}");
    }
    // Default off: no set at all beside the quota, and the thread
    // caps at ceil(1500/1000) instead.
    assert!(
        !joined.contains("--cpuset-cpus"),
        "default pinned: {joined}"
    );
    // Podman's flags are not Docker's.
    assert!(
        !joined.contains("--http-proxy") && !joined.contains("--no-hosts"),
        "{joined}"
    );
    for want in [
        "--env OMP_NUM_THREADS=2",
        "--env OPENBLAS_NUM_THREADS=2",
        "--env MKL_NUM_THREADS=2",
        "--env RAYON_NUM_THREADS=2",
        "--env TOKIO_WORKER_THREADS=2",
        "--env CARGO_BUILD_JOBS=2",
        "--env RUST_TEST_THREADS=2",
        "--env CMAKE_BUILD_PARALLEL_LEVEL=2",
        "--env GOMAXPROCS=2",
        "--env MAKEFLAGS=-j2",
    ] {
        assert!(joined.contains(want), "run argv missing {want:?}: {joined}");
    }
    for banned in [
        "sock",
        "--privileged",
        "token",
        "--network=host",
        "--pid=host",
    ] {
        assert!(
            !joined.contains(banned),
            "run argv carries {banned:?}: {joined}"
        );
    }
    assert!(
        seen.iter()
            .any(|c| c[0] == "rm" && c.contains(&"-v".to_string()) && c.contains(&"c".repeat(64))),
        "recorded ID never removed: {seen:?}"
    );
    // Opted in: the set beside the same quota and caps,
    // ceil(1500/1000) CPUs or the whole allowed pool on a one-CPU host.
    let id = farm.submit_milli("pinned", "pinned", 60, 1500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let runs: Vec<Vec<String>> = calls(&log).into_iter().filter(|c| c[0] == "run").collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    let joined = runs[1].join(" ");
    let set = runs[1]
        .iter()
        .find_map(|a| a.strip_prefix("--cpuset-cpus="))
        .unwrap_or_else(|| panic!("no --cpuset-cpus in {joined}"));
    assert_eq!(
        farmd::cpuset::parse(set).unwrap().len(),
        2.min(farmd::cpuset::allowed().unwrap().len()),
        "{joined}"
    );
    assert!(
        joined.contains("--cpus=1.500") && joined.contains("--env MAKEFLAGS=-j2"),
        "{joined}"
    );
    let id = farm.submit("rootful", "rootful", 60);
    let s = farm.wait_state(&id, &["could_not_run", "succeeded"]);
    assert_eq!(s["job"]["state"], "could_not_run", "{s}");
    assert!(s.to_string().contains("runtime-rootful"), "{s}");
}

#[test]
fn container_config_refusals() {
    let farm = Farm::new("config");
    let d = "a".repeat(64);
    for (name, ex, argv, why) in [
        (
            "tag",
            json!({"kind": "podman", "image": "localhost/x:latest"}),
            "/g",
            "image-not-digest-pinned",
        ),
        (
            "tagdigest",
            json!({"kind": "podman", "image": format!("localhost/x:v1@sha256:{d}")}),
            "/g",
            "image-not-digest-pinned",
        ),
        (
            "relative",
            json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}")}),
            "guest",
            "absolute",
        ),
        (
            "ocinobin",
            json!({"kind": "oci-runner", "image": format!("localhost/x@sha256:{d}")}),
            "/g",
            "explicit binary",
        ),
        (
            "dockerstore",
            json!({"kind": "docker", "image": format!("localhost/x@sha256:{d}"), "storage_root": "/x"}),
            "/g",
            "podman only",
        ),
        ("unknown", json!({"kind": "vm"}), "/g", "unknown executor"),
        (
            "hostimage",
            json!({"kind": "host", "image": format!("localhost/x@sha256:{d}")}),
            "/g",
            "no image",
        ),
        (
            "pids",
            json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}"), "pids": 0}),
            "/g",
            "pids 0",
        ),
    ] {
        let f = farm.config(json!({"p": profile(vec![argv.into()], ex)}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains(why), "{name}: {e} want {why}");
    }
    // The old config shape (no executor) still loads as host, and
    // a cpuset nobody asked for is off.
    let f = farm.config(json!({"p": {"argv": ["/bin/true"], "classes": ["ci"]}}));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert_eq!(cfg.profiles["p"].executor.kind, "host");
    assert!(!cfg.profiles["p"].cpuset && !cfg.cpuset_wanted());
    // An opt-in nothing can honour refuses the config by name; a
    // container opt-in loads.
    for (name, p) in [
        (
            "ungoverned host",
            json!({"argv": ["/bin/true"], "classes": ["ci"], "cpuset": true}),
        ),
        (
            "oci-runner",
            pinned(profile(
                vec!["/g".into()],
                json!({"kind": "oci-runner", "image": format!("localhost/x@sha256:{d}"),
                       "binary": "/bin/true"}),
            )),
        ),
    ] {
        let f = farm.config(json!({"p": p}));
        let e = farmd::worker::load_config(&f).unwrap_err();
        assert!(e.contains("cpuset-unenforceable"), "{name}: {e}");
    }
    let f = farm.config(json!({"p": pinned(profile(vec!["/g".into()],
        json!({"kind": "podman", "image": format!("localhost/x@sha256:{d}")})))}));
    let cfg = farmd::worker::load_config(&f).unwrap();
    assert!(cfg.profiles["p"].cpuset && cfg.cpuset_wanted());
}

fn amd64() -> bool {
    if std::env::consts::ARCH != "x86_64" {
        eprintln!("SKIP fake runtime: arch {}", std::env::consts::ARCH);
        return false;
    }
    true
}

#[test]
fn volumes_rootless_substring_and_weak_cgroups_refuse_before_run() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("refusals");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let mut profiles = json!({});
    let mut logs = vec![];
    for (name, kind) in [
        ("volumes", "docker"),
        ("seccomp", "docker"),
        ("v1", "docker"),
        ("empty-arch", "docker"),
        ("podman-no-pids", "podman"),
        ("podman-no-cpuset", "podman"),
    ] {
        let (bin, log) = fake_cli(&farm.dir, name, name, &image);
        logs.push(log);
        let p = profile(
            vec!["/guest".into()],
            json!({"kind": kind, "image": image, "binary": bin.to_string_lossy()}),
        );
        // The no-cpuset runtime carries both shapes: only the
        // profile that asked for a set may refuse over it.
        if name == "podman-no-cpuset" {
            profiles["podman-no-cpuset-default"] = p.clone();
            profiles[name] = pinned(p);
        } else {
            profiles[name] = p;
        }
    }
    farm.worker(profiles);
    for (key, why) in [
        ("volumes", "image-volumes"),
        ("seccomp", "runtime-rootful"),
        ("v1", "runtime-cgroup-unsupported"),
        ("empty-arch", "image-arch-mismatch"),
        ("podman-no-pids", "runtime-controllers-missing"),
        ("podman-no-cpuset", "runtime-controllers-missing"),
    ] {
        let id = farm.submit(key, key, 60);
        let s = farm.wait_state(&id, &["could_not_run", "succeeded", "failed"]);
        assert_eq!(s["job"]["state"], "could_not_run", "{key}: {s}");
        assert!(s.to_string().contains(why), "{key} want {why}: {s}");
    }
    for log in &logs {
        assert!(
            calls(log).iter().all(|c| c[0] != "run"),
            "refused runtime ran a container: {log:?} {:?}",
            calls(log)
        );
    }
    // Same runtime, no opt-in: the quota needs no cpuset controller,
    // so the job runs, unpinned, with its thread caps.
    let id = farm.submit_milli("no-cpuset-default", "podman-no-cpuset-default", 60, 500);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let run = calls(logs.last().unwrap())
        .into_iter()
        .find(|c| c[0] == "run")
        .expect("default job never ran")
        .join(" ");
    assert!(
        run.contains("--cpus=0.500")
            && !run.contains("--cpuset-cpus")
            && run.contains("--env OMP_NUM_THREADS=1")
            && run.contains("--env MAKEFLAGS=-j1")
            && run.contains("--http-proxy=false")
            && run.contains("--no-hosts"),
        "{run}"
    );
}

#[test]
fn daemon_down_custody_fails_holds_slot_and_blocks_restart() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("custody");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, _) = fake_cli(&farm.dir, "docker", "daemon-down", &image);
    let profiles = json!({
        "boxed": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()})),
        "plain": profile(vec!["/bin/sh".into(), "-c".into(), "echo ok > {work}/out.txt".into()], json!({"kind": "host"})),
    });
    let cfg = farm.config(profiles);
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    v["slots"] = json!(1);
    std::fs::write(&cfg, v.to_string()).unwrap();
    let c = farm.spawn_worker(&cfg, None);
    farm.workers.push(c);

    // The job itself exits 0, but rm and inspect cannot reach the
    // daemon: not success, not "gone", records and slot retained.
    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["failed", "succeeded", "could_not_run"]);
    assert_eq!(s["job"]["state"], "failed", "{s}");
    let reason = s["job"]["result_reason"].as_str().unwrap();
    assert!(
        reason.contains("container-custody-unproven")
            && reason.contains("Cannot connect to the Docker daemon")
            && reason.contains("gone: false"),
        "{reason}"
    );
    let attempt = farm.dir.join(format!("w1-state/attempts/{id}-g1"));
    assert!(attempt.join("container.json").exists(), "record deleted");
    assert!(attempt.join("container.id").exists(), "cidfile deleted");
    wait_until("slot still held", || {
        let q = farm.call("queue", json!({}));
        (q["workers"][0]["ad"]["running"] == 1).then_some(())
    });
    let next = farm.submit("plain", "plain", 60);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        farm.call("status", json!({"job_id": next}))["job"]["state"],
        "queued",
        "held slot claimed new work"
    );

    // A successor on the same state refuses to claim while the daemon
    // still cannot account for the container, and keeps the records.
    let mut w = farm.workers.pop().unwrap();
    let _ = w.kill();
    let _ = w.wait();
    let mut w = farm.spawn_worker(&cfg, None);
    let status = wait_until("restart refusal", || w.try_wait().unwrap());
    assert!(!status.success(), "restart claimed over unproven custody");
    assert!(attempt.join("container.json").exists());
    assert!(std::fs::read_to_string(farm.dir.join("w1.err"))
        .unwrap()
        .contains("container-custody-unproven"),);

    // Daemon back (inspect now answers no-such): the successor reaps
    // the recorded ID, drops the records, and the held work runs.
    fake_cli(&farm.dir, "docker", "ok", &image);
    let c = farm.spawn_worker(&cfg, None);
    farm.workers.push(c);
    let s = farm.wait_state(&next, &["succeeded", "failed"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    assert!(
        !attempt.join("container.json").exists(),
        "proven record kept"
    );
    assert!(!attempt.join("container.id").exists());
}

#[test]
fn relative_state_dir_mounts_absolute_and_call_is_bounded() {
    if !amd64() {
        return;
    }
    let mut farm = Farm::new("relative");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    let cfg = farm.config(json!({
        "boxed": profile(vec!["/guest".into()],
            json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()})),
    }));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    v["state_dir"] = json!("w1-state"); // the quickstart shape
    std::fs::write(&cfg, v.to_string()).unwrap();
    let c = farm.spawn_worker(&cfg, Some(&farm.dir.clone()));
    farm.workers.push(c);
    let id = farm.submit("boxed", "boxed", 60);
    let s = farm.wait_state(&id, &["succeeded", "failed", "could_not_run"]);
    assert_eq!(s["job"]["state"], "succeeded", "{s}");
    let run = calls(&log).into_iter().find(|c| c[0] == "run").unwrap();
    for a in &run {
        if a.contains(":/work:") || a.contains(":/checkout:") || a.ends_with("container.id") {
            assert!(a.starts_with('/'), "relative runtime path {a:?} in {run:?}");
        }
    }
    // Proven removal dropped the custody records.
    let attempt = farm.dir.join(format!("w1-state/attempts/{id}-g1"));
    assert!(!attempt.join("container.json").exists());

    // A CLI that exits leaving a helper holding stdout does not
    // stretch the call to the helper's lifetime.
    let (bin, _) = fake_cli(&farm.dir, "helper", "helper", &image);
    let ex = farmd::executor::Executor {
        kind: "docker".into(),
        image: Some(image),
        binary: Some(bin.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let t = Instant::now();
    let (lines, healthy) = ex.doctor("helper", "none", false);
    assert!(healthy, "{lines:?}");
    assert!(
        t.elapsed() < Duration::from_secs(4),
        "doctor took {:?}",
        t.elapsed()
    );
}

#[test]
fn reap_retains_unparsable_idless_and_absent_runtime_records() {
    let farm = Farm::new("reap");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    for (name, record, cid) in [
        ("bad-g1", "not json".to_string(), Some("c".repeat(64))),
        (
            "idless-g1",
            json!({"executor": {"kind": "docker", "image": image, "binary": "/nonexistent/docker"}})
                .to_string(),
            None,
        ),
        (
            "absent-g1",
            json!({"executor": {"kind": "docker", "image": image, "binary": "/nonexistent/docker"}})
                .to_string(),
            Some("c".repeat(64)),
        ),
    ] {
        let state = farm.dir.join(name);
        let dir = state.join("attempts").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("container.json"), record).unwrap();
        if let Some(cid) = &cid {
            std::fs::write(dir.join("container.id"), cid).unwrap();
        }
        let e = farmd::executor::reap_recorded(&state).unwrap_err();
        assert!(e.contains("container-custody-unproven"), "{name}: {e}");
        assert!(dir.join("container.json").exists(), "{name}: record deleted");
        assert_eq!(dir.join("container.id").exists(), cid.is_some(), "{name}");
    }
}

const RUNTIME_ENV: [&str; 9] = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "CONTAINER_HOST",
    "CONTAINER_CONNECTION",
    "CONTAINERS_CONF",
    "CONTAINERS_CONF_OVERRIDE",
    "CONTAINERS_STORAGE_CONF",
    "PODMAN_CONNECTIONS_CONF",
];
fn clean_env(c: &mut Command) -> &mut Command {
    for k in RUNTIME_ENV {
        c.env_remove(k);
    }
    c
}
fn text_of(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn remote_runtime_env_refuses_local_unix_and_conf_scrub() {
    if !amd64() {
        return;
    }
    let farm = Farm::new("ambient");
    let image = format!("localhost/x@sha256:{}", "a".repeat(64));
    let doctor = |cfg: &Path, envs: &[(&str, &str)]| {
        let mut c = Command::new(BIN);
        c.args(["doctor", "--config"]).arg(cfg);
        clean_env(&mut c);
        for (k, v) in envs {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        (out.status.success(), text_of(&out))
    };
    let last_env = |log: &Path| -> Value {
        serde_json::from_str(
            std::fs::read_to_string(format!("{}.env", log.display()))
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap()
    };

    // Docker: a remote daemon or a named context refuses before the
    // CLI is ever spawned; a local rootless unix socket is kept.
    let (bin, log) = fake_cli(&farm.dir, "docker", "ok", &image);
    let cfg = farm.config(json!({"boxed": profile(vec!["/guest".into()],
        json!({"kind": "docker", "image": image, "binary": bin.to_string_lossy()}))}));
    for (k, v) in [
        ("DOCKER_HOST", "tcp://192.0.2.1:2376"),
        ("DOCKER_HOST", "ssh://other-box"),
        ("DOCKER_HOST", "unix://other-box/run/docker.sock"),
        ("DOCKER_CONTEXT", "remote-box"),
    ] {
        let (ok, text) = doctor(&cfg, &[(k, v)]);
        assert!(
            !ok && text.contains("runtime-remote-refused") && text.contains(k),
            "{k}={v}: {text}"
        );
        assert!(calls(&log).is_empty(), "{k}={v}: runtime was called");
    }
    // Persisted, not ambient: `currentContext` in $DOCKER_CONFIG (or
    // ~/.docker) names a remote context with no env var to refuse, so
    // every call pins the endpoint itself. No host pins Docker's
    // built-in local `default` context — the config directory itself
    // stays, it is the operator's auth store — and a validated unix
    // host is pinned alone, since DOCKER_HOST outranks any context.
    let dcfg = farm.dir.join("docker-config");
    std::fs::create_dir_all(&dcfg).unwrap();
    std::fs::write(
        dcfg.join("config.json"),
        r#"{"currentContext":"remote-box"}"#,
    )
    .unwrap();
    let dcfg = dcfg.to_string_lossy().into_owned();
    let (ok, text) = doctor(&cfg, &[("DOCKER_CONFIG", &dcfg), ("DOCKER_HOST", "")]);
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["DOCKER_CONTEXT"], "default",
        "persisted context not pinned: {env}"
    );
    assert!(env["DOCKER_HOST"].is_null(), "{env}");
    assert_eq!(env["DOCKER_CONFIG"], dcfg);
    let (ok, text) = doctor(
        &cfg,
        &[
            ("DOCKER_CONFIG", &dcfg),
            ("DOCKER_HOST", "unix:///run/user/1000/docker.sock"),
            ("DOCKER_CONTEXT", "default"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(env["DOCKER_HOST"], "unix:///run/user/1000/docker.sock");
    assert!(env["DOCKER_CONTEXT"].is_null(), "{env}");

    // Custody rides the same refusal: a remote daemon that would
    // answer "no such container" (the fake inspect does) proves
    // nothing, so the successor refuses and keeps both records.
    let attempt = farm.dir.join("w1-state/attempts/dead-g1");
    std::fs::create_dir_all(&attempt).unwrap();
    std::fs::set_permissions(
        farm.dir.join("w1-state"),
        std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    std::fs::write(
        attempt.join("container.json"),
        json!({"executor": {"kind": "docker", "image": image,
            "binary": bin.to_string_lossy()}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(attempt.join("container.id"), "c".repeat(64)).unwrap();
    let called = calls(&log).len();
    let mut c = Command::new(BIN);
    c.args(["worker", "--config"])
        .arg(&cfg)
        .args([
            "--server",
            &farm.addr,
            "--server-key",
            &farm.key,
            "--token-file",
        ])
        .arg(farm.dir.join("w1.token"));
    clean_env(&mut c).env("DOCKER_HOST", "tcp://192.0.2.1:2376");
    let out = c.output().unwrap();
    let text = text_of(&out);
    assert!(
        !out.status.success() && text.contains("container-custody-unproven"),
        "{text}"
    );
    assert!(text.contains("runtime-remote-refused"), "{text}");
    assert!(attempt.join("container.json").exists() && attempt.join("container.id").exists());
    assert_eq!(calls(&log).len(), called, "remote daemon was consulted");

    // Podman: same for CONTAINER_HOST / a named connection, and an
    // inherited containers.conf (default volumes would be a third
    // mount) never reaches the CLI, storage_root or not.
    let (bin, log) = fake_cli(&farm.dir, "podman", "podman-ok", &image);
    let cfg = farm.config(json!({"boxed": profile(vec!["/guest".into()],
        json!({"kind": "podman", "image": image, "binary": bin.to_string_lossy()}))}));
    for (k, v) in [
        ("CONTAINER_HOST", "ssh://other-box/run/podman.sock"),
        ("CONTAINER_HOST", "tcp://192.0.2.1:8080"),
        ("CONTAINER_CONNECTION", "prod"),
    ] {
        let (ok, text) = doctor(&cfg, &[(k, v)]);
        assert!(
            !ok && text.contains("runtime-remote-refused") && text.contains(k),
            "{k}={v}: {text}"
        );
        assert!(calls(&log).is_empty(), "{k}={v}: runtime was called");
    }
    // Podman's persisted equivalent, checked against the real CLI:
    // a default connection / `active_service` alone stays local, but
    // settled containers.conf `engine.remote=true` — or `engine.env`
    // smuggling CONTAINER_HOST/CONTAINER_CONNECTION, which even beats
    // a process CONTAINER_HOST — moves a bare call to that service,
    // and `--remote=false` does not undo it. farmd's own
    // CONTAINERS_CONF_OVERRIDE, loaded last, is the pin: remote off,
    // engine env empty, the rest of the settled config still applies.
    // An empty CONTAINER_HOST is removed, not kept: Podman reads its
    // mere presence as remote.
    let xdg = farm.dir.join("xdg");
    std::fs::create_dir_all(xdg.join("containers")).unwrap();
    std::fs::write(
        xdg.join("containers/containers.conf"),
        "[engine]\nremote=true\nactive_service=\"far\"\n\
         env=[\"CONTAINER_HOST=tcp://192.0.2.1:8080\", \"CONTAINER_CONNECTION=far\"]\n\
         [engine.service_destinations.far]\nuri=\"tcp://192.0.2.1:8080\"\n",
    )
    .unwrap();
    std::fs::write(
        xdg.join("containers/podman-connections.json"),
        r#"{"Connection":{"Default":"far","Connections":{"far":{"URI":"tcp://192.0.2.1:8080"}}}}"#,
    )
    .unwrap();
    let xdg = xdg.to_string_lossy().into_owned();
    // pasta_options empty too: settled config cannot widen egress.
    let pin = "[engine]\nremote=false\nenv=[]\n[network]\npasta_options=[]\n";
    let (ok, text) = doctor(
        &cfg,
        &[
            ("XDG_CONFIG_HOME", &xdg),
            ("CONTAINER_HOST", ""),
            ("CONTAINER_CONNECTION", ""),
            ("CONTAINERS_CONF", "/ambient/containers.conf"),
            ("CONTAINERS_CONF_OVERRIDE", "/ambient/override.conf"),
            ("PODMAN_CONNECTIONS_CONF", "/ambient/connections.json"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["CONTAINERS_CONF_OVERRIDE_CONTENT"], pin,
        "persisted remote not pinned local: {env}"
    );
    assert!(env["CONTAINER_HOST"].is_null(), "{env}");
    assert!(env["CONTAINER_CONNECTION"].is_null(), "{env}");
    assert!(env["CONTAINERS_CONF"].is_null(), "{env}");
    assert!(env["PODMAN_CONNECTIONS_CONF"].is_null(), "{env}");
    let (ok, text) = doctor(
        &cfg,
        &[
            ("XDG_CONFIG_HOME", &xdg),
            ("CONTAINER_HOST", "unix:///run/user/1000/podman/podman.sock"),
            ("CONTAINERS_CONF", "/ambient/containers.conf"),
            ("CONTAINERS_CONF_OVERRIDE", "/ambient/override.conf"),
            ("PODMAN_CONNECTIONS_CONF", "/ambient/connections.json"),
            ("CONTAINERS_STORAGE_CONF", "/operator/storage.conf"),
        ],
    );
    assert!(ok, "{text}");
    let env = last_env(&log);
    assert_eq!(
        env["CONTAINER_HOST"],
        "unix:///run/user/1000/podman/podman.sock"
    );
    assert!(
        env["CONTAINERS_CONF"].is_null(),
        "ambient conf reached CLI: {env}"
    );
    // The pin rides the unix-service call too: engine.env would
    // otherwise outrank the validated host.
    assert_eq!(env["CONTAINERS_CONF_OVERRIDE_CONTENT"], pin, "{env}");
    assert!(env["PODMAN_CONNECTIONS_CONF"].is_null(), "{env}");
    // No storage_root configured, so the operator's store still applies.
    assert_eq!(env["CONTAINERS_STORAGE_CONF"], "/operator/storage.conf");
}

#[test]
fn bare_doctor_reports_only_runtimes_on_path() {
    let farm = Farm::new("bare-doctor");
    let bin = farm.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A healthy Podman (no cpuset controller: bare doctor asks for
    // no set, so that alone cannot fail it), plus a non-executable docker that is not on
    // PATH in any sense exec would recognise.
    std::fs::write(
        bin.join("podman"),
        "#!/bin/sh\necho '{\"version\":{\"Version\":\"0-fake\"},\"host\":{\"arch\":\"amd64\",\"cgroupVersion\":\"v2\",\"cgroupControllers\":[\"cpu\",\"memory\",\"pids\"],\"security\":{\"rootless\":true}},\"store\":{\"graphRoot\":\"/fake\",\"graphDriverName\":\"overlay\"}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("podman"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("docker"), "#!/bin/sh\nexit 1\n").unwrap();
    let bare = || {
        let mut c = Command::new(BIN);
        c.arg("doctor").env("PATH", &bin);
        clean_env(&mut c);
        let out = c.output().unwrap();
        (out.status.success(), text_of(&out))
    };
    let (ok, text) = bare();
    assert!(ok, "Podman-only box's bare doctor failed:\n{text}");
    assert!(
        text.contains("executor host") && text.contains("executor podman"),
        "{text}"
    );
    assert!(!text.contains("docker"), "absent runtime reported:\n{text}");

    std::fs::remove_file(bin.join("podman")).unwrap();
    let (ok, text) = bare();
    assert!(ok, "{text}");
    assert!(
        text.contains("executor host") && !text.contains("podman"),
        "{text}"
    );
}
