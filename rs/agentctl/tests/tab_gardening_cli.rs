//! CLI-level pins for the tab gardening wiring, driven through the
//! real binary so the dispatch in `cli.rs` is covered, not only the
//! functions. Broken config (#2878): `tabs enable` refuses in the
//! refusal shape and `tabs check --json` reports the
//! config-unreadable row with exit 2. The automatic timer: a real
//! `coordinator set` and a real `start` each carry the
//! `tab_hygiene_default` object, and a pinned registry stays silent.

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

    /// One running interactive agent, `coordinator`, in layout 2: the
    /// record the `status_requests.rs` fixture registers and a real
    /// `coordinator set` designates there.
    fn register_coordinator(&self) {
        let agents = self.registry.join("agents");
        let directory = agents.join("coordinator");
        fs::create_dir_all(&directory).expect("create agent directory");
        for path in [&self.root, &agents, &directory] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .expect("private directory mode");
        }
        let record = serde_json::json!({
            "schema": 1,
            "name": "coordinator",
            "token": "00000000000000000000000000000001",
            "harness": "claude",
            "adapter": "herdr",
            "backend": "herdr",
            "mode": "interactive",
            "cwd": self.root,
            "created_at": 1_793_806_065.0,
            "lifecycle": "running",
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "pane_id": "w1:p-coordinator",
            "arguments": [],
        });
        let path = directory.join("agent.json");
        fs::write(&path, record.to_string()).expect("write agent record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("record mode");
    }

    /// A `systemctl` that records every call and answers the way a
    /// host with no user manager does: nonzero, nothing on stdout, and
    /// the bus failure on stderr. Every runner probe therefore reads
    /// unknown, which the automatic timer must degrade on rather than
    /// treating it as a clean no-runner state.
    fn fake_systemctl(&self) -> PathBuf {
        let path = self.root.join("fake-systemctl");
        fs::write(
            &path,
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> \"$AGENTCTL_TEST_SYSTEMCTL_LOG\"\n\
             echo 'Failed to connect to bus: No such file or directory' >&2\n\
             exit 1\n",
        )
        .expect("write fake systemctl");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("systemctl mode");
        path
    }

    /// One command with the automatic timer live.
    ///
    /// The test graph forces `AGENTCTL_TABS_DEFAULT_TIMER=0` (validate
    /// and the shard runners set it, so fixtures that spawn the real
    /// binary never reach a real user manager), so this command
    /// removes it explicitly. Everything the command or the hook can
    /// touch then has to name the scratch instead: the coordinator
    /// index and agent-teams state a designation writes, the XDG roots
    /// the units and watch health would land under, and an absent
    /// Herdr (the absolute `--herdr-bin` above, which the unit-path
    /// resolution accepts as given). `systemctl` stays absent unless
    /// the caller records it. An explicitly selected backend and a
    /// stale-build checkout are dropped too, since the first could
    /// select tmux, which skips the hook, and the second can refuse a
    /// registry write outright; a merely detected tmux (no Herdr
    /// installed) isn't an operator selection, so it falls through.
    fn default_timer_command(&self, arguments: &[&str]) -> Command {
        let mut command = self.command(arguments);
        command
            .env_remove("AGENTCTL_TABS_DEFAULT_TIMER")
            .env_remove("AGENTCTL_TERM_BACKEND")
            .env_remove("AGENT_UTILS_CHECKOUT")
            .env_remove("AGENTCTL_AGENT")
            .env_remove("AGENTCTL_WRKSLOTS_BIN")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_BIN_PATH")
            .env_remove("HERDR_WORKSPACE_ID")
            .env("AGENTCTL_LAYOUT_AUTO_MIGRATE", "0")
            .env("AGENTCTL_HOME", self.root.join("home/.agentctl"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude-config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env(
                "AGENTCTL_COORDINATOR_INDEX_DIR",
                self.root.join("coordinator-index"),
            )
            .env("AGENT_TEAMS_STATE_DIR", self.root.join("agent-teams"))
            .env("AGENTCTL_SYSTEMD_RUN", self.root.join("absent-systemd-run"))
            .stdin(std::process::Stdio::null());
        command
    }

    fn coordinator_set(&self) -> (i32, String, String) {
        let mut command = self.default_timer_command(&["coordinator", "set", "coordinator"]);
        command
            .env("AGENTCTL_SYSTEMCTL", self.fake_systemctl())
            .env(
                "AGENTCTL_TEST_SYSTEMCTL_LOG",
                self.root.join("systemctl.log"),
            );
        let output = command.output().expect("run agentctl coordinator set");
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

/// The automatic-timer hook through a real command, since the test
/// graph forces it off everywhere else and deleting this call site,
/// or the `tab_hygiene_default` write itself, would otherwise pass every
/// test. `coordinator set` needs no Herdr here: the designation reads
/// records only, an absent `--herdr-bin` resolves no socket, and the
/// hook degrades on the unproven runner before any census could call
/// Herdr at all. The same registry then takes a pin, which the hook
/// has to honour before it probes anything, the degraded outcome
/// cached a moment earlier included.
#[test]
fn coordinator_set_reports_the_degraded_timer_and_a_pin_stays_silent() {
    let scratch = Scratch::empty("default-timer");
    scratch.register_coordinator();

    let (code, stdout, stderr) = scratch.coordinator_set();
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    // The command itself succeeded; the hook never fails what called it.
    assert_eq!(document["designated"], true, "{document}");
    assert_eq!(document["name"], "coordinator", "{document}");
    assert!(scratch.registry.join("coordinator.json").is_file());
    let default = &document["tab_hygiene_default"];
    assert_eq!(default["state"], "degraded", "{document}");
    let detail = default["detail"].as_str().expect("degraded detail");
    assert!(detail.contains("tab gardening"), "{document}");
    assert!(
        default["fix"]
            .as_str()
            .expect("degraded fix")
            .contains("agentctl tabs enable --timer"),
        "{document}"
    );
    assert!(
        stderr.contains(&format!("agentctl: warning: {detail}")),
        "{stderr}"
    );
    // The hook really probed the runner, and an unproven runner means
    // it installed nothing: no unit directory, no write verbs.
    let probes =
        fs::read_to_string(scratch.root.join("systemctl.log")).expect("the hook called systemctl");
    assert!(!probes.trim().is_empty(), "no runner probes recorded");
    for line in probes.lines() {
        let verb = line.split_whitespace().nth(1).unwrap_or_default();
        assert!(
            matches!(verb, "is-active" | "is-enabled"),
            "an unproven runner got a {verb} call: {probes}"
        );
    }
    assert!(!scratch.root.join("config/systemd").exists());

    // The blocked outcome was cached: the same warning, no probes.
    let (code, stdout, stderr) = scratch.coordinator_set();
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(
        document["tab_hygiene_default"]["state"], "degraded",
        "{document}"
    );
    assert_eq!(
        document["tab_hygiene_default"]["detail"], detail,
        "{document}"
    );
    assert_eq!(
        fs::read_to_string(scratch.root.join("systemctl.log")).expect("probe log"),
        probes,
        "a cached degradation was probed again"
    );

    // An operator's opt-out beats the cached degradation: no field,
    // no warning, and not even another probe.
    fs::write(
        scratch.registry.join("tab-hygiene.pin"),
        "the operator opted out\n",
    )
    .expect("write the pin");
    let (code, stdout, stderr) = scratch.coordinator_set();
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["designated"], true, "{document}");
    assert_eq!(document["name"], "coordinator", "{document}");
    assert!(document.get("tab_hygiene_default").is_none(), "{document}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert_eq!(
        fs::read_to_string(scratch.root.join("systemctl.log")).expect("probe log"),
        probes,
        "a pinned registry was probed anyway"
    );
}

/// The same hook through `start`, the path the feature is mainly for:
/// deleting that call site passed every other test, since the smoke
/// above covers only the designation.
///
/// This is the lightest successful start the suite already runs, the
/// `headless_turnover.rs` registration without its fake harness.
/// `--no-launch` records a headless Claude Code agent and stops
/// there, so nothing checks for a user manager, launches a wrapper,
/// opens a viewer tab, or resolves a `claude` binary; the status the
/// start ends with reads the record, its queue and event log, and a
/// control socket that doesn't exist yet. An absent Herdr and an
/// absent `systemctl` are therefore both safe, which is exactly the
/// host the hook has to degrade on, and an unproven runner degrades
/// it before any census could call Herdr. An absent `systemctl` isn't
/// probed at all (#3402), and the start is where that still speaks:
/// `list` and `status` stay silent about gardening on this host,
/// while the automatic timer's warning names the missing tool,
/// because a degraded timer is a visible state. The effort and the
/// permission bypass aren't optional: a start that declares neither
/// refuses before it records anything.
#[test]
fn start_registers_the_agent_and_reports_the_degraded_timer() {
    let scratch = Scratch::empty("default-timer-start");
    let work = scratch.root.join("work");
    fs::create_dir_all(&work).expect("create working directory");
    for path in [&scratch.root, &work] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("private directory mode");
    }

    let output = scratch
        .default_timer_command(&[
            "start",
            "fresh-lane",
            "--mode",
            "headless",
            "--harness",
            "claude",
            "--effort",
            "high",
            "--harness-arg=--permission-mode=bypassPermissions",
            "--no-launch",
            "--cwd",
            work.to_str().expect("utf-8 path"),
        ])
        .output()
        .expect("run agentctl start");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    // The start itself succeeded; the hook never fails what called it.
    assert_eq!(output.status.code(), Some(0), "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["name"], "fresh-lane", "{document}");
    assert_eq!(document["harness"], "claude", "{document}");
    assert_eq!(document["mode"], "headless", "{document}");
    assert_eq!(document["lifecycle"], "running", "{document}");
    assert_eq!(
        document["cwd"],
        fs::canonicalize(&work)
            .expect("canonical working directory")
            .display()
            .to_string(),
        "{document}"
    );
    // Nothing launched, as asked: no wrapper answers the new record.
    assert_eq!(
        document["wrapper_launched_pid"],
        serde_json::Value::Null,
        "{document}"
    );
    // Dead or unreachable by path length; either way no wrapper answers.
    assert!(
        matches!(
            document["agent_status"].as_str(),
            Some("dead" | "unreachable")
        ),
        "{document}"
    );
    assert!(
        scratch
            .registry
            .join("agents/fresh-lane/agent.json")
            .is_file(),
        "{document}"
    );

    // A fresh registry has the duty on and no pin, so the hook ran,
    // found no `systemctl` to probe with, and said so in the report
    // and on stderr (#3402). The missing tool named in the detail is
    // what proves this degradation rather than some other one
    // standing in, and it's named without the absent program's path,
    // since no probe ran to learn one from. The coordinator test
    // above is the other half: a `systemctl` that's there and failing
    // records its probes and degrades in the bus failure's own words.
    let default = &document["tab_hygiene_default"];
    assert_eq!(default["state"], "degraded", "{document}");
    let detail = default["detail"].as_str().expect("degraded detail");
    assert!(detail.contains("tab gardening"), "{document}");
    assert!(
        detail.contains("systemctl is not installed, so no systemd runner can be probed"),
        "{document}"
    );
    assert!(!detail.contains("absent-systemctl"), "{document}");
    assert!(
        default["fix"]
            .as_str()
            .expect("degraded fix")
            .contains("agentctl tabs enable --timer"),
        "{document}"
    );
    assert!(
        stderr.contains(&format!("agentctl: warning: {detail}")),
        "{stderr}"
    );
    // An unproven runner means the hook installed nothing, and the
    // blocked outcome is the one it cached for the next start.
    assert!(!scratch.root.join("config/systemd").exists());
    assert!(scratch.registry.join("tab-hygiene-default.json").is_file());
}

/// One loud load per command. A `restore.json` that still holds a
/// watch key and a key this build doesn't know earns two warnings on
/// every loud load, and detection and the duty setter each used to
/// load again: check printed each
/// warning twice and a disable that turned the duty off could print
/// each one four times. Status keeps the one loud detection, check
/// keeps the CLI's loud load, and disable keeps its before-detection;
/// everything after those reads quietly.
///
/// The order matters here. Disable runs last, and it really turns
/// the duty off in the same `restore.json` that carries both
/// warnings, so its quiet duty setter, its verifying reload and its
/// after-detection would each have warned again on the old code.
#[test]
fn status_check_and_disable_each_warn_about_the_config_once() {
    let scratch = Scratch::empty("warning-counts");
    scratch.register_coordinator();
    fs::write(
        scratch.registry.join("restore.json"),
        r#"{"schema":"agentctl-restore/v1","duties":{"tab_hygiene":true},"future_sentinel":1}"#,
    )
    .expect("write restore config");
    let run_with = |arguments: &[&str], systemctl: Option<PathBuf>| {
        // The scratch environment the hook tests use (no explicit
        // backend, no layout migration, every XDG root in the
        // scratch), with the automatic timer itself off: none of
        // these commands runs it, and the counts shouldn't depend
        // on that staying true.
        let mut command = scratch.default_timer_command(arguments);
        command
            .env("AGENTCTL_TABS_DEFAULT_TIMER", "0")
            .env("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
            .env_remove("AGENTCTL_CHAT_BRIDGE");
        if let Some(systemctl) = systemctl {
            command.env("AGENTCTL_SYSTEMCTL", systemctl).env(
                "AGENTCTL_TEST_SYSTEMCTL_LOG",
                scratch.root.join("systemctl.log"),
            );
        }
        let output = command.output().expect("run agentctl");
        (
            output.status.code().expect("exit code"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let run = |arguments: &[&str]| run_with(arguments, None);
    let once = |what: &str, stderr: &str| {
        for needle in [
            "watch settings (duties) are in",
            "has key(s) this agentctl does not know: future_sentinel",
        ] {
            assert_eq!(
                stderr.matches(needle).count(),
                1,
                "{what} should warn {needle:?} once:\n{stderr}"
            );
        }
    };

    // Status probes the record's pane, so it needs a Herdr that
    // answers the reads. This is the `chdir_help_json.rs` stand-in
    // for the coordinator record above, written where the scratch
    // command already points `--herdr-bin`; `systemctl` stays
    // absent, so status says nothing about gardening at all (#3402)
    // and no off warning joins the two config warnings.
    let herdr = scratch.root.join("absent-herdr");
    fs::write(
        &herdr,
        format!(
            "#!/bin/sh\n\
             case \"$1 $2\" in\n\
             \x20 \"agent list\") printf '{{\"result\":{{\"agents\":[]}}}}\\n' ;;\n\
             \x20 \"pane list\") printf '{{\"result\":{{\"panes\":[{{\"pane_id\":\"w1:p-coordinator\",\"tab_id\":\"w1:t1\",\"workspace_id\":\"w1\"}}]}}}}\\n' ;;\n\
             \x20 \"tab list\") printf '{{\"result\":{{\"tabs\":[]}}}}\\n' ;;\n\
             \x20 \"workspace list\") printf '{{\"result\":{{\"workspaces\":[]}}}}\\n' ;;\n\
             \x20 \"agent get\") printf '{{\"result\":{{\"agent\":{{\"name\":\"coordinator\",\"pane_id\":\"w1:p-coordinator\",\"revision\":1,\"state_change_seq\":1}}}}}}\\n' ;;\n\
             \x20 \"pane get\") printf '{{\"result\":{{\"pane\":{{\"pane_id\":\"w1:p-coordinator\",\"tab_id\":\"w1:t1\",\"workspace_id\":\"w1\",\"cwd\":\"{}\",\"agent\":\"claude\",\"agent_status\":\"idle\"}}}}}}\\n' ;;\n\
             \x20 \"pane read\") printf 'hello from pane\\n' ;;\n\
             \x20 *) exit 1 ;;\n\
             esac\n",
            scratch.root.display()
        ),
    )
    .expect("write stand-in herdr");
    fs::set_permissions(&herdr, fs::Permissions::from_mode(0o700)).expect("herdr mode");
    let (code, stdout, stderr) = run(&["status", "coordinator"]);
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["name"], "coordinator", "{document}");
    assert!(document.get("tab_hygiene").is_none(), "{document}");
    assert!(!stderr.contains("tab hygiene"), "{stderr}");
    once("status", &stderr);

    // The same status with a `systemctl` that's there and failing
    // (#3402): the recording shim is what proves detection tells the
    // two hosts apart, since the probes really happen when the tool
    // exists, and the object stays, naming the failure somebody may
    // need to see. The loud load still happens once.
    let (code, stdout, stderr) =
        run_with(&["status", "coordinator"], Some(scratch.fake_systemctl()));
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["tab_hygiene"]["state"], "unknown", "{document}");
    assert_eq!(
        document["tab_hygiene"]["detail"],
        "the keeper unit cannot be probed: \
         Failed to connect to bus: No such file or directory",
        "{document}"
    );
    once("status with a failing systemctl", &stderr);
    let probes = fs::read_to_string(scratch.root.join("systemctl.log")).expect("probe log");
    let probes: Vec<&str> = probes.lines().collect();
    assert_eq!(probes.len(), 4, "{probes:?}");
    assert!(
        probes
            .iter()
            .all(|line| line.contains("is-active") || line.contains("is-enabled")),
        "{probes:?}"
    );

    // Check and disable need no Herdr, and leaving the stand-in in
    // place would let the census half-prove tabs instead.
    fs::remove_file(&herdr).expect("remove stand-in herdr");
    let (code, stdout, stderr) = run(&["tabs", "check", "--json"]);
    assert_eq!(code, 2, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["schema"], "agentctl-tabs-check/v1", "{stdout}");
    // Asking about gardening by name gets the whole answer (#3402):
    // the check names the missing tool status stayed silent about.
    let runner = document["unproven"]
        .as_array()
        .expect("unproven rows")
        .iter()
        .find(|row| row["name"] == "runner-unproven")
        .expect("runner row");
    assert_eq!(
        runner["evidence"], "systemctl is not installed, so no systemd runner can be probed",
        "{document}"
    );
    once("tabs check", &stderr);

    let (code, stdout, stderr) = run(&["tabs", "disable", "--reason", "manual tab layout"]);
    assert_eq!(code, 0, "{stdout} {stderr}");
    let document = json(&stdout);
    assert_eq!(document["disabled"], true, "{document}");
    assert_eq!(document["duty_tab_hygiene"], false, "{document}");
    once("tabs disable", &stderr);
    // The duty really moved in restore.json, unknown key and all,
    // which is what gave the later quiet loads something to warn
    // about had they stayed loud.
    let restore: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(scratch.registry.join("restore.json")).unwrap())
            .expect("restore.json still parses");
    assert_eq!(restore["duties"]["tab_hygiene"], false, "{restore}");
    assert_eq!(restore["future_sentinel"], 1, "{restore}");
}
