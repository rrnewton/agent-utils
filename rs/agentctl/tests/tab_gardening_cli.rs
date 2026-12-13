//! CLI-level pins for the broken-config tab gardening wiring
//! (#2878): `tabs enable` refuses in the refusal shape and
//! `tabs check --json` reports the config-unreadable row with
//! exit 2, driven through the real binary so the per-subcommand
//! config loading in `cli.rs` is covered, not only the functions.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

struct Scratch {
    root: PathBuf,
    registry: PathBuf,
}

impl Scratch {
    fn broken_config(label: &str) -> Self {
        let scratch = Self::empty(label);
        fs::write(scratch.registry.join("watch.json"), "{not json")
            .expect("write broken watch config");
        scratch
    }

    fn empty(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-tab-gardening-cli-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let registry = root.join("registry");
        fs::create_dir_all(&registry).expect("create registry");
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).expect("registry mode");
        Self { root, registry }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .current_dir(&self.root)
            .env("HOME", self.root.join("home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            // No systemctl can run: the runner reads unknown, so a
            // broken config alone proves nothing and check exits 2.
            .env("AGENTCTL_SYSTEMCTL", self.root.join("absent-systemctl"))
            .env_remove("AGENTCTL_TEST_HARNESS")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("AGENTCLOUD_SESSION_ID")
            .arg("--registry")
            .arg(&self.registry)
            .arg("--herdr-bin")
            .arg(self.root.join("absent-herdr"))
            .args(arguments);
        command
    }

    fn run(&self, arguments: &[&str]) -> (i32, String, String) {
        let output = self.command(arguments).output().expect("run agentctl");
        (
            output.status.code().expect("exit code"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn json(stdout: &str) -> serde_json::Value {
    serde_json::from_str(stdout)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {stdout}"))
}

#[test]
fn broken_config_enable_refuses_with_next_command() {
    let scratch = Scratch::broken_config("enable");
    let (code, stdout, _stderr) = scratch.run(&["tabs", "enable"]);
    assert_eq!(code, 1, "{stdout}");
    let document = json(&stdout);
    assert_eq!(document["schema"], "agentctl-tabs-enable/v1", "{document}");
    assert_eq!(document["enabled"], false, "{document}");
    assert!(
        document["refused"]
            .as_str()
            .expect("refused text")
            .contains("watch configuration cannot be read"),
        "{document}"
    );
    assert!(
        document["refused"]
            .as_str()
            .expect("refused text")
            .contains("; next: "),
        "{document}"
    );
    assert!(
        document["next_command"]
            .as_str()
            .expect("next_command field")
            .contains("rerun agentctl tabs enable"),
        "{document}"
    );
    assert_eq!(document["dry_run"], serde_json::Value::Null, "{document}");
    assert_eq!(document["unit"], "agent-watch.service", "{document}");
    assert_eq!(document["runner"], "watch", "{document}");
    // The timer form names its own runner and unit.
    let (code, stdout, _stderr) = scratch.run(&["tabs", "enable", "--timer"]);
    assert_eq!(code, 1, "{stdout}");
    let document = json(&stdout);
    assert_eq!(document["runner"], "timer", "{document}");
    assert!(
        document["unit"]
            .as_str()
            .expect("timer unit")
            .ends_with(".timer"),
        "{document}"
    );
    assert!(document["next_command"].is_string(), "{document}");
}

#[test]
fn broken_config_check_exits_two_with_json_rows() {
    let scratch = Scratch::broken_config("check");
    let (code, stdout, _stderr) = scratch.run(&["tabs", "check", "--json"]);
    assert_eq!(code, 2, "{stdout}");
    let document = json(&stdout);
    assert_eq!(document["schema"], "agentctl-tabs-check/v1", "{document}");
    assert_eq!(document["ok"], false, "{document}");
    assert_eq!(document["violations"], serde_json::json!([]), "{document}");
    let unproven: Vec<&str> = document["unproven"]
        .as_array()
        .expect("unproven rows")
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert!(unproven.contains(&"config-unreadable"), "{document}");
    assert!(unproven.contains(&"runner-unproven"), "{document}");
    let config_row = document["unproven"]
        .as_array()
        .expect("unproven rows")
        .iter()
        .find(|row| row["name"] == "config-unreadable")
        .expect("config row");
    assert!(
        config_row["fix"]
            .as_str()
            .expect("config fix")
            .contains("watch.json"),
        "{document}"
    );
    // The text form names the same row and keeps exit 2.
    let (code, stdout, _stderr) = scratch.run(&["tabs", "check"]);
    assert_eq!(code, 2, "{stdout}");
    assert!(stdout.contains("config-unreadable"), "{stdout}");
    assert!(
        stdout.contains("cannot prove the workspace clean"),
        "{stdout}"
    );
}

/// #3208 tab-gardening-foreground-runner: on a host where systemctl
/// cannot run, a long-running `agentctl watch` records itself after
/// its first pass and `tabs check` proves it as the foreground runner;
/// once it stops, the same record proves gardening off.
#[test]
fn foreground_watch_is_proven_without_systemd() {
    let scratch = Scratch::empty("foreground");
    let mut watch = scratch
        // Only the tab_hygiene duty runs: nothing outside the scratch
        // registry is probed, repaired or told.
        .command(&[
            "watch",
            "--interval",
            "10",
            "--state-dir",
            scratch
                .root
                .join("watch-state")
                .to_str()
                .expect("utf-8 path"),
            "--duty=notify=off",
            "--duty=status_requests=off",
            "--duty=unit_repair=off",
            "--duty=herdr=off",
            "--duty=slot_images=off",
            "--duty=restore_check=off",
            "--duty=queue_drain=off",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start watch");
    let record = scratch.registry.join("tab-hygiene-foreground.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !record.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let written = fs::read_to_string(&record);
    let (code, stdout, _stderr) = scratch.run(&["tabs", "check", "--json"]);
    let _ = watch.kill();
    let _ = watch.wait();
    let written = written.expect("the watch wrote its foreground record");
    let document = json(&stdout);
    assert_eq!(
        document["runner"]["via"], "foreground",
        "{document} {written}"
    );
    assert_eq!(document["runner"]["state"], "on", "{document}");
    assert_eq!(document["runner"]["foreground"]["live"], true, "{document}");
    let unproven: Vec<&str> = document["unproven"]
        .as_array()
        .expect("unproven rows")
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert!(!unproven.contains(&"runner-unproven"), "{document}");
    assert_eq!(document["violations"], serde_json::json!([]), "{document}");
    // Herdr is absent here, so the live tabs stay unproven: exit 2.
    assert_eq!(code, 2, "{stdout}");
    // The watch stopped: the record now proves gardening off.
    let (code, stdout, _stderr) = scratch.run(&["tabs", "check", "--json"]);
    let document = json(&stdout);
    assert_eq!(code, 1, "{stdout}");
    assert_eq!(document["runner"]["state"], "off", "{document}");
    assert_eq!(
        document["violations"][0]["name"], "hygiene-daemon-dead",
        "{document}"
    );
}
