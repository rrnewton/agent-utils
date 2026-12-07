//! `serve` daemon and `status` command: the daemon lands submitted changes
//! without a manual `run`, `status` tells the truth about liveness, and the
//! writer lock is free while the daemon is idle.

mod support;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use support::{git, Fixture};

const IDENTITY: [(&str, &str); 7] = [
    ("GIT_AUTHOR_NAME", "Dev"),
    ("GIT_AUTHOR_EMAIL", "dev@example.com"),
    ("GIT_COMMITTER_NAME", "Dev"),
    ("GIT_COMMITTER_EMAIL", "dev@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    // Marks a test run (see support/mod.rs).
    ("TESTTMP", "1"),
];

fn state_dir(fx: &Fixture) -> PathBuf {
    let common = git(&fx.queue(), &["rev-parse", "--git-common-dir"]);
    let path = PathBuf::from(common);
    let absolute = if path.is_absolute() {
        path
    } else {
        fx.queue().join(path)
    };
    absolute.join("merge-queue")
}

fn setup(tag: &str) -> Fixture {
    let fx = Fixture::new(tag);
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        "exit 0",
    ]);
    fx
}

struct Daemon(Child);

impl Daemon {
    fn start(fx: &Fixture) -> Self {
        Self::start_args(fx, &[])
    }

    fn start_shadow(fx: &Fixture) -> Self {
        Self::start_args(fx, &["--shadow"])
    }

    fn start_args(fx: &Fixture, extra: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_merge-queue"));
        command
            .args(["serve", "--poll-ms", "50", "--base-poll-secs", "1"])
            .args(extra)
            .current_dir(fx.queue())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (key, value) in IDENTITY {
            command.env(key, value);
        }
        command.env_remove("MERGE_QUEUE_STATE");
        Self(command.spawn().expect("spawn serve"))
    }

    fn stop(mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn heartbeat(fx: &Fixture) -> Value {
    let state = state_dir(fx);
    let text = std::fs::read_to_string(state.join("serve.heartbeat.json"))
        .unwrap_or_else(|_| "{}".to_owned());
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

fn newest_shadow_report(fx: &Fixture) -> Option<Value> {
    let state = state_dir(fx);
    let runs = state.join("runs");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&runs)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs.into_iter().rev() {
        let Ok(text) = std::fs::read_to_string(dir.join("report.json")) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if value["mode"] == "shadow" {
            return Some(value);
        }
    }
    None
}

fn item_status(fx: &Fixture, pr: i64) -> String {
    let out = fx.mq_ok(&["list", "--all", "--json"]);
    let items: Value = serde_json::from_str(&out).unwrap();
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["pr"] == pr)
        .map(|i| i["status"].as_str().unwrap().to_owned())
        .unwrap_or_else(|| "missing".to_owned())
}

#[test]
fn serve_lands_a_submitted_change_without_a_manual_run() {
    let fx = setup("serve-reacts");
    let daemon = Daemon::start(&fx);
    let state = state_dir(&fx);
    wait_for("heartbeat", Duration::from_secs(5), || {
        state.join("serve.heartbeat.json").is_file()
    });
    // `status` agrees the daemon is alive while it idles.
    let status = fx.mq_ok(&["status"]);
    assert!(status.contains("daemon: running"), "{status}");
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    wait_for("landing", Duration::from_secs(20), || {
        item_status(&fx, 1) == "landed"
    });
    assert!(
        git(&fx.remote(), &["ls-tree", "-r", "--name-only", "main"]).contains("tests/a"),
        "landed file missing on remote main"
    );
    daemon.stop();
}

#[test]
fn status_reports_not_running_dead_and_stale_truthfully() {
    let fx = setup("status-truth");
    let state = state_dir(&fx);
    // Not running: no pid file at all.
    let out = fx.mq(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "not-running must not read as success"
    );
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("not running"), "{text}");
    assert!(text.contains("merge-queue serve"), "remedy missing: {text}");
    let json_out = fx.mq(&["status", "--json"]);
    assert_eq!(json_out.status.code(), Some(1));
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&json_out.stdout)).unwrap();
    assert_eq!(report["daemon"], "not-running", "{report}");

    // Dead: pid file names a process that is not alive.
    std::fs::write(state.join("serve.pid"), "999999999\n").unwrap();
    let out = fx.mq(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("dead"), "{text}");
    assert!(text.contains("remedy:"), "{text}");

    // Stale: live pid (this test process) with an old heartbeat.
    std::fs::write(state.join("serve.pid"), format!("{}\n", std::process::id())).unwrap();
    let old = serde_json::json!({
        "pid": std::process::id(),
        "started_at": "2000-01-01T00:00:00Z",
        "heartbeat_at": "2000-01-01T00:00:00Z",
        "heartbeat_unix": 946684800,
        "cycles": 1,
        "state": "idle",
        "last_trigger": "none",
        "last_base_sha": "",
        "queued": 0,
        "active_batches": [],
        "window": 2,
        "slots_total": 0,
        "slots_in_use": 0
    });
    std::fs::write(
        state.join("serve.heartbeat.json"),
        serde_json::to_string_pretty(&old).unwrap(),
    )
    .unwrap();
    let out = fx.mq(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("stale"), "{text}");
    assert!(text.contains("remedy:"), "{text}");
    let json_out = fx.mq(&["status", "--json"]);
    let report: Value = serde_json::from_str(&String::from_utf8_lossy(&json_out.stdout)).unwrap();
    assert_eq!(report["daemon"], "stale", "{report}");
}

#[test]
fn serve_stops_gracefully_on_sigterm() {
    let fx = setup("serve-sigterm");
    let mut daemon = Daemon::start(&fx);
    let state = state_dir(&fx);
    wait_for("heartbeat", Duration::from_secs(5), || {
        state.join("serve.heartbeat.json").is_file()
    });
    let pid = daemon.0.id();
    let killed = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .expect("run kill");
    assert!(killed.success());
    wait_for("daemon exit", Duration::from_secs(5), || {
        daemon.0.try_wait().is_ok_and(|s| s.is_some())
    });
    // A graceful stop removes the pid file: status says not running.
    assert!(!state.join("serve.pid").exists(), "pid file left behind");
    let out = fx.mq(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("not running"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn lock_is_free_while_the_daemon_is_idle() {
    let fx = setup("serve-lock");
    let daemon = Daemon::start(&fx);
    let state = state_dir(&fx);
    wait_for("heartbeat", Duration::from_secs(5), || {
        state.join("serve.heartbeat.json").is_file()
    });
    // Give the daemon a few idle cycles; it must not be holding the lock.
    std::thread::sleep(Duration::from_millis(400));
    // A writer command takes the lock: it succeeds immediately only
    // because the idle daemon holds nothing. (Checked before submitting,
    // because once a change is queued the daemon is legitimately busy.)
    let out = fx.mq(&["run", "--dry-run"]);
    assert!(
        out.status.success(),
        "dry-run blocked while daemon idle:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    fx.branch("a", &[("tests/a", "ok\n")]);
    let out = fx.mq(&["submit", "1", "--head", "a"]);
    assert!(
        out.status.success(),
        "submit blocked while daemon idle:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    daemon.stop();
}

#[test]
fn serve_help_lists_shadow() {
    let fx = setup("serve-help");
    for args in [
        vec!["serve", "--help"],
        vec!["serve", "-h"],
        vec!["serve", "--shadow", "--help"],
    ] {
        let out = fx.mq(&args);
        assert!(
            out.status.success(),
            "merge-queue {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(
            text.contains("--shadow"),
            "{args:?} help missing --shadow: {text}"
        );
        assert!(text.contains("simulated base"), "{text}");
    }
    // Unknown flags are never success (CLI rule: 126/127-style misuse is an error).
    let out = fx.mq(&["serve", "--definitely-not-a-flag"]);
    assert!(!out.status.success(), "unknown flag read as success");
}

#[test]
fn serve_shadow_lands_on_simulated_base_and_real_base_unchanged() {
    let fx = setup("serve-shadow");
    let before = fx.remote_main();
    let daemon = Daemon::start_shadow(&fx);
    let state = state_dir(&fx);
    wait_for("heartbeat", Duration::from_secs(5), || {
        state.join("serve.heartbeat.json").is_file()
    });
    // Heartbeat and status report shadow truthfully while the daemon runs.
    wait_for("shadow heartbeat", Duration::from_secs(5), || {
        heartbeat(&fx)["shadow"] == true
    });
    let status = fx.mq_ok(&["status"]);
    assert!(status.contains("daemon: running"), "{status}");
    assert!(status.contains("mode: shadow"), "{status}");
    assert!(status.contains("simulated"), "{status}");
    let status_json = fx.mq_ok(&["status", "--json"]);
    let report: Value = serde_json::from_str(&status_json).unwrap();
    assert_eq!(report["shadow"], true, "{report}");
    assert_eq!(report["heartbeat"]["shadow"], true, "{report}");
    assert_eq!(report["daemon"], "running", "{report}");

    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    // The daemon validates for real and records a shadow landing; the item
    // itself stays queued because nothing really landed.
    wait_for("shadow landing", Duration::from_secs(20), || {
        newest_shadow_report(&fx).is_some_and(|r| {
            r["landed"]
                .as_array()
                .is_some_and(|landed| landed.iter().any(|l| l["prs"] == serde_json::json!([1])))
        })
    });
    let shadow = newest_shadow_report(&fx).expect("shadow report");
    assert_eq!(shadow["mode"], "shadow", "{shadow}");
    // Real base ref unchanged: same SHA, and the landed file is not there.
    assert_eq!(fx.remote_main(), before, "real base moved in shadow mode");
    assert!(
        !git(&fx.remote(), &["ls-tree", "-r", "--name-only", "main"]).contains("tests/a"),
        "shadow landing leaked onto remote main"
    );
    assert_eq!(item_status(&fx, 1), "queued");
    // The run report rendered for people is distinctly shadow, not a live landing.
    let state = state_dir(&fx);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(state.join("runs"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    let report_md = std::fs::read_to_string(dirs.last().unwrap().join("report.md")).unwrap();
    assert!(report_md.contains("Shadow mode"), "{report_md}");
    daemon.stop();
}

#[test]
fn serve_shadow_is_the_remedy_when_land_driver_is_none() {
    // A queue with `land.driver = none` refuses live cycles naming
    // `--shadow` as the remedy; `serve --shadow` must accept that remedy.
    let fx = Fixture::new("serve-shadow-none");
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        "exit 0",
        "--land",
        "none",
    ]);
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    let before = fx.remote_main();

    // One live cycle refuses and the heartbeat names the remedy.
    let out = fx.mq(&[
        "serve",
        "--once",
        "--poll-ms",
        "50",
        "--base-poll-secs",
        "1",
    ]);
    assert!(
        out.status.success(),
        "serve --once failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hb = heartbeat(&fx);
    let last_error = hb["last_error"].as_str().unwrap_or_default();
    assert!(
        last_error.contains("--shadow"),
        "live refusal must name --shadow remedy, heartbeat: {hb}"
    );
    assert_eq!(hb["shadow"], false, "{hb}");
    assert_eq!(fx.remote_main(), before);
    assert_eq!(item_status(&fx, 1), "queued");

    // The shadow daemon accepts the same queue and simulates the landing.
    let out = fx.mq(&[
        "serve",
        "--shadow",
        "--once",
        "--poll-ms",
        "50",
        "--base-poll-secs",
        "1",
    ]);
    assert!(
        out.status.success(),
        "serve --shadow --once failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let hb = heartbeat(&fx);
    assert_eq!(hb["shadow"], true, "{hb}");
    let shadow = newest_shadow_report(&fx).expect("shadow report after remedy");
    assert_eq!(shadow["mode"], "shadow", "{shadow}");
    assert_eq!(fx.remote_main(), before, "real base moved in shadow mode");
    assert_eq!(item_status(&fx, 1), "queued");
}

#[test]
fn serve_preflight_refuses_a_validator_that_does_not_resolve() {
    let fx = Fixture::new("serve-preflight-validator");
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        "/nonexistent/mq-validator --check",
    ]);
    let out = fx.mq(&["serve", "--once", "--poll-ms", "50"]);
    assert!(!out.status.success());
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        text.contains("/nonexistent/mq-validator not found (needed by validator.run)"),
        "{text}"
    );
    assert!(text.contains("PATH="), "{text}");
}

#[test]
fn serve_alarms_when_the_validator_cannot_execute_and_ejects_nothing() {
    // A wrapper inside the checkout passes preflight, then cannot find the tool it calls.
    let fx = Fixture::new("serve-exec-alarm");
    fx.write("tests/t0", "ok\n");
    fx.write("validate.sh", "mq-missing-tool-xyz --all\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        "sh ./validate.sh",
        "--refusal-max-retries",
        "0",
        "--refusal-backoff-secs",
        "60",
    ]);
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    let out = fx.mq(&["serve", "--once", "--poll-ms", "50"]);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        text.contains("ALARM: the validator could not execute"),
        "{text}"
    );
    assert!(
        text.contains("mq-missing-tool-xyz") && text.contains("PATH="),
        "{text}"
    );
    assert_eq!(item_status(&fx, 1), "queued");
    let hb = heartbeat(&fx);
    assert!(
        hb["last_error"]
            .as_str()
            .unwrap()
            .starts_with("ALARM: the validator could not execute"),
        "{hb}"
    );
    assert!(!hb["next_retry_at"].as_str().unwrap().is_empty(), "{hb}");
}

#[test]
fn serve_preflight_refuses_when_regen_tool_is_missing_from_path() {
    let fx = Fixture::new("serve-preflight");
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        "exit 0",
        "--regen-path",
        "generated/",
        "--regen-command",
        "cargo run --release -- gen",
    ]);
    // Fake PATH containing only the always-needed tools, not cargo.
    let fake_bin = fx.root.join("fake-bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    for tool in ["git", "sh"] {
        let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(tool))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| panic!("{tool} on test PATH"));
        std::os::unix::fs::symlink(real, fake_bin.join(tool)).unwrap();
    }
    let fake_path = fake_bin.to_string_lossy().into_owned();
    let out = fx.mq_env(
        &["serve", "--once", "--poll-ms", "50"],
        &[("PATH", &fake_path)],
    );
    assert!(
        !out.status.success(),
        "serve must refuse before its first cycle:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(text.contains("cargo not found"), "{text}");
    assert!(text.contains("preflight"), "{text}");
    // Refused at startup: no daemon pid was ever written.
    assert!(!state_dir(&fx).join("serve.pid").exists());
}

#[test]
fn install_serve_unit_renders_an_explicit_toolchain_path() {
    let fx = setup("install-unit");
    let toolchain = fx.root.join("toolchain-bin");
    std::fs::create_dir_all(&toolchain).unwrap();
    let cargo = toolchain.join("cargo");
    std::fs::write(&cargo, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let toolchain_text = toolchain.to_string_lossy().into_owned();
    let out = fx.mq_ok(&[
        "install-serve-unit",
        "--print",
        "--toolchain-bin",
        &toolchain_text,
    ]);
    assert!(
        out.contains(&format!(
            "Environment=PATH={toolchain_text}:/usr/local/bin:/usr/bin:/bin"
        )),
        "{out}"
    );
    assert!(out.contains("ExecStart="), "{out}");
    assert!(out.contains(" serve --poll-ms 250"), "{out}");
    assert!(!out.contains("__TOOLCHAIN_BIN__"), "{out}");
    // Writing installs exactly what --print renders.
    let output = fx.root.join("units").join("merge-queue-serve.service");
    let output_text = output.to_string_lossy().into_owned();
    let written = fx.mq_ok(&[
        "install-serve-unit",
        "--toolchain-bin",
        &toolchain_text,
        "--output",
        &output_text,
    ]);
    assert!(written.contains("wrote"), "{written}");
    let file = std::fs::read_to_string(&output).unwrap();
    assert!(
        file.contains(&format!("Environment=PATH={toolchain_text}:")),
        "{file}"
    );
    // A toolchain directory without cargo is refused, naming cargo.
    let empty = fx.root.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let empty_text = empty.to_string_lossy().into_owned();
    let out = fx.mq(&[
        "install-serve-unit",
        "--print",
        "--toolchain-bin",
        &empty_text,
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cargo not found"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn one_shot_shadow_behavior_unchanged_by_serve_shadow() {
    // Guard: adding `serve --shadow` must not change `run --shadow`.
    let fx = setup("serve-shadow-oneshot");
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    let before = fx.remote_main();
    let out = fx.mq_ok(&["run", "--shadow", "--json"]);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["mode"], "shadow", "{report}");
    assert_eq!(fx.remote_main(), before);
    assert_eq!(item_status(&fx, 1), "queued");
    let text = fx.mq_ok(&["run", "--shadow"]);
    assert!(text.contains("Shadow mode"), "{text}");
}

/// A queue whose validator records its process id (also its process group: the queue starts
/// each runner in a group of its own), then sleeps far longer than any test waits and would
/// end red. A stop that read the kill as a result would eject the change.
fn setup_slow(tag: &str) -> (Fixture, PathBuf) {
    let fx = Fixture::new(tag);
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    let pid_file = fx.root.join("validator.pid");
    let run = format!("echo $$ > {}; sleep 60; exit 1", pid_file.display());
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        &run,
    ]);
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    (fx, pid_file)
}

fn validator_pid(pid_file: &std::path::Path) -> u32 {
    wait_for("the validation to start", Duration::from_secs(30), || {
        std::fs::read_to_string(pid_file).is_ok_and(|text| text.trim().parse::<u32>().is_ok())
    });
    std::fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn signal(target: &str) {
    let sent = Command::new("kill")
        .args(["-TERM", "--", target])
        .status()
        .expect("run kill");
    assert!(sent.success(), "kill -TERM {target}");
}

fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn newest_report(fx: &Fixture) -> Value {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(state_dir(fx).join("runs"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("report.json").is_file())
        .collect();
    dirs.sort();
    let text = std::fs::read_to_string(dirs.last().expect("a run report").join("report.json"));
    serde_json::from_str(&text.unwrap()).unwrap()
}

/// After a stop: the change is still queued, nothing was ejected, and the run says why.
fn assert_stopped_without_verdict(fx: &Fixture, why: &str) {
    assert_eq!(item_status(fx, 1), "queued");
    let report = newest_report(fx);
    assert!(report["ejected"].as_array().unwrap().is_empty(), "{report}");
    assert!(report["landed"].as_array().unwrap().is_empty(), "{report}");
    let stopped = report["stopped"].as_str().unwrap();
    assert!(stopped.contains(why), "{stopped}");
    assert!(stopped.contains("the changes stay queued"), "{stopped}");
}

#[test]
fn sigterm_mid_validation_cancels_it_and_ejects_nothing() {
    // A service manager that signals only the daemon (KillMode=mixed): the daemon itself
    // cancels the validation's process group and exits promptly, with no verdict.
    let (fx, pid_file) = setup_slow("serve-sigterm-mid-cycle");
    let mut daemon = Daemon::start(&fx);
    let validator = validator_pid(&pid_file);
    signal(&daemon.0.id().to_string());
    wait_for("daemon exit", Duration::from_secs(15), || {
        daemon.0.try_wait().is_ok_and(|s| s.is_some())
    });
    assert_eq!(daemon.0.wait().unwrap().code(), Some(0));
    wait_for(
        "the validation to be cancelled",
        Duration::from_secs(5),
        || !alive(validator),
    );
    assert_stopped_without_verdict(&fx, "stop request");
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn a_control_group_stop_ejects_nothing() {
    // A service manager that signals every process in the unit (systemd's default
    // KillMode=control-group): the validation dies of the signal at the same moment the daemon
    // is told to stop. Its death is not a red result.
    let (fx, pid_file) = setup_slow("serve-cgroup-stop");
    let mut daemon = Daemon::start(&fx);
    let validator = validator_pid(&pid_file);
    signal(&format!("-{validator}"));
    signal(&daemon.0.id().to_string());
    wait_for("daemon exit", Duration::from_secs(15), || {
        daemon.0.try_wait().is_ok_and(|s| s.is_some())
    });
    assert_eq!(daemon.0.wait().unwrap().code(), Some(0));
    assert_eq!(item_status(&fx, 1), "queued");
    assert!(
        newest_report(&fx)["ejected"].as_array().unwrap().is_empty(),
        "{}",
        newest_report(&fx)
    );
}

#[test]
#[ignore = "agent-utils-2918: signals a bare pid"]
fn a_validation_killed_from_outside_stops_the_run_without_a_verdict() {
    // The validation alone is killed (an operator, the OOM killer): the daemon keeps running,
    // the run stops with no verdict and says why, and the change stays queued for a retry.
    let (fx, pid_file) = setup_slow("serve-validation-killed");
    let daemon = Daemon::start(&fx);
    let validator = validator_pid(&pid_file);
    signal(&format!("-{validator}"));
    wait_for("the failed cycle", Duration::from_secs(15), || {
        heartbeat(&fx)["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("killed by signal 15"))
    });
    assert_stopped_without_verdict(&fx, "the validation runner was killed by signal 15");
    daemon.stop();
}

#[test]
fn run_stops_on_sigterm_mid_validation_without_a_verdict() {
    // A one-shot `run` honours the same stop: Ctrl-C or a service stop cancels its
    // validations instead of orphaning them, and ejects nothing.
    let (fx, pid_file) = setup_slow("run-sigterm-mid-validation");
    let mut command = Command::new(env!("CARGO_BIN_EXE_merge-queue"));
    command
        .args(["run", "--json"])
        .current_dir(fx.queue())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (key, value) in IDENTITY {
        command.env(key, value);
    }
    command.env_remove("MERGE_QUEUE_STATE");
    let mut run = command.spawn().expect("spawn run");
    let validator = validator_pid(&pid_file);
    signal(&run.id().to_string());
    wait_for("run exit", Duration::from_secs(15), || {
        run.try_wait().is_ok_and(|s| s.is_some())
    });
    let out = run.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(!alive(validator), "validation left running");
    assert_stopped_without_verdict(&fx, "stop request");
}

fn status_json(fx: &Fixture) -> Value {
    let out = fx.mq(&["status", "--json"]);
    serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap_or(Value::Null)
}

#[test]
fn status_counts_a_slot_and_a_batch_only_while_a_validation_runs() {
    let fx = Fixture::new("status-occupancy");
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed tests");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    // The validation waits until the test opens the gate.
    let gate = fx.root.join("gate");
    let validator = format!("while [ ! -e '{}' ]; do sleep 0.05; done", gate.display());
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        &validator,
    ]);
    let daemon = Daemon::start(&fx);
    fx.branch("a", &[("tests/a", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "a"]);
    wait_for("a slot and a batch in use", Duration::from_secs(20), || {
        let report = status_json(&fx);
        report["slots_in_use"] == 1 && report["active_batches"] == serde_json::json!([[1]])
    });
    // The daemon's own heartbeat keeps the count current during the work cycle.
    wait_for("the heartbeat's slot count", Duration::from_secs(5), || {
        heartbeat(&fx)["slots_in_use"] == 1
    });
    std::fs::write(&gate, "").unwrap();
    wait_for("landing", Duration::from_secs(20), || {
        item_status(&fx, 1) == "landed"
    });
    wait_for("idle", Duration::from_secs(10), || {
        heartbeat(&fx)["state"] == "idle"
    });
    // The run planned a batch and left its checkout in a slot; neither is in use now.
    let report = status_json(&fx);
    assert_eq!(report["active_batches"], serde_json::json!([]), "{report}");
    assert!(report["slots_total"].as_u64() >= Some(1), "{report}");
    assert_eq!(report["slots_in_use"], 0, "{report}");
    let text = fx.mq_ok(&["status"]);
    assert!(text.contains("window: no active batches"), "{text}");
    assert!(text.contains("slots: 0 in use"), "{text}");
    wait_for(
        "the heartbeat's idle slot count",
        Duration::from_secs(5),
        || heartbeat(&fx)["slots_in_use"] == 0,
    );
    daemon.stop();
}

#[test]
fn status_names_only_the_batches_the_run_builds() {
    // #1's pins cannot be recounted, so the run skips it while building the batch: the window
    // shows #2 alone, not the plan's #1 and #2.
    let fx = Fixture::new("status-built-window");
    let pin = "ci/manifest-plan/src/validation_dag_static.rs";
    let pins = |alpha: u64| {
        format!("pub(super) const NEXTEST_EXPECTED_COUNTS: &[(&str, u64)] = &[\n    (\"test.alpha\", {alpha}),\n];\n")
    };
    fx.write(pin, &pins(10));
    fx.write("tests/t0", "ok\n");
    fx.commit_all("seed");
    git(&fx.dev(), &["push", "-q", "origin", "HEAD:main"]);
    let gate = fx.root.join("gate");
    let validator = format!(
        "i=0; while [ ! -e '{gate}' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; [ -e '{gate}' ]",
        gate = gate.display()
    );
    fx.mq_ok(&[
        "init",
        "--remote",
        "origin",
        "--validator",
        "command",
        "--validator-run",
        &validator,
        "--recount-pins",
    ]);
    // A second occurrence of the pin: no (name, occurrence) match, so it cannot be recounted.
    let doubled = "pub(super) const NEXTEST_EXPECTED_COUNTS: &[(&str, u64)] = &[\n    (\"test.alpha\", 11),\n    (\"test.alpha\", 1),\n];\n";
    fx.branch("bad", &[(pin, doubled), ("tests/bad", "ok\n")]);
    fx.branch("good", &[("tests/good", "ok\n")]);
    fx.mq_ok(&["submit", "1", "--head", "bad"]);
    fx.mq_ok(&["submit", "2", "--head", "good"]);
    let daemon = Daemon::start(&fx);
    wait_for("a validation in a slot", Duration::from_secs(30), || {
        status_json(&fx)["slots_in_use"] == 1
    });
    wait_for("the window the run built", Duration::from_secs(5), || {
        status_json(&fx)["active_batches"] == serde_json::json!([[2]])
    });
    std::fs::write(&gate, "").unwrap();
    wait_for("landing", Duration::from_secs(30), || {
        item_status(&fx, 2) == "landed"
    });
    assert_eq!(item_status(&fx, 1), "queued");
    daemon.stop();
}
