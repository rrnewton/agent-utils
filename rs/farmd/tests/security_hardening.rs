//! Regression tests for Pre-Exposure Security Blockers (HIGH-1, HIGH-2, HIGH-3, HIGH-4, HIGH-7).
#![cfg(not(windows))]

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p =
            std::env::temp_dir().join(format!("farmd-sec-{tag}-{}-{nanos}", std::process::id()));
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

fn start_server(state: &Path, releases: &Path) -> (KillOnDrop, String, String, String) {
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
        .arg(releases)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    (
        KillOnDrop(child),
        v["listening"].as_str().unwrap().to_string(),
        v["http_listening"].as_str().unwrap().to_string(),
        v["server_key"].as_str().unwrap().to_string(),
    )
}

fn http_post_json(
    addr: &str,
    path: &str,
    body: &Value,
    extra_headers: &[(&str, &str)],
) -> (u16, String) {
    let payload = serde_json::to_vec(body).unwrap();
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    s.write_all(&payload).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&raw[split + 4..]).to_string(),
    )
}

#[test]
fn high1_wire_auth_http_codes_and_per_ip_rate_limit_isolation() {
    let tmp = TempDir::new("high1");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (_srv, _wire, http_addr, _key) = start_server(&state, &releases);

    // 1. Unauthenticated POST /farm-api/v1/wire MUST return HTTP 401 (not 200).
    let (st_unauth, _) = http_post_json(
        &http_addr,
        "/farm-api/v1/wire",
        &json!({"verb": "ping", "token": "", "body": {}}),
        &[],
    );
    assert_eq!(
        st_unauth, 401,
        "missing token on /wire must return HTTP 401"
    );

    let (st_bad, _) = http_post_json(
        &http_addr,
        "/farm-api/v1/wire",
        &json!({"verb": "ping", "token": "not-a-valid-token", "body": {}}),
        &[],
    );
    assert_eq!(st_bad, 401, "invalid token on /wire must return HTTP 401");

    // 2. Wrong-role verb on /wire MUST return HTTP 403 (not 200).
    let out = Command::new(bin())
        .args(["token", "mint", "--state"])
        .arg(&state)
        .args(["--id", "c1", "--role", "client"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let client_tok = String::from_utf8(out.stdout).unwrap().trim().to_string();
    let (st_role, _) = http_post_json(
        &http_addr,
        "/farm-api/v1/wire",
        &json!({"verb": "claim", "body": {}}),
        &[("Authorization", &format!("Bearer {client_tok}"))],
    );
    assert_eq!(
        st_role, 403,
        "wrong-role verb on /wire must return HTTP 403"
    );

    // 3. Per-IP rate limit isolation: saturating /redeem from IP A must NOT lock out IP B.
    let mut got_429 = false;
    for _ in 0..20 {
        let (st, _) = http_post_json(
            &http_addr,
            "/farm-api/v1/redeem",
            &json!({"pairing_token": "bogus"}),
            &[("X-Forwarded-For", "203.0.113.10")],
        );
        if st == 429 {
            got_429 = true;
            break;
        }
    }
    assert!(got_429, "attacker IP should hit 429 on /redeem");

    let (st_other_ip, _) = http_post_json(
        &http_addr,
        "/farm-api/v1/redeem",
        &json!({"pairing_token": "bogus"}),
        &[("X-Forwarded-For", "203.0.113.20")],
    );
    assert_eq!(
        st_other_ip, 401,
        "second IP must NOT be locked out by first IP's rate limit"
    );
}

#[test]
fn high4_token_revoke_purges_pending_pairings() {
    let tmp = TempDir::new("high4");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (_srv, _wire, http_addr, _key) = start_server(&state, &releases);

    // Mint an active token AND a pending pairing code for the same ID.
    assert!(
        Command::new(bin())
            .args(["token", "mint", "--state"])
            .arg(&state)
            .args(["--id", "victim-1", "--role", "client"])
            .status()
            .unwrap()
            .success()
    );
    let pair_out = Command::new(bin())
        .args(["token", "mint-pairing", "--state"])
        .arg(&state)
        .args(["--id", "victim-1", "--role", "client", "--ttl-secs", "600"])
        .output()
        .unwrap();
    assert!(pair_out.status.success());
    let pv: Value = serde_json::from_slice(&pair_out.stdout).unwrap();
    let pairing_tok = pv["pairing_token"].as_str().unwrap();

    // Revoke victim-1.
    assert!(
        Command::new(bin())
            .args(["token", "revoke", "--state"])
            .arg(&state)
            .args(["--id", "victim-1"])
            .status()
            .unwrap()
            .success()
    );

    // Pending pairing code for victim-1 MUST now be rejected (HTTP 401).
    let (st, body) = http_post_json(
        &http_addr,
        "/farm-api/v1/redeem",
        &json!({"pairing_token": pairing_tok}),
        &[],
    );
    assert_eq!(
        st, 401,
        "revoking token must invalidate pending pairings for that id; got {st} {body}"
    );
}

fn http_get_auth(addr: &str, path: &str, token: &str) -> (u16, String) {
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&raw[split + 4..]).to_string(),
    )
}

#[test]
fn high2_server_never_autosigns_releases_with_identity_key() {
    let tmp = TempDir::new("high2");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (_srv, _wire, http_addr, _server_key) = start_server(&state, &releases);
    let out = Command::new(bin())
        .args(["token", "mint", "--state"])
        .arg(&state)
        .args(["--id", "c1", "--role", "client"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let tok = String::from_utf8(out.stdout).unwrap().trim().to_string();

    // Drop an unsigned binary + unsigned releases.json entry.
    // The server MUST NOT auto-sign it with identity.key.
    std::fs::write(releases.join("farmd"), b"unsigned-binary").unwrap();
    std::fs::write(
        releases.join("releases.json"),
        serde_json::to_string_pretty(&json!({
            "linux-x86_64": {"file": "farmd", "version": "9.9.9"}
        }))
        .unwrap(),
    )
    .unwrap();

    let (st, body) = http_get_auth(&http_addr, "/farm-api/v1/releases", &tok);
    assert_eq!(st, 200);
    let manifest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        manifest["releases"].as_array().unwrap().len(),
        0,
        "server must refuse unsigned releases instead of auto-signing with identity.key: {body}"
    );

    // Now test the full HIGH-2 offline release-key contract:
    // 1. Even if an attacker compromises identity.key and signs a release with it,
    //    a client pinning a separate offline release_key MUST refuse it.
    let keygen_out = Command::new(bin())
        .args(["release", "keygen", "--out"])
        .arg(tmp.0.join("offline-release.key"))
        .output()
        .unwrap();
    assert!(keygen_out.status.success());
    let rel_pub = serde_json::from_slice::<Value>(&keygen_out.stdout).unwrap()["public_key"]
        .as_str()
        .unwrap()
        .to_string();

    // Sign releases/farmd using the server's transport identity.key (simulating server compromise).
    let evil_sign = Command::new(bin())
        .args(["release", "sign", "--key"])
        .arg(state.join("identity.key"))
        .args(["--dir"])
        .arg(&releases)
        .args([
            "--version",
            "9.9.9",
            "--platform-file",
            "linux-x86_64=farmd",
        ])
        .output()
        .unwrap();
    assert!(evil_sign.status.success());

    let tok_file = tmp.0.join("c1.token");
    std::fs::write(&tok_file, format!("{tok}\n")).unwrap();
    let target = tmp.0.join("installed-farmd");
    std::fs::write(&target, b"original-client").unwrap();

    // Empty release_keys -> fail closed (no-release-key)
    let err_empty = farmd::self_update::check_and_apply(
        &format!("http://{http_addr}/farm-api/v1"),
        &_server_key,
        &[],
        &tok,
        &tok_file,
        &target,
        &tmp.0,
        env!("CARGO_PKG_VERSION"),
        std::time::Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(
        err_empty.starts_with("no-release-key:"),
        "empty release_keys must fail closed: {err_empty}"
    );

    // Pinned offline release_key rejects server identity.key signature!
    let err_wrong = farmd::self_update::check_and_apply(
        &format!("http://{http_addr}/farm-api/v1"),
        &_server_key,
        std::slice::from_ref(&rel_pub),
        &tok,
        &tok_file,
        &target,
        &tmp.0,
        env!("CARGO_PKG_VERSION"),
        std::time::Duration::from_secs(10),
    )
    .unwrap_err();
    assert!(
        err_wrong.starts_with("bad-release-signature:"),
        "identity.key-signed release must fail verification against offline release key: {err_wrong}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"original-client");

    // Pre-signing with the real offline release key serves & verifies cleanly.
    let good_sign = Command::new(bin())
        .args(["release", "sign", "--key"])
        .arg(tmp.0.join("offline-release.key"))
        .args(["--dir"])
        .arg(&releases)
        .args([
            "--version",
            "9.9.9",
            "--platform-file",
            "linux-x86_64=farmd",
        ])
        .output()
        .unwrap();
    assert!(good_sign.status.success());
    let (st2, body2) = http_get_auth(&http_addr, "/farm-api/v1/releases", &tok);
    assert_eq!(st2, 200);
    let m2: farmd::self_update::ReleaseManifest = serde_json::from_str(&body2).unwrap();
    assert_eq!(m2.releases.len(), 1);
    farmd::self_update::verify_release(&m2.releases[0], b"unsigned-binary", &[rel_pub]).unwrap();
}

#[test]
fn high7_install_gui_plan_rejects_code_file_and_never_execs_arbitrary_prefix() {
    let tmp = TempDir::new("high7");
    let mut child = Command::new(bin())
        .args(["install", "gui", "--no-open", "--listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let url = loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "installer exited before printing installer_url");
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if let Some(u) = v["installer_url"].as_str() {
                break u.to_string();
            }
        }
    };
    let _guard = KillOnDrop(child);

    let (base, frag) = url.split_once('#').unwrap();
    let addr = base.trim_start_matches("http://").trim_end_matches('/');
    let code = frag.trim_start_matches("code=");

    // Exchange handoff code for session token (empty POST body).
    let (st_ex, body_ex) = {
        let req = format!(
            "POST /api/handoff HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]);
        let st: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (st, String::from_utf8_lossy(&raw[split + 4..]).to_string())
    };
    assert_eq!(st_ex, 200, "exchange failed: {body_ex}");
    let session_tok = serde_json::from_str::<Value>(&body_ex).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Arbitrary binary at attacker-supplied prefix MUST NOT be executed by /api/plan!
    let evil_prefix = tmp.0.join("evil-prefix");
    let evil_bin_dir = evil_prefix.join("bin");
    std::fs::create_dir_all(&evil_bin_dir).unwrap();
    let pwned_marker = tmp.0.join("pwned.marker");
    let evil_bin = evil_bin_dir.join("farmd");
    std::fs::write(
        &evil_bin,
        format!(
            "#!/bin/sh\necho pwned > \"{}\"\necho farmd 0.0.1\n",
            pwned_marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&evil_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (st_plan, body_plan) = http_post_json(
        addr,
        "/api/plan",
        &json!({
            "schema": "farmd/install-request/v1",
            "prefix": evil_prefix,
            "config_dir": tmp.0.join("cfg"),
            "units_dir": tmp.0.join("units"),
            "tray_autostart": false,
            "client": {
                "server": "https://farm.example.com/farm-api/v1",
                "server_key": "a".repeat(64),
                "token_file": tmp.0.join("tok"),
                "backend_config": null,
                "worker_config": null
            }
        }),
        &[("Authorization", &format!("Bearer {session_tok}"))],
    );
    assert_eq!(st_plan, 200, "plan body: {body_plan}");
    assert!(
        !pwned_marker.exists(),
        "POST /api/plan executed attacker-controlled <prefix>/bin/farmd!"
    );

    // 2. HTTP POST /api/plan MUST reject connection_code_file (CLI-only).
    let secret_file = tmp.0.join("secret.txt");
    std::fs::write(&secret_file, "farmd1_bogus").unwrap();
    let (st_cf, body_cf) = http_post_json(
        addr,
        "/api/plan",
        &json!({
            "schema": "farmd/install-request/v1",
            "prefix": tmp.0.join("p2"),
            "config_dir": tmp.0.join("c2"),
            "units_dir": tmp.0.join("u2"),
            "tray_autostart": false,
            "connection_code_file": secret_file,
            "client": {
                "server": "https://farm.example.com/farm-api/v1",
                "server_key": "a".repeat(64),
                "token_file": tmp.0.join("tok2"),
                "backend_config": null,
                "worker_config": null
            }
        }),
        &[("Authorization", &format!("Bearer {session_tok}"))],
    );
    assert_eq!(st_cf, 200);
    let plan_cf: Value = serde_json::from_str(&body_cf).unwrap();
    assert!(
        plan_cf["error"]
            .as_str()
            .unwrap_or("")
            .contains("connection_code_file"),
        "expected /api/plan to refuse connection_code_file over HTTP, got: {body_cf}"
    );
}

#[test]
fn high1_wire_authenticates_header_before_reading_or_parsing_body() {
    let tmp = TempDir::new("high1-prebody");
    let state = tmp.0.join("server");
    let releases = tmp.0.join("releases");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();

    let (_srv, _wire, http_addr, _key) = start_server(&state, &releases);

    // 1. Garbage non-JSON body with no Authorization header -> MUST be 401 (never 400 bad-json).
    let req_garbage = format!(
        "POST /farm-api/v1/wire HTTP/1.1\r\nHost: {http_addr}\r\nContent-Type: text/plain\r\nContent-Length: 17\r\nConnection: close\r\n\r\nnot-json-at-all!!"
    );
    let mut s = TcpStream::connect(&http_addr).unwrap();
    s.write_all(req_garbage.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let head = String::from_utf8_lossy(&raw);
    assert!(
        head.starts_with("HTTP/1.1 401 "),
        "unauthenticated non-JSON POST /wire must return 401 before JSON parse; got: {head}"
    );

    // 2. Stalled huge body (Content-Length: 2000000, ZERO body bytes sent) with no token ->
    //    server MUST respond 401 immediately without waiting for or reading the body!
    let req_stalled = format!(
        "POST /farm-api/v1/wire HTTP/1.1\r\nHost: {http_addr}\r\nContent-Length: 2000000\r\nConnection: close\r\n\r\n"
    );
    let mut s2 = TcpStream::connect(&http_addr).unwrap();
    s2.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    s2.write_all(req_stalled.as_bytes()).unwrap();
    let mut raw2 = Vec::new();
    s2.read_to_end(&mut raw2).unwrap();
    let head2 = String::from_utf8_lossy(&raw2);
    assert!(
        head2.starts_with("HTTP/1.1 401 "),
        "unauthenticated stalled POST /wire must answer 401 before reading body; got: {head2}"
    );

    // 3. Oversized unauthenticated /challenge (>16 KiB) -> 413 before reading body.
    let req_big_ch = format!(
        "POST /farm-api/v1/challenge HTTP/1.1\r\nHost: {http_addr}\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n"
    );
    let mut s3 = TcpStream::connect(&http_addr).unwrap();
    s3.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    s3.write_all(req_big_ch.as_bytes()).unwrap();
    let mut raw3 = Vec::new();
    s3.read_to_end(&mut raw3).unwrap();
    let head3 = String::from_utf8_lossy(&raw3);
    assert!(
        head3.starts_with("HTTP/1.1 413 "),
        "oversized /challenge must return 413 before reading body; got: {head3}"
    );
}

#[test]
fn approved_worker_can_upload_a_native_sized_artifact_over_http() {
    let tmp = TempDir::new("large-worker-upload");
    let (_srv, wire, http, key) = start_server(&tmp.0, &tmp.0);
    let mint = |id: &str, role: &str| {
        let out = Command::new(bin())
            .args(["token", "mint", "--state"])
            .arg(&tmp.0)
            .args(["--id", id, "--role", role])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let submitter = mint("submitter", "submitter");
    let approved = mint("build-worker", "worker");
    let other = mint("other-worker", "worker");
    let grant = tmp.0.join("https-upload-workers.json");
    let set_grant = |token: &str| {
        std::fs::write(
            &grant,
            json!({"build-worker": farmd::sha256_hex(token.as_bytes())}).to_string(),
        )
        .unwrap();
    };
    let reject_before_body = |token: Option<&str>, content_len: usize, status| {
        let mut stream = TcpStream::connect(&http).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        write!(
            stream,
            "POST /farm-api/v1/wire HTTP/1.1\r\nHost: {http}\r\n"
        )
        .unwrap();
        if let Some(token) = token {
            write!(stream, "Authorization: Bearer {token}\r\n").unwrap();
        }
        write!(stream, "Content-Length: {content_len}\r\n\r\n").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(line.starts_with(&format!("HTTP/1.1 {status} ")), "{line}");
    };
    let artifact = vec![0x9b; 40_987_255];
    let large_len = artifact.len().div_ceil(3) * 4;
    reject_before_body(None, large_len, 401);
    reject_before_body(Some(&approved), large_len, 413);
    set_grant(&other);
    reject_before_body(Some(&approved), large_len, 413);
    set_grant(&approved);
    reject_before_body(Some(&other), large_len, 413);
    reject_before_body(Some(&submitter), large_len, 413);
    reject_before_body(Some(&approved), 96 << 20, 413);
    let (status, _) = http_post_json(
        &http,
        "/farm-api/v1/wire",
        &json!({"verb": "ping", "body": {"padding": "x".repeat(4 << 20)}}),
        &[("Authorization", &format!("Bearer {approved}"))],
    );
    assert_eq!(status, 413);

    let ad = json!({"ad": {"labels": [], "profiles": [{"name": "check", "classes": ["ci"]}],
        "allowed_submitters": [], "slots": 1, "cpus": 1, "memory_bytes": 1024, "disk_bytes": 1024,
        "free_cpus": 1, "free_memory_bytes": 1024, "free_disk_bytes": 1024,
        "running": 0, "vetoed": false, "can_claim": true}});
    farmd::request(&wire, &key, Some(&approved), "claim", ad.clone(), &[]).unwrap();
    let job = farmd::request(
        &wire,
        &key,
        Some(&submitter),
        "submit",
        json!({"idempotency_key": "large-artifact", "label": "large-artifact",
            "class": "ci", "profile": "check", "input": {"kind": "none"},
            "resources": {"cpus": 1, "memory_bytes": 0, "disk_bytes": 0, "exclusive": false},
            "requirements": [], "timeout_secs": 120, "max_attempts": 1,
            "outputs": ["outputs.tar.zst"]}),
        &[],
    )
    .unwrap()
    .0;
    let claim = farmd::request(&wire, &key, Some(&approved), "claim", ad, &[])
        .unwrap()
        .0;
    assert_eq!(claim["job"]["id"], job["job"]["id"]);
    let (result, _) = farmd::request(
        &format!("http://{http}/farm-api/v1"),
        &key,
        Some(&approved),
        "upload",
        json!({"job_id": job["job"]["id"], "generation": claim["generation"],
            "path": "outputs.tar.zst"}),
        &artifact,
    )
    .unwrap();
    let sha = farmd::sha256_hex(&artifact);
    assert_eq!(
        result["job"]["artifacts"][0],
        json!({"path": "outputs.tar.zst", "sha256": sha, "bytes": artifact.len()})
    );
    assert_eq!(
        farmd::sha256_hex(&std::fs::read(tmp.0.join("blobs").join(&sha)).unwrap()),
        sha
    );
}

#[test]
fn success_requires_actual_output_receipts_even_when_the_worker_reports_exit_zero() {
    let tmp = TempDir::new("required-result");
    let (_server, wire, _, key) = start_server(&tmp.0, &tmp.0);
    let mint = |id: &str, role: &str| {
        let output = Command::new(bin())
            .args(["token", "mint", "--state"])
            .arg(&tmp.0)
            .args(["--id", id, "--role", role])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let submitter = mint("sender", "submitter");
    let worker = mint("builder", "worker");
    let ad = json!({"ad": {"labels": [], "profiles": [{"name": "check", "classes": ["ci"]},
            {"name": "validate-normal-v1", "classes": ["ci"]}],
        "allowed_submitters": [], "slots": 1, "cpus": 1, "memory_bytes": 1024, "disk_bytes": 1024,
        "free_cpus": 1, "free_memory_bytes": 1024, "free_disk_bytes": 1024,
        "running": 0, "vetoed": false, "can_claim": true}});
    for (submission_key, profile, path, upload, expected) in [
        ("absent", "check", "summary.json", false, "failed"),
        ("present", "check", "summary.json", true, "succeeded"),
        (
            "compressed",
            "validate-normal-v1",
            "validate.log.zst",
            true,
            "succeeded",
        ),
    ] {
        let outputs = if profile == "check" {
            vec![path]
        } else {
            vec![path, "validate.log"]
        };
        let submitted = farmd::request(
            &wire,
            &key,
            Some(&submitter),
            "submit",
            json!({"idempotency_key": submission_key, "label": submission_key, "class": "ci",
                   "profile": profile, "input": {"kind": "none"},
                   "resources": {"cpus": 1, "memory_bytes": 0, "disk_bytes": 0, "exclusive": false},
                   "requirements": [], "timeout_secs": 120, "max_attempts": 1,
                   "outputs": outputs}),
            &[],
        )
        .unwrap()
        .0;
        let id = &submitted["job"]["id"];
        let claim = farmd::request(&wire, &key, Some(&worker), "claim", ad.clone(), &[])
            .unwrap()
            .0;
        assert_eq!(&claim["job"]["id"], id);
        let generation = &claim["generation"];
        if upload {
            farmd::request(
                &wire,
                &key,
                Some(&worker),
                "upload",
                json!({"job_id": id, "generation": generation, "path": path}),
                b"{}",
            )
            .unwrap();
        }
        // Exercise wrong worker beliefs in both directions (e.g. a lost reply).
        let said_missing = if profile != "check" {
            vec!["validate.log"]
        } else if upload {
            vec![path]
        } else {
            vec![]
        };
        let reported = farmd::request(
            &wire,
            &key,
            Some(&worker),
            "report",
            json!({"job_id": id, "generation": generation, "outcome": "succeeded",
                   "reason": "exit 0", "exit_code": 0, "missing_outputs": said_missing}),
            &[],
        )
        .unwrap()
        .0;
        assert_eq!(reported["job"]["state"], expected);
        if !upload {
            assert!(
                reported["job"]["result_reason"]
                    .as_str()
                    .unwrap()
                    .starts_with("artifact-missing:")
            );
        }
        let actual_missing = if upload { json!([]) } else { json!([path]) };
        assert_eq!(reported["job"]["missing_outputs"], actual_missing);
    }
}

#[test]
fn a_changed_forwarded_address_leaves_the_legacy_challenge_uncredited() {
    let tmp = TempDir::new("challenge-proxy-address");
    let (_srv, _, addr, _) = start_server(&tmp.0, &tmp.0);
    let cmd = Command::new(bin())
        .args(["token", "mint", "--state"])
        .arg(&tmp.0)
        .args(["--id", "worker", "--role", "worker"])
        .output()
        .unwrap();
    assert!(cmd.status.success());
    let auth = format!("Bearer {}", String::from_utf8(cmd.stdout).unwrap().trim());
    let challenge_headers = [("X-Forwarded-For", "192.0.2.1")];
    for index in 0..60 {
        let nonce = format!("{index:064x}");
        assert_eq!(
            http_post_json(
                &addr,
                "/challenge",
                &json!({"challenge": nonce}),
                &challenge_headers
            )
            .0,
            200
        );
        assert_eq!(
            http_post_json(
                &addr,
                "/wire",
                &json!({"verb":"ping","body":{}}),
                &[
                    ("Authorization", &auth),
                    ("X-Farm-Challenge", &nonce),
                    ("X-Forwarded-For", "192.0.2.2")
                ]
            )
            .0,
            200
        );
    }
    assert_eq!(
        http_post_json(
            &addr,
            "/challenge",
            &json!({"challenge": format!("{:064x}", 60)}),
            &challenge_headers
        )
        .0,
        429
    );
}

#[test]
fn a_pending_worker_cannot_move_requests_out_of_the_shared_challenge_budget() {
    let tmp = TempDir::new("unapproved-worker-budget");
    let (_server, _, addr, key) = start_server(&tmp.0, &tmp.0);
    let minted = Command::new(bin())
        .args(["token", "mint", "--state"])
        .arg(&tmp.0)
        .args(["--id", "pending-worker", "--role", "worker", "--waiting"])
        .output()
        .unwrap();
    assert!(minted.status.success());
    let token = String::from_utf8(minted.stdout).unwrap();
    let auth = format!("Bearer {}", token.trim());
    for index in 0..60 {
        let nonce = format!("{index:064x}");
        assert_eq!(
            http_post_json(&addr, "/challenge", &json!({"challenge": nonce}), &[]).0,
            200
        );
        let _ = http_post_json(
            &addr,
            "/wire",
            &json!({"verb":"ping","body":{}}),
            &[("Authorization", &auth), ("X-Farm-Challenge", &nonce)],
        );
    }
    let refused = farmd::request_with_deadline(
        &format!("http://{addr}/farm-api/v1"),
        &key,
        Some(token.trim()),
        "claim",
        json!({}),
        &[],
        std::time::Duration::from_millis(250),
    )
    .unwrap_err();
    assert!(refused.contains("HTTP 429"), "{refused}");
}

#[test]
fn registered_workers_can_claim_when_the_shared_challenge_window_is_full() {
    let tmp = TempDir::new("shared-worker-ip");
    let (_srv, _, addr, key) = start_server(&tmp.0, &tmp.0);
    let workers = ["work-one", "work-two"].map(|id| {
        let out = Command::new(bin())
            .args(["token", "mint", "--state"])
            .arg(&tmp.0)
            .args(["--id", id, "--role", "worker"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    });
    let challenge = |n: u64, headers: &[(&str, &str)]| {
        let nonce = format!("{n:064x}");
        http_post_json(&addr, "/challenge", &json!({"challenge": nonce}), headers).0
    };
    for n in 0..60 {
        assert_eq!(challenge(n, &[]), 200);
    }
    assert_eq!(challenge(60, &[]), 429);
    let fake_proof = format!("{:064x}.{}.{:064x}.{:064x}", 0, farmd::now_ms(), 60, 0);
    assert_eq!(
        challenge(60, &[("X-Farm-Worker-Challenge", &fake_proof)]),
        429
    );

    let url = format!("http://{addr}/farm-api/v1");
    let ad = json!({"ad": {"labels": [], "profiles": [{"name": "check", "classes": ["ci"]}],
        "allowed_submitters": [], "slots": 1, "cpus": 1, "memory_bytes": 1024, "disk_bytes": 1024,
        "free_cpus": 1, "free_memory_bytes": 1024, "free_disk_bytes": 1024,
        "running": 0, "vetoed": false, "can_claim": true}});
    for token in workers {
        let (reply, _) = farmd::request_with_deadline(
            &url,
            &key,
            Some(&token),
            "claim",
            ad.clone(),
            &[],
            std::time::Duration::from_secs(4),
        )
        .unwrap();
        assert!(reply["job"].is_null());
    }
    assert_eq!(challenge(61, &[]), 429);
}

#[test]
fn shared_address_workers_do_not_exhaust_the_unanswered_challenge_limit() {
    let tmp = TempDir::new("worker-challenge");
    let (_srv, _, addr, _) = start_server(&tmp.0, &tmp.0);
    let workers = ["one", "two"].map(|id| {
        let out = Command::new(bin())
            .args(["token", "mint", "--state"])
            .arg(&tmp.0)
            .args(["--id", id, "--role", "worker"])
            .output()
            .unwrap();
        assert!(out.status.success());
        format!("Bearer {}", String::from_utf8(out.stdout).unwrap().trim())
    });
    let challenge =
        |nonce: &str| http_post_json(&addr, "/challenge", &json!({"challenge": nonce}), &[]).0;
    let ping = |nonce: &str, auth: &str| {
        http_post_json(
            &addr,
            "/wire",
            &json!({"verb":"ping","body":{}}),
            &[("X-Farm-Challenge", nonce), ("Authorization", auth)],
        )
        .0
    };
    for i in 0..112 {
        let nonce = format!("{i:064x}");
        assert_eq!(challenge(&nonce), 200);
        assert_eq!(ping(&nonce, &workers[i % 2]), 200);
    }
    for i in 112..172 {
        assert_eq!(challenge(&format!("{i:064x}")), 200);
    }
    assert_eq!(ping(&format!("{:064x}", 112), "Bearer invalid"), 401);
    assert_eq!(challenge(&format!("{:064x}", 172)), 429);
}

/// A computer the operator holds back is offered no release, over the listing
/// and the download alike; everybody else is. An unreadable list holds
/// everybody back.
#[test]
fn a_held_computer_is_offered_no_update_and_a_broken_list_holds_everybody() {
    let tmp = TempDir::new("update-holds");
    let (state, releases) = (tmp.0.join("server"), tmp.0.join("releases"));
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&releases).unwrap();
    let (_srv, _wire, http_addr, _server_key) = start_server(&state, &releases);
    let farmd = |args: &[&std::ffi::OsStr]| {
        let out = Command::new(bin()).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let mint = |id: &str| {
        farmd(&[
            "token".as_ref(),
            "mint".as_ref(),
            "--state".as_ref(),
            state.as_os_str(),
            "--id".as_ref(),
            id.as_ref(),
            "--role".as_ref(),
            "worker".as_ref(),
        ])
    };
    let (held, free) = (mint("held"), mint("free"));
    let key = tmp.0.join("offline.key");
    farmd(&[
        "release".as_ref(),
        "keygen".as_ref(),
        "--out".as_ref(),
        key.as_os_str(),
    ]);
    std::fs::write(releases.join("farmd"), b"the next program").unwrap();
    farmd(&[
        "release".as_ref(),
        "sign".as_ref(),
        "--key".as_ref(),
        key.as_os_str(),
        "--dir".as_ref(),
        releases.as_os_str(),
        "--version".as_ref(),
        "9.9.9".as_ref(),
        "--platform-file".as_ref(),
        "linux-x86_64=farmd".as_ref(),
    ]);
    let offered = |token: &str| {
        let (status, body) = http_get_auth(&http_addr, "/farm-api/v1/releases", token);
        assert_eq!(status, 200, "{body}");
        let listed = serde_json::from_str::<Value>(&body).unwrap()["releases"]
            .as_array()
            .unwrap()
            .len()
            == 1;
        let (status, _) = http_get_auth(&http_addr, "/farm-api/v1/releases/linux-x86_64", token);
        assert_eq!(listed, status == 200, "listing and download must agree");
        listed
    };
    assert!(offered(&held) && offered(&free));
    let holds = state.join("update-holds.json");
    std::fs::write(&holds, r#"["held"]"#).unwrap();
    assert!(!offered(&held), "a held computer was offered a release");
    assert!(offered(&free));
    std::fs::write(&holds, r#"["held""#).unwrap();
    assert!(
        !offered(&held) && !offered(&free),
        "a broken list published"
    );
    std::fs::remove_file(&holds).unwrap();
    assert!(offered(&held));
}
