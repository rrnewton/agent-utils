//! Integration tests for authenticated, signature-verified automatic self-upgrade.
#![cfg(not(windows))]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "farmd-selfupdate-it-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_farmd"))
}

// Keep the write handle in a separate process. A concurrent test
// forking while std::fs::copy holds the destination open can otherwise
// retain it until exec, causing ETXTBSY when this test starts the worker.
fn copy_worker(path: &Path) {
    let result = Command::new("cp").arg(bin()).arg(path).output().unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn mint_token(state: &Path, id: &str, role: &str, out: &Path) -> String {
    let o = Command::new(bin())
        .args(["token", "mint", "--state"])
        .arg(state)
        .args(["--id", id, "--role", role])
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{:?}",
        String::from_utf8_lossy(&o.stderr)
    );
    let tok = String::from_utf8(o.stdout).unwrap().trim().to_string();
    std::fs::write(out, format!("{tok}\n")).unwrap();
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o600)).unwrap();
    tok
}

fn start_server(state: &Path, releases_dir: &Path) -> (KillOnDrop, String, String, String) {
    std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut child = Command::new(bin())
        .args(["serve", "--state"])
        .arg(state)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--http-listen",
            "127.0.0.1:0",
            "--releases-dir",
        ])
        .arg(releases_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    let listen = v["listening"].as_str().unwrap().to_string();
    let http_listen = v["http_listening"].as_str().unwrap().to_string();
    let key = v["server_key"].as_str().unwrap().to_string();
    (KillOnDrop(child), listen, http_listen, key)
}

fn write_fake_release_script(path: &Path, real_farmd: &Path, marker: &Path, version: &str) {
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then\n\
           echo \"farmd {version}\"\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = \"ping\" ]; then\n\
           exec \"{}\" \"$@\"\n\
         fi\n\
         echo \"started-{version}\" > \"{}\"\n\
         exit 0\n",
        real_farmd.display(),
        marker.display(),
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn http_get_raw(addr: &str, path: &str, token: Option<&str>) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, head, raw[split + 4..].to_vec())
}

fn gen_release_key(dir: &Path) -> (PathBuf, String) {
    let key_path = dir.join("offline-release.key");
    let o = Command::new(bin())
        .args(["release", "keygen", "--out"])
        .arg(&key_path)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{:?}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    (key_path, v["public_key"].as_str().unwrap().to_string())
}

fn sign_release(key_path: &Path, releases_dir: &Path, version: &str, plat_file: &str) {
    let o = Command::new(bin())
        .args(["release", "sign", "--key"])
        .arg(key_path)
        .args(["--dir"])
        .arg(releases_dir)
        .args(["--version", version, "--platform-file", plat_file])
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{:?}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn http_releases_require_auth_and_worker_self_updates_on_newer_signed_release() {
    let tmp = TempDir::new("happy");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (rel_key_path, rel_pub_key) = gen_release_key(&tmp.0);
    let worker_tok_path = tmp.0.join("w1.token");
    let (_srv, wire_addr, http_addr, server_key) = start_server(&state, &releases);
    let worker_tok = mint_token(&state, "w1", "worker", &worker_tok_path);

    let marker = tmp.0.join("reexec.marker");
    let fake_bin = releases.join("farmd-new");
    write_fake_release_script(&fake_bin, &bin(), &marker, "9.9.9");
    sign_release(&rel_key_path, &releases, "9.9.9", "linux-x86_64=farmd-new");

    // 1. HTTP /farm-api/v1/releases rejects unauthenticated requests (401)
    let (st_unauth, _, _) = http_get_raw(&http_addr, "/farm-api/v1/releases", None);
    assert_eq!(st_unauth, 401);
    let (st_dl_unauth, _, _) = http_get_raw(&http_addr, "/farm-api/v1/releases/linux-x86_64", None);
    assert_eq!(st_dl_unauth, 401);

    // 2. Authenticated HTTP /farm-api/v1/releases returns signed manifest + verified binary
    let (st_ok, _, body_ok) = http_get_raw(&http_addr, "/farm-api/v1/releases", Some(&worker_tok));
    assert_eq!(st_ok, 200);
    let manifest: farmd::self_update::ReleaseManifest = serde_json::from_slice(&body_ok).unwrap();
    assert_eq!(manifest.releases.len(), 1);
    let entry = &manifest.releases[0];
    assert_eq!(entry.version, "9.9.9");
    let (st_bin, head_bin, bin_bytes) = http_get_raw(
        &http_addr,
        "/farm-api/v1/releases/linux-x86_64",
        Some(&worker_tok),
    );
    assert_eq!(st_bin, 200);
    assert!(head_bin.contains(&format!("X-Content-Sha256: {}", entry.sha256)));
    farmd::self_update::verify_release(entry, &bin_bytes, std::slice::from_ref(&rel_pub_key))
        .unwrap();

    // 3. Copy real farmd binary into an isolated prefix and run worker against the server.
    let worker_bin = tmp.0.join("installed-farmd");
    copy_worker(&worker_bin);
    std::fs::set_permissions(&worker_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let worker_state = tmp.0.join("worker-state");
    std::fs::create_dir_all(&worker_state).unwrap();
    std::fs::set_permissions(&worker_state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker_cfg = tmp.0.join("worker.json");
    std::fs::write(
        &worker_cfg,
        serde_json::to_string_pretty(&json!({
            "state_dir": worker_state,
            "slots": 1,
            "cpus": 1,
            "memory_bytes": 1u64 << 30,
            "disk_bytes": 1u64 << 30,
            "poll_ms": 100,
            "release_keys": [rel_pub_key],
            "profiles": {
                "noop": {"argv": ["/bin/true"], "classes": ["ci"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut worker = KillOnDrop(
        Command::new(&worker_bin)
            .env("FARMD_UPDATE_CHECK_SECS", "1")
            .args(["worker", "--config"])
            .arg(&worker_cfg)
            .args([
                "--server",
                &wire_addr,
                "--server-key",
                &server_key,
                "--token-file",
            ])
            .arg(&worker_tok_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && !marker.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(marker.exists(), "worker did not self-update and re-exec");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        "started-9.9.9"
    );
    let _ = worker.0.wait();
    // This release never reached the farm, so the way back is still there.
    assert!(farmd::self_update::prev_binary_path(&worker_bin).exists());
    assert!(farmd::update_trial::is_pending(&worker_bin));
    let rec = farmd::self_update::load_recent_update_record(&worker_state, farmd::now_ms())
        .expect("update-record.json written");
    assert_eq!(rec.to_version, "9.9.9");
}

#[test]
fn bad_signature_and_bad_hash_are_refused_and_keep_old_binary() {
    let tmp = TempDir::new("badsig");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (rel_key_path, rel_pub_key) = gen_release_key(&tmp.0);
    let rel_keys = vec![rel_pub_key];
    let worker_tok_path = tmp.0.join("w1.token");
    let (_srv, wire_addr, _http_addr, server_key) = start_server(&state, &releases);
    let worker_tok = mint_token(&state, "w1", "worker", &worker_tok_path);

    let fake_bin = releases.join("farmd-tampered");
    std::fs::write(&fake_bin, b"#!/bin/sh\necho farmd 9.9.9\n").unwrap();

    let target = tmp.0.join("farmd");
    std::fs::write(&target, b"original-binary").unwrap();

    // Bad signature
    std::fs::write(
        releases.join("releases.json"),
        serde_json::to_string_pretty(&json!({
            "linux-x86_64": {
                "file": "farmd-tampered",
                "version": "9.9.9",
                "signature": "00".repeat(64)
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let err = farmd::self_update::check_and_apply(
        &wire_addr,
        &server_key,
        &rel_keys,
        &worker_tok,
        &worker_tok_path,
        &target,
        &tmp.0,
        env!("CARGO_PKG_VERSION"),
        Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(err.starts_with("bad-release-signature:"), "{err}");
    assert_eq!(std::fs::read(&target).unwrap(), b"original-binary");

    // Bad hash (signed cleanly, then binary tampered on disk!)
    sign_release(
        &rel_key_path,
        &releases,
        "9.9.9",
        "linux-x86_64=farmd-tampered",
    );
    std::fs::write(&fake_bin, b"#!/bin/sh\necho TAMPERED!\n").unwrap();
    let err2 = farmd::self_update::check_and_apply(
        &wire_addr,
        &server_key,
        &rel_keys,
        &worker_tok,
        &worker_tok_path,
        &target,
        &tmp.0,
        env!("CARGO_PKG_VERSION"),
        Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(err2.starts_with("bad-release-hash:"), "{err2}");
    assert_eq!(std::fs::read(&target).unwrap(), b"original-binary");
}

#[test]
fn running_job_defers_update_until_idle_and_opt_out_skips_update() {
    let tmp = TempDir::new("defer");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (rel_key_path, rel_pub_key) = gen_release_key(&tmp.0);
    let worker_tok_path = tmp.0.join("w1.token");
    let sub_tok_path = tmp.0.join("s1.token");
    let (_srv, wire_addr, _http_addr, server_key) = start_server(&state, &releases);
    let _worker_tok = mint_token(&state, "w1", "worker", &worker_tok_path);
    let _sub_tok = mint_token(&state, "s1", "submitter", &sub_tok_path);

    let job_started = tmp.0.join("job.started");
    let job_gate = tmp.0.join("job.release");
    let job_done = tmp.0.join("job.done");
    let job_script = tmp.0.join("slow-job.sh");
    std::fs::write(
        &job_script,
        format!(
            "#!/bin/sh\n\
             echo started > \"{}\"\n\
             while [ ! -f \"{}\" ]; do sleep 0.1; done\n\
             echo done > \"{}\"\n",
            job_started.display(),
            job_gate.display(),
            job_done.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&job_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Submit the job first (no release published yet).
    let sub_out = Command::new(bin())
        .args([
            "submit",
            "--idempotency-key",
            "defer-test-1",
            "--profile",
            "slow",
            "--server",
            &wire_addr,
            "--server-key",
            &server_key,
            "--token-file",
        ])
        .arg(&sub_tok_path)
        .output()
        .unwrap();
    assert!(
        sub_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&sub_out.stderr)
    );
    let job_id = serde_json::from_slice::<Value>(&sub_out.stdout).unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let worker_bin = tmp.0.join("installed-farmd");
    copy_worker(&worker_bin);
    std::fs::set_permissions(&worker_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let worker_state = tmp.0.join("worker-state");
    std::fs::create_dir_all(&worker_state).unwrap();
    std::fs::set_permissions(&worker_state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker_cfg = tmp.0.join("worker.json");
    std::fs::write(
        &worker_cfg,
        serde_json::to_string_pretty(&json!({
            "state_dir": worker_state,
            "slots": 2,
            "cpus": 2,
            "memory_bytes": 1u64 << 30,
            "disk_bytes": 1u64 << 30,
            "poll_ms": 100,
            "release_keys": [rel_pub_key],
            "profiles": {
                "slow": {"argv": ["/bin/sh", job_script], "classes": ["ci"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut worker = KillOnDrop(
        Command::new(&worker_bin)
            .env("FARMD_UPDATE_CHECK_SECS", "1")
            .args(["worker", "--config"])
            .arg(&worker_cfg)
            .args([
                "--server",
                &wire_addr,
                "--server-key",
                &server_key,
                "--token-file",
            ])
            .arg(&worker_tok_path)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    // Wait until the job is actively running.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !job_started.exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(job_started.exists(), "slow job never started");

    // Publish 9.9.9 while the job is running.
    let marker = tmp.0.join("reexec-after-job.marker");
    let fake_bin = releases.join("farmd-new");
    write_fake_release_script(&fake_bin, &bin(), &marker, "9.9.9");
    sign_release(&rel_key_path, &releases, "9.9.9", "linux-x86_64=farmd-new");

    // Wait > 2 update-check intervals while job is still running: update MUST NOT trigger!
    std::thread::sleep(Duration::from_millis(2200));
    // Nor may the free slot take another job: one after the other, they would
    // put the update off for ever.
    let ask = |verb: &[&str]| -> Value {
        let out = Command::new(bin())
            .args(verb)
            .args(["--server", &wire_addr, "--server-key", &server_key])
            .arg("--token-file")
            .arg(&sub_tok_path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let second = ask(&[
        "submit",
        "--idempotency-key",
        "defer-test-2",
        "--profile",
        "slow",
    ]);
    let second = second["job"]["id"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(1500));
    let waiting = ask(&["status", "--job", &second]);
    assert_eq!(waiting["job"]["state"], "queued", "{waiting}");
    assert!(
        waiting["explain"].as_str().unwrap().contains("vetoed"),
        "{waiting}"
    );
    assert!(
        !marker.exists(),
        "worker updated while a job was still running!"
    );

    // Release the job and wait for it to finish cleanly.
    std::fs::write(&job_gate, "go").unwrap();
    let wait_out = Command::new(bin())
        .args([
            "wait",
            "--job",
            &job_id,
            "--timeout-ms",
            "10000",
            "--server",
            &wire_addr,
            "--server-key",
            &server_key,
            "--token-file",
        ])
        .arg(&sub_tok_path)
        .output()
        .unwrap();
    assert!(
        wait_out.status.success(),
        "job failed: {:?}",
        String::from_utf8_lossy(&wait_out.stderr)
    );
    assert!(job_done.exists());

    // Now that worker is idle, update must proceed and re-exec cleanly!
    let deadline2 = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline2 && !marker.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(marker.exists(), "worker did not update after going idle");
    let _ = worker.0.wait();

    // Verify auto_update=false skips update completely.
    let worker_bin2 = tmp.0.join("optout-farmd");
    copy_worker(&worker_bin2);
    std::fs::set_permissions(&worker_bin2, std::fs::Permissions::from_mode(0o755)).unwrap();
    let worker_state2 = tmp.0.join("worker-state-optout");
    std::fs::create_dir_all(&worker_state2).unwrap();
    std::fs::set_permissions(&worker_state2, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker_cfg2 = tmp.0.join("worker-optout.json");
    std::fs::write(
        &worker_cfg2,
        serde_json::to_string_pretty(&json!({
            "state_dir": worker_state2,
            "slots": 1,
            "cpus": 1,
            "memory_bytes": 1u64 << 30,
            "disk_bytes": 1u64 << 30,
            "poll_ms": 100,
            "auto_update": false,
            "release_keys": [rel_pub_key],
            "profiles": {
                "noop": {"argv": ["/bin/true"], "classes": ["ci"]}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let _ = std::fs::remove_file(&marker);
    let _optout_worker = KillOnDrop(
        Command::new(&worker_bin2)
            .env("FARMD_UPDATE_CHECK_SECS", "1")
            .args(["worker", "--config"])
            .arg(&worker_cfg2)
            .args([
                "--server",
                &wire_addr,
                "--server-key",
                &server_key,
                "--token-file",
            ])
            .arg(&worker_tok_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    std::thread::sleep(Duration::from_millis(2000));
    assert!(!marker.exists(), "auto_update=false should not self-update");
}

#[test]
fn headless_cli_install_upgrade_and_uninstall_needs_no_browser_or_tty() {
    use base64::Engine as _;
    let tmp = TempDir::new("headless-cli");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (_srv, _wire_addr, http_addr, server_key) = start_server(&state, &releases);
    let mint_code = |path: &Path| {
        let out = Command::new(bin())
            .args(["token", "mint-pairing", "--state"])
            .arg(&state)
            .args(["--id", "linux-box", "--role", "client", "--ttl-secs", "600"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let payload = json!({
            "v": 1,
            "server": format!("http://{http_addr}/farm-api/v1"),
            "server_key": server_key,
            "pairing_token": v["pairing_token"].as_str().unwrap(),
            "expires_ms": v["expires_ms"].as_u64().unwrap(),
        });
        let encoded = format!(
            "farmd1_{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).unwrap())
        );
        std::fs::write(path, format!("{encoded}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };

    let prefix = tmp.0.join("prefix");
    let config_dir = tmp.0.join("config");
    let units_dir = tmp.0.join("units");

    // 1. Fresh headless CLI install (no browser, no TTY)
    let code1 = tmp.0.join("code1.txt");
    mint_code(&code1);
    let r1 = Command::new(bin())
        .args(["install", "apply", "--yes", "--client", "--code-file"])
        .arg(&code1)
        .args(["--prefix"])
        .arg(&prefix)
        .args(["--config-dir"])
        .arg(&config_dir)
        .args(["--units-dir"])
        .arg(&units_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        r1.status.success(),
        "fresh install failed: stdout={} stderr={}",
        String::from_utf8_lossy(&r1.stdout),
        String::from_utf8_lossy(&r1.stderr)
    );
    let j1: Value = serde_json::from_slice(&r1.stdout).unwrap();
    assert_eq!(j1["paired_role"], "client");
    assert_eq!(j1["health"]["reachable"], true);
    assert!(!code1.exists(), "code1.txt should be auto-deleted");
    assert!(prefix.join("bin/farmd").is_file());
    assert!(config_dir.join("client.json").is_file());
    assert!(units_dir.join("farmd-tray.service").is_file());

    // 2. Headless CLI upgrade in place
    let code2 = tmp.0.join("code2.txt");
    mint_code(&code2);
    let r2 = Command::new(bin())
        .args(["install", "apply", "--yes", "--client", "--code-file"])
        .arg(&code2)
        .args(["--prefix"])
        .arg(&prefix)
        .args(["--config-dir"])
        .arg(&config_dir)
        .args(["--units-dir"])
        .arg(&units_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        r2.status.success(),
        "{:?}",
        String::from_utf8_lossy(&r2.stderr)
    );
    let j2: Value = serde_json::from_slice(&r2.stdout).unwrap();
    assert_eq!(j2["existing_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(j2["health"]["reachable"], true);
    assert!(!code2.exists());
    assert!(!prefix.join("bin/farmd.prev").exists());

    // 3. Headless CLI uninstall
    let r3 = Command::new(bin())
        .args(["uninstall", "--prefix"])
        .arg(&prefix)
        .args(["--config-dir"])
        .arg(&config_dir)
        .args(["--units-dir"])
        .arg(&units_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        r3.status.success(),
        "{:?}",
        String::from_utf8_lossy(&r3.stderr)
    );
    assert!(!prefix.join("bin/farmd").exists());
    assert!(!config_dir.join("client.json").exists());
    assert!(!units_dir.join("farmd-tray.service").exists());
}

/// An installed worker whose update isn't proven yet. The previous program is
/// a script that leaves `old.ran`, so a rollback shows.
fn worker_on_trial(tmp: &TempDir, extra: Value) -> (PathBuf, PathBuf, PathBuf) {
    let exe = tmp.0.join("installed-farmd");
    copy_worker(&exe);
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_ran = tmp.0.join("old.ran");
    let prev = farmd::self_update::prev_binary_path(&exe);
    std::fs::write(
        &prev,
        format!("#!/bin/sh\necho \"$*\" > '{}'\n", old_ran.display()),
    )
    .unwrap();
    std::fs::set_permissions(&prev, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        &farmd::update_trial::marker_paths(&exe)[0],
        json!({"schema": "farmd/update-pending/v1", "from_version": "0.0.1",
            "to_version": env!("CARGO_PKG_VERSION"), "sha256": "a".repeat(64), "starts": 0})
        .to_string(),
    )
    .unwrap();
    let state = tmp.0.join("worker-state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = json!({"state_dir": state, "slots": 1, "cpus": 1, "memory_bytes": 1u64 << 30,
        "disk_bytes": 1u64 << 30, "poll_ms": 100, "auto_update": false,
        "profiles": {"noop": {"argv": ["/bin/true"], "classes": ["ci"]}}});
    cfg.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let cfg_path = tmp.0.join("worker.json");
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();
    (exe, cfg_path, old_ran)
}

#[test]
fn a_worker_that_cannot_start_after_an_update_returns_to_the_old_program() {
    let tmp = TempDir::new("back");
    let (exe, cfg, old_ran) = worker_on_trial(&tmp, json!({"refused_by_this_version": true}));
    let start = || {
        Command::new(&exe)
            .args(["worker", "--config"])
            .arg(&cfg)
            .args(["--server", "127.0.0.1:1", "--server-key", &"0".repeat(64)])
            .arg("--token-file")
            .arg(tmp.0.join("none"))
            .output()
            .unwrap()
    };
    for n in 1..=farmd::update_trial::MAX_TRIAL_STARTS {
        assert!(!start().status.success(), "start {n} accepted the settings");
        assert!(!old_ran.exists(), "went back at start {n} already");
    }
    let last = start();
    assert!(
        last.status.success(),
        "{}",
        String::from_utf8_lossy(&last.stderr)
    );
    // The old program gets the whole command, in the form a re-exec carries.
    let command = std::fs::read_to_string(&old_ran).unwrap();
    assert!(command.starts_with("adv worker --config "), "{command}");
    assert!(command.contains("--token-file"), "{command}");
    assert!(!farmd::update_trial::is_pending(&exe));
    assert!(!farmd::self_update::prev_binary_path(&exe).exists());
}

#[test]
fn a_worker_keeps_an_update_once_the_farm_has_answered() {
    let tmp = TempDir::new("keep");
    let (state, releases) = (tmp.0.join("server"), tmp.0.join("releases"));
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();
    let token = tmp.0.join("w1.token");
    let (_srv, addr, _http, key) = start_server(&state, &releases);
    mint_token(&state, "w1", "worker", &token);
    let (exe, cfg, old_ran) = worker_on_trial(&tmp, json!({}));
    let _worker = KillOnDrop(
        Command::new(&exe)
            .args(["worker", "--config"])
            .arg(&cfg)
            .args(["--server", &addr, "--server-key", &key, "--token-file"])
            .arg(&token)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while farmd::update_trial::is_pending(&exe) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!farmd::update_trial::is_pending(&exe), "never confirmed");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!farmd::self_update::prev_binary_path(&exe).exists());
    assert!(!old_ran.exists());
}
