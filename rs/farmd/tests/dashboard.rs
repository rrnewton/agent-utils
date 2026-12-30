//! `farmd dashboard` and `farmd tray --once` (#3105
//! farmd-tray-dashboard): the real binary against checked-in
//! fixtures, spoken to in raw HTTP so the guards are the server's
//! and not a client's manners. No farm, no credential, and no
//! browser here; the screenshots are a separate script.

// Not on Windows: the live case starts a queue server with a worker config; the Windows CI smoke drives the fixtures instead.
#![cfg(not(windows))]

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_farmd");

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("dashboard-{name}.json"))
}

/// A running dashboard on a fixture, with the address and token
/// from the one line it prints.
struct Dashboard {
    child: Child,
    addr: String,
    token: String,
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Dashboard {
    fn start(name: &str) -> Dashboard {
        Self::start_args(&[
            "--fixture",
            fixture(name).to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
        ])
    }

    fn start_args(args: &[&str]) -> Dashboard {
        let mut child = Command::new(BIN)
            .arg("dashboard")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let v: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("dashboard's first line isn't JSON: {e}: {line}"));
        assert!(matches!(v["source"].as_str(), Some("fixture" | "live")));
        let url = v["dashboard"].as_str().unwrap();
        let (addr, token) = url
            .strip_prefix("http://")
            .and_then(|u| u.split_once("/#token="))
            .unwrap_or_else(|| panic!("unexpected dashboard URL {url}"));
        assert_eq!(token.len(), 64, "256 bits of hex: {url}");
        Dashboard {
            child,
            addr: addr.to_string(),
            token: token.to_string(),
        }
    }

    /// One raw request, returning status, head, and body. Raw on
    /// purpose: a client library would fix up the Host header and
    /// hide exactly what these tests are for.
    fn raw(&self, request: &str) -> (u16, String, String) {
        self.try_raw(request).unwrap()
    }

    /// `raw`, for a caller the server may turn away by closing its socket.
    fn try_raw(&self, request: &str) -> std::io::Result<(u16, String, String)> {
        let mut stream = TcpStream::connect(&self.addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.write_all(request.as_bytes())?;
        let mut all = String::new();
        stream.read_to_string(&mut all)?;
        if all.is_empty() {
            return Err(std::io::ErrorKind::ConnectionReset.into());
        }
        let (head, body) = all.split_once("\r\n\r\n").unwrap_or((&all, ""));
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("no status in {all:?}"));
        Ok((status, head.to_string(), body.to_string()))
    }

    fn get(&self, path: &str, extra: &str) -> (u16, String, String) {
        self.raw(&format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{extra}\r\n",
            self.addr
        ))
    }

    fn authed(&self, path: &str) -> (u16, String, String) {
        self.get(path, &format!("Authorization: Bearer {}\r\n", self.token))
    }
}

fn run(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(BIN).args(args).output().unwrap();
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn the_data_endpoints_want_the_token_and_the_shell_has_no_data() {
    let d = Dashboard::start("busy");
    for path in ["/api/dashboard.json", "/api/dashboard.html"] {
        let (status, head, body) = d.get(path, "");
        assert_eq!(status, 401, "{path}");
        assert!(head.contains("WWW-Authenticate: Bearer"), "{head}");
        assert!(!body.contains("desk1"), "{path} leaked without a token");
        assert_eq!(
            d.get(path, "Authorization: Bearer 0000\r\n").0,
            401,
            "{path} took a wrong token"
        );
        // The token as a query string isn't a token: it rides the
        // fragment and an Authorization header, nowhere a log sees.
        assert_eq!(d.get(&format!("{path}?token={}", d.token), "").0, 404);
    }
    let (status, head, body) = d.get("/", "");
    assert_eq!(status, 200);
    assert!(body.contains("farmd dashboard"));
    assert!(!body.contains("desk1") && !body.contains(&d.token));
    for said in [
        "Content-Security-Policy: default-src 'none'",
        "script-src 'self'",
        "frame-ancestors 'none'",
        "X-Content-Type-Options: nosniff",
        "Referrer-Policy: no-referrer",
        "Cache-Control: no-store",
        "Connection: close",
    ] {
        assert!(head.contains(said), "{said} missing from {head}");
    }
    assert!(!head.contains("Access-Control"), "no CORS, ever: {head}");
    assert!(!head.contains("Set-Cookie"), "{head}");
}

#[test]
fn rebinding_foreign_origins_and_other_methods_get_nothing() {
    let d = Dashboard::start("busy");
    let cases = [
        (
            format!(
                "GET /api/dashboard.json HTTP/1.1\r\nHost: evil.example\r\n\
                 Authorization: Bearer {}\r\n\r\n",
                d.token
            ),
            421,
        ),
        (
            format!(
                "GET /api/dashboard.json HTTP/1.1\r\nHost: {}\r\n\
                 Origin: https://evil.example\r\nAuthorization: Bearer {}\r\n\r\n",
                d.addr, d.token
            ),
            403,
        ),
        (
            format!(
                "POST /api/dashboard.json HTTP/1.1\r\nHost: {}\r\n\
                 Authorization: Bearer {}\r\n\r\n",
                d.addr, d.token
            ),
            405,
        ),
        (
            format!(
                "OPTIONS /api/dashboard.json HTTP/1.1\r\nHost: {}\r\n\
                 Origin: https://evil.example\r\n\r\n",
                d.addr
            ),
            405,
        ),
        (
            format!(
                "GET /api/dashboard.json HTTP/1.1\r\nHost: {}\r\nHost: evil.example\r\n\r\n",
                d.addr
            ),
            400,
        ),
        (
            format!(
                "GET / HTTP/1.1\r\nHost: {}\r\nTransfer-Encoding: chunked\r\n\r\n",
                d.addr
            ),
            400,
        ),
        (
            format!("GET /../health HTTP/1.1\r\nHost: {}\r\n\r\n", d.addr),
            404,
        ),
    ];
    for (request, want) in cases {
        let (status, _head, body) = d.raw(&request);
        assert_eq!(status, want, "{request:?}");
        assert!(!body.contains("desk1"), "{request:?} leaked");
    }
    // A head past the cap is shed by name, not read forever.
    let big = format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nX-Pad: {}\r\n\r\n",
        d.addr,
        "a".repeat(40_000)
    );
    assert_eq!(d.raw(&big).0, 431);
}

#[test]
fn the_json_is_the_typed_snapshot_and_carries_no_paths() {
    let d = Dashboard::start("busy");
    let (status, head, body) = d.authed("/api/dashboard.json");
    assert_eq!(status, 200);
    assert!(head.contains("application/json"), "{head}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "control",
            "donated",
            "gpu",
            "health",
            "local_capacity",
            "local_storage",
            "schema",
            "source",
            "virtual_machines"
        ],
        "the whole v1 surface, every key always present"
    );
    assert_eq!(v["schema"], "farmd/dashboard/v1");
    assert_eq!(v["source"], "fixture");
    assert_eq!(v["health"]["schema"], "farmd/health/v1");
    assert_eq!(v["health"]["jobs"]["by_state"]["running"], 3);
    assert_eq!(v["local_capacity"]["cpu_millicores"], 16000);
    assert_eq!(v["gpu"]["reason"], "no-gpu-model");
    assert_eq!(v["gpu"]["device_count"], Value::Null);
    assert_eq!(v["virtual_machines"]["kvm_profiles"], 1);
    assert_eq!(v["virtual_machines"]["installed"], Value::Null);
    assert_eq!(v["donated"]["scope"], "retained-terminal-only");
    assert_eq!(v["donated"]["terminal_jobs"], 423);
    assert_eq!(v["donated"]["cpu_time_ms"], Value::Null);
    let tiers = v["local_storage"]["tiers"].as_array().unwrap();
    assert_eq!(tiers.len(), 5);
    assert_eq!(v["local_storage"]["status"], "degraded");
    assert_eq!(
        v["local_storage"]["findings"][0]["code"],
        "storage-available-under-worst-case"
    );
    assert_eq!(v["local_storage"]["findings"][0]["filesystem"], "attempts");
    assert!(v["local_storage"]["worst_case_outside"]
        .as_array()
        .unwrap()
        .contains(&Value::from("attempt-custody-not-proven-removed")));
    assert_eq!(tiers[2]["tier"], "attempts");
    assert!(tiers[2]["available_bytes"].as_u64().unwrap() > 0);
    for canary in ["/home/", "/run/", "worker.json", "token"] {
        assert!(!body.contains(canary), "{canary} in the snapshot");
    }
}

#[test]
fn each_fixture_renders_its_state_with_the_local_panels_current() {
    for (name, dot, said) in [
        ("busy", "dot green", "Running 3 jobs"),
        ("degraded", "dot amber", "High-priority jobs are waiting"),
        ("down", "dot red", "Can't reach the farm"),
    ] {
        let d = Dashboard::start(name);
        let (status, _head, page) = d.authed("/api/dashboard.html");
        assert_eq!(status, 200, "{name}");
        assert!(page.contains(dot), "{name} isn't {dot}");
        assert!(page.contains(said), "{name} lacks {said}");
        assert!(page.contains("Sample snapshot"), "{name}");
        // These fixtures have configured capacity and no bound worker.
        assert!(!page.contains("Machine:"), "{name}");
        if name == "down" {
            assert!(page.contains("<h2>Configured capacity</h2>"), "{name}");
            assert!(page.contains("16 CPU · 64.0 GiB"), "{name}");
        } else {
            assert!(page.contains("<span>CPU</span>"), "{name}");
            assert!(page.contains("<span>RAM</span>"), "{name}");
        }
        assert!(page.contains("Technical details"), "{name}");
        assert!(page.contains("Not yet measured:"), "{name}");
        assert!(!page.contains("/home/"), "{name} carries a path");
        assert!(
            !page.contains("style="),
            "{name} needs inline style the CSP forbids"
        );
        assert!(!page.contains("<script"), "{name} renders a script");
    }
}

#[test]
fn tray_once_prints_the_state_and_a_bare_tray_needs_a_bus() {
    for (name, color, icon) in [
        ("busy", "green", "busy"),
        ("degraded", "amber", "degraded"),
        ("down", "red", "down"),
    ] {
        let (code, stdout, stderr) = run(&[
            "tray",
            "--once",
            "--fixture",
            fixture(name).to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "{name}: {stderr}");
        let v: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(v["schema"], "farmd/tray/v1");
        assert_eq!(v["color"], color, "{name}");
        assert_eq!(v["icon"], icon, "{name}");
        let menu = v["menu"].as_array().unwrap();
        assert_eq!(menu[0]["id"], "header");
        assert!(menu[0]["label"]
            .as_str()
            .unwrap()
            .contains("job farm client"));
        assert_eq!(menu[1]["id"], "status");
        assert_eq!(menu[2]["id"], "open-dashboard");
        assert_eq!(menu[2]["label"], "Open farmd dashboard");
        assert_eq!(menu[2]["default"], true);
        assert!(!stdout.contains("http") && !stdout.contains("token"));
    }
    // A bare tray is the Linux adapter, and a box with no session
    // bus refuses by name rather than drawing nothing.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_farmd"))
        .args(["tray", "--fixture", fixture("busy").to_str().unwrap()])
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("tray-no-session-bus"));
}

#[test]
fn the_listen_address_and_the_fixture_are_refused_by_name() {
    let busy = fixture("busy");
    let busy = busy.to_str().unwrap();
    for (args, said) in [
        (
            vec!["dashboard", "--fixture", busy, "--listen", "0.0.0.0:0"],
            "non-loopback-listen",
        ),
        (
            vec!["dashboard", "--fixture", busy, "--listen", "[::]:0"],
            "non-loopback-listen",
        ),
        (
            vec!["dashboard", "--fixture", busy, "--listen", "localhost:0"],
            "bad-listen",
        ),
        (
            vec![
                "dashboard",
                "--fixture",
                busy,
                "--listen",
                "unix:/tmp/x.sock",
            ],
            "bad-listen",
        ),
        (
            vec!["dashboard", "--fixture", busy, "--config", "worker.json"],
            "bad-fixture",
        ),
        (
            vec!["dashboard", "--fixture", busy, "--server", "127.0.0.1:7411"],
            "bad-fixture",
        ),
        (
            vec!["dashboard", "--fixture", "/nonexistent.json"],
            "bad-fixture",
        ),
        // A timeout a replay can't honour refuses, in range or not:
        // silently ignoring it was the one option here that didn't
        // follow the surrounding rule.
        (
            vec!["dashboard", "--fixture", busy, "--timeout-ms", "2000"],
            "bad-fixture",
        ),
        (
            vec!["dashboard", "--fixture", busy, "--timeout-ms", "50"],
            "bad-fixture",
        ),
        (
            vec!["tray", "--once", "--fixture", busy, "--timeout-ms", "99999"],
            "bad-fixture",
        ),
        (vec!["dashboard"], "missing --token-file"),
    ] {
        let (code, _stdout, stderr) = run(&args);
        assert_eq!(code, 1, "{args:?}: {stderr}");
        assert!(stderr.contains(said), "{args:?} said {stderr}");
    }
    let (code, _out, stderr) = run(&[
        "dashboard",
        "--timeout-ms",
        "50",
        "--token-file",
        "t",
        "--server-key",
        "k",
    ]);
    assert_eq!(code, 1);
    assert!(stderr.contains("bad-timeout-ms"), "{stderr}");
    // Help names both commands and the credential in the URL.
    // Whitespace is flattened first: where a line happens to wrap
    // isn't part of the contract ("that\n  URL is a credential").
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let (code, stdout, _) = run(&["dashboard", "--help"]);
    assert_eq!(code, 0);
    let help = flat(&stdout);
    assert!(help.contains("that URL is a credential"), "{stdout}");
    for said in [
        "100..=10000",
        "two-second deadline",
        "disconnected banner",
        "Example:",
    ] {
        assert!(help.contains(said), "dashboard help lacks {said}: {stdout}");
    }
    let (code, stdout, _) = run(&["tray", "--help"]);
    assert_eq!(code, 0);
    let help = flat(&stdout);
    assert!(help.contains("StatusNotifierItem"), "{stdout}");
    for said in [
        "--config adds",
        "--fixture",
        "Exit 0 whenever a state prints, red included",
        "no storage tier is probed",
        "Example:",
    ] {
        assert!(help.contains(said), "tray help lacks {said}: {stdout}");
    }
}

#[test]
fn a_live_poll_with_the_backend_down_still_shows_this_machine() {
    use std::os::unix::fs::PermissionsExt;
    // Real config through the real loader, a real identity, and a
    // port nothing listens on: the donor's page while the server
    // is down is the case the tray exists for.
    let dir = std::env::temp_dir().join(format!("farmd-dashboard-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("state")).unwrap();
    let state = dir.join("server");
    let (code, key, stderr) = run(&["identity", "--state", state.to_str().unwrap()]);
    assert_eq!(code, 0, "{stderr}");
    let token = dir.join("admin.token");
    std::fs::write(&token, "not-a-real-token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = dir.join("worker.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "state_dir": dir.join("state"), "slots": 2, "cpus": 4,
            "memory_bytes": 8u64 * 1024 * 1024 * 1024,
            "disk_bytes": 50u64 * 1024 * 1024 * 1024,
            "profiles": {"h": {"argv": ["/bin/true"], "classes": ["ci"]}}
        })
        .to_string(),
    )
    .unwrap();
    // A bound-then-dropped port, so the refusal is real rather than
    // an assumption about what's on this machine.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = listener.local_addr().unwrap().to_string();
    drop(listener);
    let d = Dashboard::start_args(&[
        "--config",
        config.to_str().unwrap(),
        "--server",
        &dead,
        "--server-key",
        key.trim(),
        "--token-file",
        token.to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    let (status, _head, body) = d.authed("/api/dashboard.json");
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["source"], "live");
    assert_eq!(v["health"]["status"], "unavailable");
    assert_eq!(v["health"]["jobs"], Value::Null);
    assert_eq!(v["local_capacity"]["slots"], 2);
    assert_eq!(v["local_storage"]["status"], "ok");
    assert!(v["local_storage"]["tiers"].as_array().unwrap().len() >= 3);
    assert_eq!(v["donated"]["scope"], "unavailable");
    let canary = dir.to_str().unwrap();
    assert!(!body.contains(canary), "the config's paths leaked");
    let (_s, _h, page) = d.authed("/api/dashboard.html");
    assert!(page.contains("dot red"));
    assert!(
        !page.contains("Fixture"),
        "a live page called itself a fixture"
    );
    assert!(!page.contains(canary));
    // The tray against the same dead backend: red, and still exit 0,
    // because the colour is the verdict. No storage tier is probed
    // for it, so a hung mount couldn't delay this either.
    let (code, stdout, stderr) = run(&[
        "tray",
        "--once",
        "--config",
        config.to_str().unwrap(),
        "--server",
        &dead,
        "--server-key",
        key.trim(),
        "--token-file",
        token.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stderr}");
    let tray: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(tray["color"], "red");
    assert_eq!(tray["icon"], "down");
    assert!(!stdout.contains(canary));
    drop(d);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_connection_cap_sheds_readably_and_then_recovers() {
    let d = Dashboard::start("busy");
    // Sixteen neighbours trickling a head hold every slot, which no
    // loopback server can prevent before a head arrives. What it
    // can do is refuse the next caller readably, without stalling
    // the accept loop or growing a thread per excess connection,
    // and give the slots back when the heads end.
    let mut held = Vec::new();
    for _ in 0..16 {
        let mut stream = TcpStream::connect(&d.addr).unwrap();
        stream.write_all(b"GET /").unwrap();
        held.push(stream);
    }
    std::thread::sleep(Duration::from_millis(400));
    let started = std::time::Instant::now();
    let (status, _head, body) = d.get("/", "");
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("too-many-connections"), "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the shed stalled: {:?}",
        started.elapsed()
    );
    drop(held);
    // The handlers see closed sockets and free their slots; poll
    // briefly rather than sleeping a guessed amount. Until they do, the
    // server may close the socket without an answer.
    let request = format!(
        "GET /api/dashboard.json HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        d.addr, d.token
    );
    let mut status = 0;
    for _ in 0..50 {
        status = d.try_raw(&request).map_or(0, |answer| answer.0);
        if status == 200 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(status, 200, "the slots never came back");
}

#[test]
fn ipv6_loopback_binds_and_its_host_still_must_match() {
    if std::net::TcpListener::bind("[::1]:0").is_err() {
        eprintln!("no IPv6 loopback here; the [::1] bind stays unproven");
        return;
    }
    let d = Dashboard::start_args(&[
        "--fixture",
        fixture("busy").to_str().unwrap(),
        "--listen",
        "[::1]:0",
    ]);
    assert!(d.addr.starts_with("[::1]:"), "{}", d.addr);
    assert_eq!(d.authed("/api/dashboard.json").0, 200);
    assert_eq!(
        d.raw(&format!(
            "GET /api/dashboard.json HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
             Authorization: Bearer {}\r\n\r\n",
            d.addr.rsplit(':').next().unwrap(),
            d.token
        ))
        .0,
        421,
        "the v4 spelling of the same port isn't the bound address"
    );
    // A doubled Authorization over the real socket, too.
    assert_eq!(
        d.raw(&format!(
            "GET /api/dashboard.json HTTP/1.1\r\nHost: {}\r\n\
             Authorization: Bearer {}\r\nAuthorization: Bearer {}\r\n\r\n",
            d.addr, d.token, d.token
        ))
        .0,
        400
    );
}

#[test]
fn a_healthy_reference_server_serves_the_page_and_the_tray() {
    use std::os::unix::fs::PermissionsExt;
    // The live-and-answering case fixtures couldn't prove: a real
    // queue server, a real admin token, a real worker config. The
    // farm is empty, so health is degraded for want of a fresh
    // worker — reachable is the claim here, not busy. HTCondor
    // remains unproven, and the guide says so.
    let dir = std::env::temp_dir().join(format!("farmd-dashboard-healthy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("state/attempts")).unwrap();
    let state = dir.join("server");
    let token = dir.join("admin.token");
    std::fs::write(
        &token,
        farmd::server::mint(&state, "root", "admin").unwrap(),
    )
    .unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut server = Command::new(BIN)
        .args(["serve", "--state"])
        .arg(&state)
        .args(["--listen", "127.0.0.1:0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    let (addr, key) = (
        v["listening"].as_str().unwrap().to_string(),
        v["server_key"].as_str().unwrap().to_string(),
    );
    let config = dir.join("worker.json");
    std::fs::write(
        &config,
        serde_json::json!({
            "state_dir": dir.join("state"), "slots": 2, "cpus": 4,
            "memory_bytes": 8u64 * 1024 * 1024 * 1024,
            "disk_bytes": 50u64 * 1024 * 1024 * 1024,
            "profiles": {"h": {"argv": ["/bin/true"], "classes": ["ci"]}}
        })
        .to_string(),
    )
    .unwrap();
    let d = Dashboard::start_args(&[
        "--config",
        config.to_str().unwrap(),
        "--server",
        &addr,
        "--server-key",
        &key,
        "--token-file",
        token.to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    let (status, _head, body) = d.authed("/api/dashboard.json");
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["source"], "live");
    assert_eq!(v["health"]["backend"]["reachable"], true);
    assert_eq!(v["health"]["jobs"]["total"], 0);
    assert_eq!(v["health"]["workers"]["total"], 0);
    assert_eq!(v["donated"]["scope"], "retained-terminal-only");
    assert_eq!(v["donated"]["terminal_jobs"], 0);
    assert_eq!(v["local_storage"]["status"], "ok");
    assert_eq!(v["local_storage"]["relative_paths"], serde_json::json!([]));
    let (_s, _h, page) = d.authed("/api/dashboard.html");
    assert!(page.contains("No jobs running or queued"), "{page}");
    assert!(page.contains("data-source=\"live\""));
    assert!(!page.contains(dir.to_str().unwrap()));

    let (code, stdout, stderr) = run(&[
        "tray",
        "--once",
        "--config",
        config.to_str().unwrap(),
        "--server",
        &addr,
        "--server-key",
        &key,
        "--token-file",
        token.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stderr}");
    let tray: Value = serde_json::from_str(&stdout).unwrap();
    assert_ne!(
        tray["color"], "red",
        "an answering backend isn't red: {stdout}"
    );
    assert_eq!(tray["menu"][0]["id"], "header");
    assert_eq!(tray["menu"][2]["id"], "open-dashboard");
    drop(d);
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn control_buttons_and_job_log_endpoint_require_auth_and_update_state() {
    let d = Dashboard::start("busy");
    let body_light = r#"{"mode":"light"}"#;
    let unauth = d.raw(&format!(
        "POST /api/control HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n{}",
        d.addr,
        body_light.len(),
        body_light
    ));
    assert_eq!(unauth.0, 401);

    let authed = d.raw(&format!(
        "POST /api/control HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{}",
        d.addr,
        d.token,
        body_light.len(),
        body_light
    ));
    assert_eq!(authed.0, 200, "{}", authed.2);
    let (_s, _h, page) = d.authed("/api/dashboard.html");
    assert!(
        page.contains("dot amber"),
        "light mode should turn amber: {page}"
    );
    assert!(page.contains("Light"), "{page}");

    let body_pause = r#"{"mode":"paused","pause_minutes":60}"#;
    let paused = d.raw(&format!(
        "POST /api/control HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{}",
        d.addr,
        d.token,
        body_pause.len(),
        body_pause
    ));
    assert_eq!(paused.0, 200, "{}", paused.2);
    let (_s, _h, page2) = d.authed("/api/dashboard.html");
    assert!(
        page2.contains("dot grey"),
        "paused mode should turn grey: {page2}"
    );
    assert!(page2.contains("Resume"), "{page2}");

    let (log_status, _lh, log_body) = d.authed("/api/job-log?job=job-000042");
    assert_eq!(log_status, 200, "{log_body}");
    assert!(log_body.contains("job-000042"), "{log_body}");
}

#[test]
fn handoff_dashboard_mints_fresh_codes_on_the_same_port() {
    let mut child = Command::new(BIN)
        .args([
            "dashboard",
            "--handoff",
            "--fixture",
            fixture("busy").to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line1 = String::new();
    out.read_line(&mut line1).unwrap();
    let url1 = serde_json::from_str::<Value>(&line1).unwrap()["dashboard"]
        .as_str()
        .unwrap()
        .to_string();
    let (base1, code1) = url1.split_once("/#code=").unwrap();

    stdin.write_all(b"mint\n").unwrap();
    stdin.flush().unwrap();
    let mut line2 = String::new();
    out.read_line(&mut line2).unwrap();
    let url2 = serde_json::from_str::<Value>(&line2).unwrap()["dashboard"]
        .as_str()
        .unwrap()
        .to_string();
    let (base2, code2) = url2.split_once("/#code=").unwrap();

    assert_eq!(base1, base2, "second click must reuse the same port");
    assert_ne!(code1, code2, "each click gets a fresh single-use code");
    let addr = base1.strip_prefix("http://").unwrap();
    let exchange = |code: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(
            format!(
                "POST /api/handoff HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {code}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut buf = String::new();
        s.read_to_string(&mut buf).unwrap();
        let (_, body) = buf.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<Value>(body).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let tok1 = exchange(code1);
    let tok2 = exchange(code2);
    assert_eq!(tok1, tok2, "same server keeps the same bearer token alive");
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn session_cookie_restores_reload_and_blocks_cross_site() {
    let d = Dashboard::start("busy");
    // Unauthenticated GET /api/session refuses with 401.
    let (s0, _, _) = d.get("/api/session", "");
    assert_eq!(s0, 401);

    // POST /api/session with valid bearer token mints an HttpOnly SameSite=Strict cookie.
    let (s1, h1, _) = d.raw(&format!(
        "POST /api/session HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        d.addr, d.token
    ));
    assert_eq!(s1, 200, "{h1}");
    let cookie_line = h1
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .expect("POST /api/session must set Set-Cookie");
    assert!(cookie_line.contains("HttpOnly"), "{cookie_line}");
    assert!(cookie_line.contains("SameSite=Strict"), "{cookie_line}");
    let cookie_kv = cookie_line
        .split_once(':')
        .unwrap()
        .1
        .trim()
        .split(';')
        .next()
        .unwrap()
        .trim();

    // Plain reload (same-origin) with the cookie restores the token.
    let (s2, _, b2) = d.get(
        "/api/session",
        &format!("Cookie: {cookie_kv}\r\nSec-Fetch-Site: same-origin\r\n"),
    );
    assert_eq!(s2, 200, "{b2}");
    let parsed: Value = serde_json::from_str(&b2).unwrap();
    assert_eq!(parsed["token"].as_str(), Some(d.token.as_str()));

    // Cross-site fetch is rejected even with the cookie.
    let (s3, _, _) = d.get(
        "/api/session",
        &format!("Cookie: {cookie_kv}\r\nSec-Fetch-Site: cross-site\r\n"),
    );
    assert_eq!(s3, 403);

    // Wrong cookie is rejected with 401.
    let (s4, _, _) = d.get(
        "/api/session",
        "Cookie: farmd_session=deadbeef\r\nSec-Fetch-Site: same-origin\r\n",
    );
    assert_eq!(s4, 401);
}

#[test]
fn settings_api_and_cli_mode_config_parity() {
    let d = Dashboard::start("busy");
    // Unauthenticated GET /api/settings refuses with 401.
    let (s0, _, _) = d.get("/api/settings", "");
    assert_eq!(s0, 401);

    // Authenticated GET returns defaults (10 min away, 60 s grace, Full all CPUs/48/14/100, Light 6/24/4/0).
    let (s1, _, b1) = d.authed("/api/settings");
    assert_eq!(s1, 200, "{b1}");
    let v1: Value = serde_json::from_str(&b1).unwrap();
    assert_eq!(v1["policy"]["away_after_mins"].as_u64(), Some(10));
    assert_eq!(v1["policy"]["downshift_grace_secs"].as_u64(), Some(60));
    let machine = std::thread::available_parallelism().unwrap().get() as u64;
    assert_eq!(v1["policy"]["full"]["cpus"].as_u64(), Some(machine));
    assert_eq!(
        v1["policy"]["light"]["gpu_compute_percent"].as_u64(),
        Some(0)
    );

    // POST /api/settings updates policy and rejects invalid values.
    let bad = r#"{"policy":{"away_after_mins":0,"downshift_grace_secs":60,"full":{"cpus":12,"memory_gb":48,"gpu_memory_gb":14,"gpu_compute_percent":100},"light":{"cpus":6,"memory_gb":24,"gpu_memory_gb":4,"gpu_compute_percent":0},"paused":{"cpus":0,"memory_gb":0,"gpu_memory_gb":0,"gpu_compute_percent":0}}}"#;
    let (sb, _, _) = d.raw(&format!(
        "POST /api/settings HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{bad}",
        d.addr, d.token, bad.len()
    ));
    assert_eq!(sb, 400);

    let good = r#"{"policy":{"away_after_mins":15,"downshift_grace_secs":90,"full":{"cpus":10,"memory_gb":40,"gpu_memory_gb":12,"gpu_compute_percent":100},"light":{"cpus":4,"memory_gb":16,"gpu_memory_gb":4,"gpu_compute_percent":25},"paused":{"cpus":0,"memory_gb":0,"gpu_memory_gb":0,"gpu_compute_percent":0}}}"#;
    let (sg, _, bg) = d.raw(&format!(
        "POST /api/settings HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{good}",
        d.addr, d.token, good.len()
    ));
    assert_eq!(sg, 200, "{bg}");
    let (_, _, b2) = d.authed("/api/settings");
    let v2: Value = serde_json::from_str(&b2).unwrap();
    assert_eq!(v2["policy"]["away_after_mins"].as_u64(), Some(15));
    assert_eq!(
        v2["policy"]["light"]["gpu_compute_percent"].as_u64(),
        Some(25)
    );

    // CLI parity: `farmd config set/get` and `farmd mode light|pause 1h|full` on a temp control file.
    let dir = std::env::temp_dir().join(format!("farmd-cli-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ctrl = dir.join("control.json");
    let ctrl_s = ctrl.to_str().unwrap();

    let run_cli = |args: &[&str]| {
        let out = Command::new(BIN)
            .args(args)
            .env("FARMD_SKIP_SLICE_APPLY", "1")
            .output()
            .unwrap();
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };

    let (rc, out, err) = run_cli(&[
        "config",
        "set",
        "away_after_mins",
        "12",
        "--control-file",
        ctrl_s,
    ]);
    assert_eq!(rc, 0, "{err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["policy"]["away_after_mins"].as_u64(), Some(12));
    let (rc, out, err) = run_cli(&["config", "get", "away_after_mins", "--control-file", ctrl_s]);
    assert_eq!(rc, 0, "{err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["value"].as_u64(), Some(12));

    let (rc, out, err) = run_cli(&["mode", "light", "--control-file", ctrl_s]);
    assert_eq!(rc, 0, "{err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["control"]["mode"].as_str(), Some("light"));
    let (rc, out, err) = run_cli(&["mode", "pause", "1h", "--control-file", ctrl_s]);
    assert_eq!(rc, 0, "{err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["control"]["mode"].as_str(), Some("paused"));
    let (rc, out, err) = run_cli(&["mode", "full", "--control-file", ctrl_s]);
    assert_eq!(rc, 0, "{err}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["control"]["mode"].as_str(), Some("full"));

    let log = std::fs::read_to_string(dir.join("mode-transitions.jsonl")).unwrap_or_default();
    assert!(!log.is_empty(), "expected mode transition log entries");

    let _ = std::fs::remove_dir_all(&dir);
}
