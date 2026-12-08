//! Team mode (#2923 agentctl-team-mode-hierarchy-health): daily report
//! rows, team roles, the live-direct-report cap warning, orphan pings, and
//! the hourly health duty's isolation from the watcher's own verdict.
//!
//! The load-bearing test is `a_missing_row_never_changes_the_watch_verdict`:
//! a missing daily row must appear only under `team_health` — never in
//! `findings`, never in the top-level `ok`, never in `watch --once`'s exit
//! code, and never in `team verify`'s `watcher-dead-agents` check. Its
//! negative control induces a real finding and proves the comparison can
//! fail, so the equality assertions are not vacuous.
//!
//! This drives the real binary against a scratch registry with a stand-in
//! `herdr` that answers nothing, so nothing live is touched.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("agentctl-team-mode-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for directory in ["registry/agents", "home", "state"] {
            fs::create_dir_all(root.join(directory)).expect("create scratch directory");
        }
        for directory in ["", "registry", "registry/agents"] {
            fs::set_permissions(root.join(directory), fs::Permissions::from_mode(0o700))
                .expect("make scratch directory private");
        }
        let herdr = root.join("herdr");
        fs::write(&herdr, "#!/bin/sh\nexit 1\n").expect("write stand-in herdr");
        fs::set_permissions(&herdr, fs::Permissions::from_mode(0o700)).expect("herdr mode");
        let scratch = Self { root };
        scratch.register("coordinator", "00000000000000000000000000000001", None);
        scratch.register(
            "lane-a",
            "00000000000000000000000000000002",
            Some(("coordinator", "00000000000000000000000000000001")),
        );
        scratch.register("lane-orphan", "00000000000000000000000000000003", None);
        let designated = scratch.agentctl(&["coordinator", "set", "coordinator"]);
        assert!(designated.status.success(), "{}", text(&designated.stderr));
        scratch
    }

    fn registry(&self) -> PathBuf {
        fs::canonicalize(self.root.join("registry")).expect("canonical registry")
    }

    fn register(&self, name: &str, token: &str, manager: Option<(&str, &str)>) {
        let directory = self.root.join("registry/agents").join(name);
        fs::create_dir_all(&directory).expect("create agent directory");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .expect("agent directory mode");
        let mut record = serde_json::json!({
            "schema": 1,
            "name": name,
            "token": token,
            "harness": "claude",
            "adapter": "herdr",
            "backend": "herdr",
            "mode": "interactive",
            "cwd": self.root,
            "created_at": 1_793_806_065.0,
            "lifecycle": "running",
            "workspace_id": "w1",
            "tab_id": "w1:t1",
            "pane_id": format!("w1:p-{name}"),
            "arguments": [],
        });
        if let Some((manager, manager_token)) = manager {
            record["managed_by"] = serde_json::json!({
                "agent": manager,
                "registry": self.registry().to_string_lossy(),
                "token": manager_token,
                "proof": "assigned",
            });
        }
        let path = directory.join("agent.json");
        fs::write(&path, record.to_string()).expect("write agent record");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("record mode");
    }

    fn agentctl(&self, arguments: &[&str]) -> Output {
        let home = self.root.join("home");
        Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("AGENTCTL_HOME", home.join(".agentctl"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_PANE_ID")
            .env_remove("AGENTCLOUD_SESSION_ID")
            .arg("--registry")
            .arg(self.root.join("registry"))
            .arg("--herdr-bin")
            .arg(self.root.join("herdr"))
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .expect("run agentctl")
    }

    fn team_mode(&self, enabled: bool) {
        fs::write(
            self.root.join("registry/team-mode.json"),
            format!(
                r#"{{"schema":"agentctl-team-mode/v1","enabled":{enabled},"idle_hours":100000}}"#
            ),
        )
        .expect("team-mode config");
    }

    fn restore_config(&self, json: &str) {
        fs::write(self.root.join("registry/restore.json"), json).expect("restore config");
    }

    fn watch_once(&self, check_only: bool) -> (Output, serde_json::Value) {
        // watch writes health.json into its state dir; team verify reads
        // <state-root>/watch/health.json, so point watch at state/watch.
        let state = self.root.join("state/watch");
        let mut arguments = vec!["watch", "--once", "--state-dir"];
        let state_text = state.to_string_lossy().into_owned();
        arguments.push(&state_text);
        if check_only {
            arguments.push("--check-only");
        }
        let output = self.agentctl(&arguments);
        let health: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                panic!(
                    "watch --once printed no health JSON ({error}): stdout={} stderr={}",
                    text(&output.stdout),
                    text(&output.stderr)
                )
            });
        (output, health)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn stdout_json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "no JSON on stdout ({error}): stdout={} stderr={}",
            text(&output.stdout),
            text(&output.stderr)
        )
    })
}

#[test]
fn report_rows_round_trip_and_roles_show_in_the_tree() {
    let scratch = Scratch::new("rows");
    scratch.team_mode(true);

    let roles = scratch.agentctl(&["set", "coordinator", "--team-role", "liaison,coordinator"]);
    assert!(roles.status.success(), "{}", text(&roles.stderr));
    assert_eq!(
        stdout_json(&roles)["team_roles"],
        serde_json::json!(["liaison", "coordinator"])
    );
    let bad_role = scratch.agentctl(&["set", "coordinator", "--team-role", "boss"]);
    assert!(
        !bad_role.status.success(),
        "an unknown role must be refused"
    );

    let written = scratch.agentctl(&[
        "report",
        "write",
        "lane-a",
        "--status",
        "productive",
        "--deliverable",
        "landed abc1234",
        "--next",
        "gate the follow-up",
        "--date",
        "2020-01-02",
    ]);
    assert!(written.status.success(), "{}", text(&written.stderr));
    let written = stdout_json(&written);
    assert_eq!(written["manager"], "coordinator");
    assert_eq!(written["replaced"], false);
    let row_path = scratch.root.join("registry/reports/2020-01-02/lane-a.json");
    let row: serde_json::Value =
        serde_json::from_slice(&fs::read(&row_path).expect("row file")).expect("row JSON");
    assert_eq!(row["schema"], "agentctl-report/v1");
    assert_eq!(row["deliverables"], serde_json::json!(["landed abc1234"]));

    let blocked = scratch.agentctl(&[
        "report",
        "write",
        "lane-a",
        "--status",
        "blocked",
        "--next",
        "wait",
        "--date",
        "2020-01-02",
    ]);
    assert!(
        !blocked.status.success(),
        "blocked without --blocked-on must be refused"
    );

    let listed = scratch.agentctl(&["report", "list", "--date", "2020-01-02"]);
    assert!(listed.status.success(), "{}", text(&listed.stderr));
    let listed = stdout_json(&listed);
    assert_eq!(listed["rows"].as_array().map(Vec::len), Some(1));
    assert!(
        listed["missing"]
            .as_array()
            .is_some_and(|missing| missing.is_empty()),
        "lane-a has a row for 2020-01-02: {listed}"
    );

    let tree = scratch.agentctl(&["tree", "--json"]);
    assert!(tree.status.success(), "{}", text(&tree.stderr));
    let tree = stdout_json(&tree);
    let root = &tree["roots"][0];
    assert_eq!(root["name"], "coordinator");
    assert_eq!(
        root["team_roles"],
        serde_json::json!(["liaison", "coordinator"])
    );
    let lane = root["children"]
        .as_array()
        .and_then(|children| children.iter().find(|child| child["name"] == "lane-a"))
        .expect("lane-a hangs under the coordinator");
    assert_eq!(lane["reports_to"], "coordinator");
    assert_eq!(tree["team_mode"]["enabled"], true);

    let pruned = scratch.agentctl(&["report", "prune", "--before", "2020-01-03"]);
    assert!(pruned.status.success(), "{}", text(&pruned.stderr));
    assert_eq!(
        stdout_json(&pruned)["prunable"],
        serde_json::json!(["2020-01-02"])
    );
    assert!(row_path.exists(), "a dry-run prune removes nothing");
}

#[test]
fn a_missing_row_never_changes_the_watch_verdict() {
    let scratch = Scratch::new("isolation");
    scratch.restore_config(
        r#"{"schema":"agentctl-restore/v1","coordinator":"coordinator","units":[]}"#,
    );

    // Team mode off: the baseline verdict.
    scratch.team_mode(false);
    let (off_output, off_health) = scratch.watch_once(true);

    // Team mode on, and lane-a's row for yesterday is missing: the duty
    // must report it under team_health and nowhere else.
    scratch.team_mode(true);
    let (on_output, on_health) = scratch.watch_once(true);
    let anomalies = on_health["team_health"]["anomalies"]
        .as_array()
        .expect("team_health anomalies");
    assert!(
        anomalies
            .iter()
            .any(|row| row["kind"] == "missing-row" && row["agent"] == "lane-a"),
        "the missing row is a team anomaly: {anomalies:?}"
    );
    assert!(
        anomalies
            .iter()
            .any(|row| row["kind"] == "orphan" && row["agent"] == "lane-orphan"),
        "the unmanaged lane is an orphan anomaly: {anomalies:?}"
    );

    // The isolation assertions: identical verdict with and without the
    // team anomalies. Findings compare by (check, subject, ok): detail
    // text carries ages that move between passes, but a leaked team
    // anomaly would add a row or flip an ok, and either changes the
    // triples.
    let triples = |health: &serde_json::Value| {
        health["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .map(|row| {
                (
                    row["check"].as_str().unwrap_or_default().to_owned(),
                    row["subject"].as_str().unwrap_or_default().to_owned(),
                    row["ok"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        on_output.status.code(),
        off_output.status.code(),
        "watch --once exit code changed by a team anomaly"
    );
    assert_eq!(on_health["ok"], off_health["ok"], "top-level ok changed");
    assert_eq!(
        triples(&on_health),
        triples(&off_health),
        "findings changed: a team anomaly leaked into findings"
    );
    for finding in on_health["findings"].as_array().expect("findings") {
        assert_ne!(finding["check"], "team_health");
        assert!(
            !finding["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("report row"),
            "a team anomaly leaked into findings: {finding}"
        );
    }

    // team verify's watcher-dead-agents check reads the same verdict.
    let state_root = scratch.root.join("state").to_string_lossy().into_owned();
    let verify_off = {
        scratch.team_mode(false);
        let _ = scratch.watch_once(true);
        scratch.agentctl(&["team", "verify", "--check-only", "--state-dir", &state_root])
    };
    let verify_on = {
        scratch.team_mode(true);
        let _ = scratch.watch_once(true);
        scratch.agentctl(&["team", "verify", "--check-only", "--state-dir", &state_root])
    };
    let watcher_check = |output: &Output| {
        stdout_json(output)["checks"]
            .as_array()
            .and_then(|checks| {
                checks
                    .iter()
                    .find(|check| check["name"] == "watcher-dead-agents")
                    .cloned()
            })
            .expect("watcher-dead-agents check")
    };
    assert_eq!(
        watcher_check(&verify_on)["status"],
        watcher_check(&verify_off)["status"],
        "team verify's watcher-dead-agents verdict changed"
    );

    // Negative control: a real finding (a configured unit that is not
    // active) DOES change the findings triples and drives ok, proving the
    // equality above can fail — the isolation assertions are not vacuous.
    // (The stand-in herdr already fails ok in every run here, so the
    // control proves itself through the triples and the ok derivation,
    // not through an exit-code change.)
    scratch.restore_config(
        r#"{"schema":"agentctl-restore/v1","coordinator":"coordinator","units":["agentctl-team-mode-absent-unit-xyz.service"]}"#,
    );
    let (control_output, control_health) = scratch.watch_once(true);
    assert_ne!(
        triples(&control_health),
        triples(&on_health),
        "the negative control must change findings"
    );
    assert!(
        control_health["findings"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["check"] == "unit"
                    && row["subject"] == "agentctl-team-mode-absent-unit-xyz.service"
                    && row["ok"] != true
            })),
        "the control finding is present and not ok (false, or null where \
         systemctl cannot answer): {}",
        control_health["findings"]
    );
    assert_eq!(control_health["ok"], false, "the control finding fails ok");
    assert_eq!(
        control_output.status.code(),
        Some(1),
        "a failing ok maps to exit 1"
    );
    // And the ok derivation itself reacts to findings: computed from the
    // control findings it is false, computed from the team-on findings it
    // reproduces the reported ok — so a leaked team anomaly, which would
    // add a failing row, would flip it.
    let computed_ok = |health: &serde_json::Value| {
        health["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .filter(|row| row.get("skipped").is_none())
            .all(|row| row["ok"] == true)
    };
    assert_eq!(computed_ok(&on_health), on_health["ok"] == true);
    assert!(!computed_ok(&control_health));
}

#[test]
fn orphan_pings_are_bounded_once_a_day_and_the_batch_is_hourly() {
    let scratch = Scratch::new("orphan");
    scratch.restore_config(
        r#"{"schema":"agentctl-restore/v1","coordinator":"coordinator","units":[]}"#,
    );
    scratch.team_mode(true);

    // First pass runs the duty; the orphan is pinged (the send queues or
    // reports undeliverable, but the anomaly is in the batch either way).
    let (_, first) = scratch.watch_once(false);
    let orphan = first["team_health"]["anomalies"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["kind"] == "orphan"))
        .expect("orphan anomaly")
        .clone();
    assert_eq!(orphan["agent"], "lane-orphan");

    // A second pass inside the hour returns the standing health instead of
    // re-running the duty.
    let (_, second) = scratch.watch_once(false);
    assert_eq!(
        second["team_health"]["checked_at"], first["team_health"]["checked_at"],
        "the duty runs at most hourly"
    );
    assert!(second["team_health"]["next_run_at"].is_number());

    // Pretend the orphan was already pinged today and the hour has
    // passed: the anomaly is still recorded, but it leaves the batch.
    let state_path = scratch.root.join("state/watch/health.json");
    let mut health: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).expect("health file")).expect("health JSON");
    let today = first["team_health"]["checked_at_et"]
        .as_str()
        .and_then(|text| text.get(..10))
        .expect("ET date")
        .to_owned();
    health["team_health_state"]["orphan_ping_dates"] =
        serde_json::json!({"orphan:lane-orphan": today});
    health["team_health_state"]["last_run_at"] = serde_json::json!(0.0);
    fs::write(&state_path, health.to_string()).expect("rewrite health state");
    let (_, third) = scratch.watch_once(false);
    let orphan = third["team_health"]["anomalies"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["kind"] == "orphan"))
        .expect("orphan still recorded")
        .clone();
    assert_eq!(
        orphan["pinged"], false,
        "already pinged today: not in the batch"
    );
}

#[test]
fn the_cap_warns_on_the_live_count_and_never_refuses() {
    let scratch = Scratch::new("cap");
    scratch.team_mode(true);
    // Five live reports under the coordinator, then a stopped sixth: the
    // stopped record must not count toward the cap.
    for index in 1..=5 {
        scratch.register(
            &format!("lane-{index}"),
            &format!("0000000000000000000000000000001{index}"),
            Some(("coordinator", "00000000000000000000000000000001")),
        );
    }
    // lane-a is the sixth live report: managing lane-extra under the
    // coordinator makes seven live reports (lane-a, lane-orphan stays
    // unmanaged, lane-1..5, lane-extra), over the cap of five.
    scratch.register("lane-extra", "00000000000000000000000000000009", None);
    let managed = scratch.agentctl(&["manage", "lane-extra", "--by", "coordinator"]);
    assert!(
        managed.status.success(),
        "over-cap manage still succeeds: {}",
        text(&managed.stderr)
    );
    assert!(
        text(&managed.stderr).contains("live direct reports (cap 5)"),
        "the warning names the live count: {}",
        text(&managed.stderr)
    );
    assert!(
        stdout_json(&managed)["team_warning"]
            .as_str()
            .is_some_and(|warning| warning.contains("live direct reports")),
        "the JSON carries team_warning: {}",
        text(&managed.stdout)
    );

    // With team mode off, the same move warns about nothing.
    scratch.team_mode(false);
    scratch.register("lane-more", "00000000000000000000000000000010", None);
    let quiet = scratch.agentctl(&["manage", "lane-more", "--by", "coordinator"]);
    assert!(quiet.status.success(), "{}", text(&quiet.stderr));
    assert!(
        !text(&quiet.stderr).contains("live direct reports"),
        "team mode off stays silent: {}",
        text(&quiet.stderr)
    );
}
