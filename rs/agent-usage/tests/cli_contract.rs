//! The command line's contract, driven through the real binary in an
//! isolated home with no provider login anywhere.
//!
//! The ordinary form stands beside every refusal, because a parser that
//! refuses everything would pass the refusals alone. No test here polls a
//! provider that could reach a network: the homes are empty, so a reading
//! is "unavailable" before any command runs.

use serde_json::Value;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_agent-usage");

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Sandbox {
        let root =
            std::env::temp_dir().join(format!("agent-usage-contract-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["home", "claude", "codex", "agy", "cache"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        Sandbox { root }
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let owned: Vec<OsString> = args.iter().map(OsString::from).collect();
        self.run_os(&owned, true)
    }

    fn command(&self, home: bool) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("AGY_CONFIG_DIR", self.root.join("agy"))
            .env("TZ", "UTC");
        if home {
            cmd.env("HOME", self.root.join("home"))
                .env("AGENT_USAGE_DIR", self.root.join("cache"));
        }
        cmd
    }

    fn run_os(&self, args: &[OsString], home: bool) -> (i32, String, String) {
        let out = self.command(home).args(args).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn history_lines(&self) -> usize {
        std::fs::read_to_string(self.root.join("cache/history.jsonl"))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // A daemon a test started must not outlive it.
        let _ = self.run(&["daemon", "stop"]);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn error_doc(out: &str) -> Value {
    let value: Value = serde_json::from_str(out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(value["schema"], "agent-usage-error/v1");
    value
}

#[test]
fn a_bad_line_does_no_work() {
    let sb = Sandbox::new("bad-lines");
    // Each of these used to ignore an argument and do the rest: the poll
    // polled, the daemon read every provider, and the stop stopped.
    for args in [
        &["poll", "--cached", "--provider", "agy"][..],
        &["daemon", "--once", "--provider", "agy"],
        &["daemon", "--detach", "--once"],
        &["status", "--cached", "--max-age", "0", "--provider", "agy"],
        &["status", "--json", "--line", "--cached"],
        &["daemon", "stop", "--once"],
        &["path", "--detach"],
        &["quickstart", "--json"],
    ] {
        let (code, out, err) = sb.run(args);
        assert_eq!(code, 64, "{args:?} {out} {err}");
        assert!(!err.is_empty(), "{args:?}");
    }
    assert_eq!(sb.history_lines(), 0);
    assert!(!sb.root.join("cache/daemon.pid").exists());
    // An unknown command is bad arguments even with no HOME to find a cache in.
    let (code, _, err) = sb.run_os(&[OsString::from("bogus")], false);
    assert_eq!(code, 64, "{err}");
    // The ordinary forms still work, and a provider named either side of
    // another is appended once.
    let (code, out, err) = sb.run(&[
        "poll",
        "--provider",
        "agy",
        "--provider",
        "codex",
        "--provider",
        "agy",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    assert_eq!(out.lines().count(), 2, "{out}");
    assert_eq!(sb.history_lines(), 2);
    let (code, out, _) = sb.run(&["status", "--cached", "--no-tokens", "--provider", "agy"]);
    assert_eq!(code, 0);
    assert!(out.contains("agy"), "{out}");
}

#[test]
fn json_is_the_whole_of_stdout_when_it_refuses_too() {
    let sb = Sandbox::new("json-errors");
    for (args, want) in [
        (&["bogus", "--json"][..], 64),
        (&["--provider", "nope", "--json"], 64),
        (&["path", "--json", "--detach"], 64),
        (&["daemon", "--json"], 64),
        (&["pace", "--history", "missing", "--json"], 70),
    ] {
        let (code, out, err) = sb.run(args);
        assert_eq!(code, want, "{args:?} {out} {err}");
        let doc = error_doc(&out);
        assert_eq!(doc["exit_status"], want);
        assert!(
            err.contains(doc["error"].as_str().unwrap()),
            "{args:?} {err}"
        );
    }
    // A value spelling the flag isn't the flag.
    let (code, out, _) = sb.run(&["status", "--provider", "--json"]);
    assert_eq!(code, 64);
    assert!(out.is_empty(), "{out}");
    // The answers that used to ignore it name themselves now.
    let (code, out, _) = sb.run(&["path", "--json"]);
    assert_eq!(code, 0);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["schema"], "agent-usage-path/v1");
    assert!(value["dir"].as_str().unwrap().ends_with("cache"));
    let (code, out, _) = sb.run(&["--version", "--json"]);
    assert_eq!(code, 0);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["schema"], "agent-usage-version/v1");
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    let (code, out, _) = sb.run(&["path"]);
    assert_eq!(code, 0);
    assert!(out.trim_end().ends_with("cache"), "{out}");
}

#[test]
fn named_files_have_to_be_files() {
    let sb = Sandbox::new("named-files");
    let cache = sb.root.join("cache");
    let fifo = sb.root.join("fifo");
    assert_eq!(
        unsafe {
            libc::mkfifo(
                std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes())
                    .unwrap()
                    .as_ptr(),
                0o600,
            )
        },
        0
    );
    for path in [&cache, &fifo] {
        let (code, out, err) = sb.run(&["pace", "--json", "--history", path.to_str().unwrap()]);
        assert_eq!(code, 70, "{path:?} {out} {err}");
        assert!(error_doc(&out)["error"]
            .as_str()
            .unwrap()
            .contains("regular file"));
    }
    // A real history whose name isn't UTF-8 reads as itself, because the
    // lossy conversion used to turn it into a name that doesn't exist.
    let mut name = sb.root.as_os_str().as_encoded_bytes().to_vec();
    name.extend_from_slice(b"/hist-\xff.jsonl");
    let odd = PathBuf::from(OsString::from_vec(name));
    std::fs::write(&odd, "").unwrap();
    let (code, out, err) = sb.run_os(
        &[
            OsString::from("pace"),
            OsString::from("--json"),
            OsString::from("--history"),
            odd.as_os_str().to_os_string(),
        ],
        true,
    );
    assert_eq!(code, 0, "{out} {err}");
    assert!(serde_json::from_str::<Value>(&out).is_ok());
    // A date nobody pinned honestly refuses instead of rolling forward.
    let (code, _, _) = sb.run(&[
        "pace",
        "--now",
        "2026-02-31T00:00:00Z",
        "--history",
        odd.to_str().unwrap_or("x"),
    ]);
    assert_eq!(code, 64);
}

#[test]
fn the_daemon_stops_dry_first_and_names_itself() {
    let sb = Sandbox::new("daemon");
    let (code, out, err) = sb.run(&["daemon", "--detach", "--interval", "60", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let started: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(started["schema"], "agent-usage-daemon-start/v1");
    assert_eq!(started["interval_secs"], 60);
    let pid = started["pid"].as_i64().unwrap();
    assert!(pid > 0);
    // No waiting here, on purpose: the start answers only once its child
    // holds the lock and has written this pid, so status agrees at once.
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["running"], true, "{out}");
    assert_eq!(status["pid"], pid);
    let (code, out, _) = sb.run(&["daemon", "--detach", "--json"]);
    assert_eq!(code, 75, "{out}");
    assert_eq!(error_doc(&out)["exit_status"], 75);
    let (code, out, _) = sb.run(&["daemon", "stop", "--dry-run", "--json"]);
    assert_eq!(code, 0);
    let dry: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(dry["schema"], "agent-usage-daemon-stop/v1");
    assert_eq!(dry["pid"], pid);
    assert_eq!(dry["signalled"], false);
    assert!(dry.get("stopped").is_none(), "{dry}");
    // Nothing was sent, so it's still there to stop for real.
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["running"],
        true
    );
    let (code, out, _) = sb.run(&["daemon", "stop", "--dry-run"]);
    assert_eq!(code, 0);
    assert!(out.contains("would send SIGTERM"), "{out}");
    let (code, out, _) = sb.run(&["daemon", "stop", "--json"]);
    assert_eq!(code, 0);
    let stop: Value = serde_json::from_str(&out).unwrap();
    // SIGTERM was sent, and that's all this can claim: the daemon may
    // still be finishing its nap when the answer prints.
    assert_eq!(stop["signalled"], true);
    assert_eq!(stop["pid"], pid);
    assert!(stop.get("stopped").is_none(), "{stop}");
    // The signal does land, which the lock freeing is what proves.
    for _ in 0..200 {
        let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
        if serde_json::from_str::<Value>(&out).unwrap()["running"] == false {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["running"],
        false
    );
    // Stopping nothing signals nothing.
    let (code, out, _) = sb.run(&["daemon", "stop", "--json"]);
    assert_eq!(code, 0);
    let stop: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(stop["running"], false);
    assert_eq!(stop["signalled"], false);
}

fn mkfifo(path: &std::path::Path) {
    assert_eq!(
        unsafe {
            libc::mkfifo(
                std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
                    .unwrap()
                    .as_ptr(),
                0o600,
            )
        },
        0
    );
}

#[test]
fn a_failed_once_poll_answers_70_and_a_huge_interval_still_naps() {
    // Cron watches the exit status and nothing else, so a --once poll
    // that couldn't write its history can't answer 0.
    let sb = Sandbox::new("once-fifo");
    mkfifo(&sb.root.join("cache/history.jsonl"));
    let (code, out, err) = sb.run(&["daemon", "--once", "--interval", "60"]);
    assert_eq!(code, 70, "{out} {err}");
    assert!(err.contains("regular file"), "{err}");
    assert!(!sb.root.join("cache/daemon.pid").exists());
    // The ordinary cron form beside it: one poll, pid file cleaned up.
    let sb = Sandbox::new("once-ok");
    let (code, out, err) = sb.run(&["daemon", "--once", "--interval", "60"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(sb.history_lines() > 0);
    assert!(!sb.root.join("cache/daemon.pid").exists());
    // The interval's top end. A debug build used to panic on `t +
    // interval` and a release one wrapped into polling again at once,
    // forever, so the daemon that stays running and then stops on
    // SIGTERM is the whole proof, with no clock waited on.
    let sb = Sandbox::new("huge-interval");
    let (code, out, err) = sb.run(&[
        "daemon",
        "--detach",
        "--interval",
        "9223372036854775807",
        "--json",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let started: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(started["interval_secs"], i64::MAX);
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["running"], true, "{out}");
    assert_eq!(status["pid"], started["pid"]);
    let (code, out, _) = sb.run(&["daemon", "stop", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["signalled"],
        true
    );
    for _ in 0..200 {
        let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
        if serde_json::from_str::<Value>(&out).unwrap()["running"] == false {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["running"],
        false
    );
    // It polled once, not in a busy loop: one sample per provider.
    assert_eq!(sb.history_lines(), 3);
}

#[test]
fn a_detached_start_that_dies_isnt_a_start() {
    // The child takes the lock and writes its pid before it polls
    // anything, so a planted directory where either belongs kills it
    // at once. The parent knows more than that it spawned something.
    for (tag, plant) in [
        ("pid-dir", "daemon.pid"),
        ("lock-dir", "daemon.lock"),
        ("log-dir", "daemon.log"),
    ] {
        let sb = Sandbox::new(tag);
        std::fs::create_dir(sb.root.join("cache").join(plant)).unwrap();
        let (code, out, err) = sb.run(&["daemon", "--detach", "--interval", "60", "--json"]);
        assert_eq!(code, 70, "{plant} {out} {err}");
        assert_eq!(error_doc(&out)["exit_status"], 70);
        let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["running"],
            false
        );
    }
    // A stale pid file from a daemon long gone doesn't block the real start.
    let sb = Sandbox::new("stale-pid");
    std::fs::write(sb.root.join("cache/daemon.pid"), "999999999\n").unwrap();
    let (code, out, err) = sb.run(&["daemon", "--detach", "--interval", "60", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let started: Value = serde_json::from_str(&out).unwrap();
    let (_, out, _) = sb.run(&["daemon", "status", "--json"]);
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], started["pid"]);
}

#[test]
fn a_fifo_where_daemon_files_belong_refuses_instead_of_hanging() {
    // Kept apart from the directory cases because the old code hung
    // here rather than answering wrongly.
    for (tag, plant) in [
        ("pid-fifo", "daemon.pid"),
        ("lock-fifo", "daemon.lock"),
        ("log-fifo", "daemon.log"),
    ] {
        let sb = Sandbox::new(tag);
        mkfifo(&sb.root.join("cache").join(plant));
        let (code, out, err) = sb.run(&["daemon", "--detach", "--interval", "60", "--json"]);
        assert_eq!(code, 70, "{plant} {out} {err}");
        assert!(
            error_doc(&out)["error"]
                .as_str()
                .unwrap()
                .contains("daemon"),
            "{out}"
        );
    }
    // A FIFO swapped in under a held lock hangs nothing either: the pid
    // is simply unknown, which the lock's answer already had a name for.
    let sb = Sandbox::new("held-pid-fifo");
    let lock = std::fs::File::create(sb.root.join("cache/daemon.lock")).unwrap();
    assert_eq!(
        unsafe {
            libc::flock(
                std::os::unix::io::AsRawFd::as_raw_fd(&lock),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        },
        0
    );
    mkfifo(&sb.root.join("cache/daemon.pid"));
    let (code, out, err) = sb.run(&["daemon", "status", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
    let status: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], 0);
    drop(lock);
}

/// A foreground daemon this test owns, killed on drop so a failed
/// assertion can't leave it polling the sandbox.
struct ForegroundDaemon {
    child: Option<std::process::Child>,
    log: PathBuf,
}

impl ForegroundDaemon {
    fn pid(&self) -> i64 {
        i64::from(self.child.as_ref().unwrap().id())
    }

    fn stop_cleanly(mut self) {
        let mut child = self.child.take().unwrap();
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let status = child.wait().unwrap();
        let log = std::fs::read_to_string(&self.log).unwrap();
        assert!(status.success(), "{status} {log}");
        assert!(log.contains("stopped"), "{log}");
        assert!(!log.contains("IO Safety"), "{log}");
    }
}

impl Drop for ForegroundDaemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Put `fd` at descriptor 3 in the child, surviving exec.
fn descriptor_at_3(
    fd: std::os::unix::io::RawFd,
) -> impl Fn() -> std::io::Result<()> + Send + Sync + 'static {
    move || {
        // SAFETY: dup2 and fcntl are async-signal-safe, and they run
        // in the child before exec.
        let rc = unsafe {
            if fd == 3 {
                libc::fcntl(fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, 3)
            }
        };
        if rc < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// Spawn a foreground daemon whose readiness variable names 3, with
/// `arrange` deciding what 3 is when the daemon starts, and wait for
/// the log line the daemon prints just after the announcement.
fn spawn_daemon_naming_3(
    sb: &Sandbox,
    arrange: impl Fn() -> std::io::Result<()> + Send + Sync + 'static,
) -> ForegroundDaemon {
    use std::os::unix::process::CommandExt;
    let log = sb.root.join("daemon.out");
    let mut cmd = sb.command(true);
    cmd.args(["daemon", "--interval", "60"])
        .env("_AGENT_USAGE_DAEMON_READY_FD", "3")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap());
    // SAFETY: the closure only closes or duplicates a descriptor.
    unsafe {
        cmd.pre_exec(arrange);
    }
    let mut daemon = ForegroundDaemon {
        child: Some(cmd.spawn().unwrap()),
        log,
    };
    for _ in 0..600 {
        let said = std::fs::read_to_string(&daemon.log).unwrap_or_default();
        if said.contains("polling every") {
            return daemon;
        }
        if let Some(status) = daemon.child.as_mut().unwrap().try_wait().unwrap() {
            panic!("daemon exited ({status}) before polling: {said}");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "daemon never reached its first poll: {}",
        std::fs::read_to_string(&daemon.log).unwrap_or_default()
    );
}

#[test]
fn an_invented_readiness_descriptor_cant_become_the_lock() {
    use std::io::{Read, Write};
    use std::os::unix::io::AsRawFd;
    let running = |sb: &Sandbox, pid: i64| {
        let (_, out, err) = sb.run(&["daemon", "status", "--json"]);
        let status: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(status["running"], true, "{out} {err}");
        assert_eq!(status["pid"], pid, "{out}");
    };
    // Nothing inherited at 3, so 3 is the first number the daemon's
    // own opens can take. A variable the daemon merely remembered
    // would name its lock file by the time it announced itself, and
    // the announcement would write the pid into the lock again and
    // close it: status said not running, a second daemon started
    // beside the first, and the first aborted on the descriptor its
    // Lock still owned.
    let sb = Sandbox::new("ready-closed");
    let daemon = spawn_daemon_naming_3(&sb, || {
        // SAFETY: close is async-signal-safe.
        unsafe { libc::close(3) };
        Ok(())
    });
    running(&sb, daemon.pid());
    assert_eq!(
        std::fs::read_to_string(sb.root.join("cache/daemon.lock")).unwrap(),
        format!("{}\n", daemon.pid())
    );
    let (code, out, err) = sb.run(&["daemon", "--detach", "--json"]);
    assert_eq!(code, 75, "{out} {err}");
    daemon.stop_cleanly();
    // A leaked variable naming a real file earns no announcement
    // either, since only a socket can be the parent waiting.
    let sb = Sandbox::new("ready-file");
    let planted = sb.root.join("planted");
    let mut file = std::fs::File::create(&planted).unwrap();
    file.write_all(b"keep\n").unwrap();
    let daemon = spawn_daemon_naming_3(&sb, descriptor_at_3(file.as_raw_fd()));
    drop(file);
    running(&sb, daemon.pid());
    assert_eq!(std::fs::read_to_string(&planted).unwrap(), "keep\n");
    daemon.stop_cleanly();
    // The real announcement beside them, at the same number: the
    // lock may take 3 once the daemon owns a duplicate of the
    // socket, and the pid still arrives, followed by end of file.
    let sb = Sandbox::new("ready-socket");
    let (mut ready, announce) = std::os::unix::net::UnixStream::pair().unwrap();
    ready
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    let daemon = spawn_daemon_naming_3(&sb, descriptor_at_3(announce.as_raw_fd()));
    drop(announce);
    let mut said = String::new();
    ready.read_to_string(&mut said).unwrap();
    assert_eq!(said, format!("{}\n", daemon.pid()));
    running(&sb, daemon.pid());
    daemon.stop_cleanly();
}

#[test]
fn the_small_drifts_and_a_crafted_cache() {
    let sb = Sandbox::new("drifts");
    // The positional spelling works, so the pages name it.
    let (code, out, _) = sb.run(&["version", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["schema"],
        "agent-usage-version/v1"
    );
    for args in [&["--help"][..], &["userguide"]] {
        let (code, out, _) = sb.run(args);
        assert_eq!(code, 0);
        assert!(
            out.contains("version [--json] | --version [--json]"),
            "{args:?}"
        );
        assert!(!out.contains("actually stopped"), "{args:?}");
    }
    assert_eq!(sb.run(&["help", "help"]).0, 0);
    assert_eq!(sb.run(&["help", "daemon", "stop"]).0, 0);
    for bad in [
        &["help", "help", "help"][..],
        &["daemon", "help", "--help"],
        &["help", "daemon", "stop", "now"],
        &["pace", "--now", "2026-01-01T00:00:00+99:99"],
        &["pace", "--now", "2026-01-01T00:00:00.5+99:99"],
        &["pace", "--now", "2026-01-01T00:00:00+24:00"],
        &["pace", "--now", "2026-01-01T00:00:00+00:60"],
        &["pace", "--now", "2026-01-01T00:00:00+99"],
        &["pace", "--now", "2026-01-01T00:00:00-9959"],
        &["pace", "--now", "2026-01-01T00:00:00+1\u{e9}1"],
    ] {
        assert_eq!(sb.run(bad).0, 64, "{bad:?}");
    }
    // The offset a real zone could carry, and a leap second, still pass.
    for good in [
        "2026-01-01T00:00:00+23:59",
        "2026-01-01T00:00:00-07:00",
        "2026-01-01T00:00:00+0200",
        "2026-01-01T00:00:60Z",
    ] {
        let (code, out, err) = sb.run(&["pace", "--json", "--now", good]);
        assert_eq!(code, 0, "{good} {out} {err}");
    }
    // A crafted history at i64::MIN panicked both status forms on a
    // subtraction. The stored format still isn't judged as a whole, but
    // the age arithmetic saturates instead of taking the report down.
    let sample = |ts: i64| {
        format!(
            "{{\"v\":1,\"ts\":{ts},\"provider\":\"agy\",\"status\":\"ok\",\"meters\":[{{\"id\":\"x\",\"label\":\"X\",\"used_pct\":1.0,\"resets_at\":{ts},\"window_mins\":300}}]}}\n"
        )
    };
    let sb = Sandbox::new("ts-min-cached");
    std::fs::write(sb.root.join("cache/history.jsonl"), sample(i64::MIN)).unwrap();
    let (code, out, err) = sb.run(&[
        "status",
        "--cached",
        "--no-tokens",
        "--provider",
        "agy",
        "--json",
    ]);
    assert_eq!(code, 0, "{out} {err}");
    let rep: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rep["providers"][0]["age_secs"], i64::MAX);
    assert_eq!(
        sb.run(&["status", "--cached", "--no-tokens", "--provider", "agy"])
            .0,
        0
    );
    assert_eq!(sb.run(&["daemon", "status"]).0, 0);
    // Beside a recent sample the burn windows read the pair too.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    std::fs::write(
        sb.root.join("cache/history.jsonl"),
        sample(i64::MIN) + &sample(now - 100),
    )
    .unwrap();
    assert_eq!(
        sb.run(&[
            "status",
            "--cached",
            "--no-tokens",
            "--provider",
            "agy",
            "--json"
        ])
        .0,
        0
    );
    assert_eq!(
        sb.run(&["status", "--cached", "--no-tokens", "--provider", "agy"])
            .0,
        0
    );
    // And the polling rule reads a MIN sample as old, not as a panic.
    let sb = Sandbox::new("ts-min-status");
    std::fs::write(sb.root.join("cache/history.jsonl"), sample(i64::MIN)).unwrap();
    let (code, out, err) = sb.run(&["status", "--no-tokens", "--provider", "agy", "--json"]);
    assert_eq!(code, 0, "{out} {err}");
}
