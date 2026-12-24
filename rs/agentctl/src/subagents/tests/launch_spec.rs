use super::*;

const TIMEOUT: Duration = Duration::from_secs(30);
const CODEX: &str = "/usr/local/bin/codex_cli/codex";

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// Adopt the fake's hand-started Codex pane, whose pinned process (pid 300) ran `argv`.
fn adopted(argv: Option<&[&str]>, reports_session: bool) -> (Fixture, Value) {
    let fixture = Fixture::new();
    fixture
        .client
        .report_session
        .store(reports_session, Ordering::Relaxed);
    if let Some(argv) = argv {
        fixture
            .client
            .command_lines
            .lock()
            .unwrap()
            .insert(300, strings(argv));
    }
    let result = fixture.adopt();
    (fixture, result)
}

fn kill(fixture: &Fixture, record: &AgentRecord) {
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    // Adoption created no tab, so count the adopted one before a replacement is allocated.
    fixture.client.environments.lock().unwrap().push(Vec::new());
}

#[test]
fn start_records_the_exact_launch_before_herdr_reports_back() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                model: Some("chosen".to_owned()),
                harness_args: strings(&["--dangerously-skip-permissions"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let spec = record.launch_spec.clone().unwrap();
    let native = record.native_session.clone().unwrap();
    assert_eq!(spec["source"], "start");
    assert_eq!(spec["executable"], Value::Null);
    assert_eq!(spec["argv"], json!(record.arguments));
    assert_eq!(
        record.arguments,
        strings(&[
            "--session-id",
            &native.value,
            "--model",
            "chosen",
            "--dangerously-skip-permissions"
        ])
    );
    assert_eq!(
        spec["native_session"],
        json!({"agent": "claude", "value": native.value, "source": "asserted"})
    );
}

#[test]
fn status_never_prints_a_token_like_launch_value() {
    // #1937: a token in argv reaches status only as a flag name, never a value.
    let fixture = Fixture::new();
    let token = "sk-test-token-1937";
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                model: Some("chosen".to_owned()),
                harness_args: strings(&["--api-key", token, "--effort=high", token]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let shown = fixture.manager().status("worker").unwrap().to_string();
    let listed = json!(fixture.manager().list().unwrap()).to_string();
    assert!(!shown.contains(token), "{shown}");
    assert!(!listed.contains(token), "{listed}");
    let full = fixture
        .manager()
        .status_showing("worker", true)
        .unwrap()
        .to_string();
    assert!(full.contains(token), "{full}");
    let record = fixture.manager().load("worker").unwrap();
    assert!(record.launch_spec.unwrap().to_string().contains(token));
}

#[test]
fn adopt_reads_the_pinned_command_line_and_its_conversation() {
    let argv = [CODEX, "resume", "argv-conversation", "--no-alt-screen"];
    let (_fixture, result) = adopted(Some(&argv), false);
    let spec = &result["launch_spec"];
    assert_eq!(spec["source"], "adopt");
    assert_eq!(spec["executable"], CODEX);
    // Human-facing output redacts values (#1937); the record keeps the vector.
    assert_eq!(spec["argv"], json!(["<set>", "<set>", "--no-alt-screen"]));
    assert_eq!(spec["workspace_label"], "subagents");
    assert_eq!(
        spec["native_session"],
        json!({"agent": "codex", "value": "argv-conversation", "source": "argv"})
    );
}

#[test]
fn adopt_without_a_readable_command_line_records_no_spec_and_cannot_revive() {
    let (fixture, result) = adopted(None, false);
    assert!(result.get("launch_spec").is_none());
    let record = fixture.manager().load("foreign").unwrap();
    kill(&fixture, &record);
    let plan = fixture
        .manager()
        .revive("foreign", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked");
    assert!(plan["reason"]
        .as_str()
        .unwrap()
        .contains("agentctl anchor foreign --replace"));
}

#[test]
fn anchor_records_a_caller_conversation_and_refuses_a_contradiction() {
    // No command line at adopt, so no recorded selector: the caller
    // id outranks the argv selector read now (#1603
    // agentctl-orphaned-harness). A spec that had recorded
    // `launched-as` would bind it instead.
    let (fixture, _) = adopted(None, false);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, strings(&[CODEX, "resume", "launched-as"]));
    let anchored = fixture
        .manager()
        .anchor("foreign", false, Some("after-clear"))
        .unwrap();
    assert_eq!(anchored["launch_spec_source"], "anchor");
    let record = fixture.manager().load("foreign").unwrap();
    assert_eq!(
        record.launch_spec.as_ref().unwrap()["native_session"],
        json!({"agent": "codex", "value": "after-clear", "source": "caller"})
    );
    // The caller-named session is also the record's top-level one, so
    // status shows it without reading the spec (#948).
    let native = record.native_session.as_ref().expect("top-level native");
    assert_eq!(native.value, "after-clear");
    assert_eq!(native.source, "asserted");
    let status = fixture.manager().status("foreign").unwrap();
    assert_eq!(status["native_session"]["value"], "after-clear", "{status}");

    let (reported, result) = adopted(Some(&[CODEX, "resume", "x"]), true);
    let session = result["session_value"].as_str().unwrap().to_owned();
    assert_ne!(session, "different");
    let before = reported.manager().load("foreign").unwrap().launch_spec;
    let error = reported
        .manager()
        .anchor("foreign", false, Some("different"))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("contradicts the session Herdr reports"));
    assert_eq!(
        reported.manager().load("foreign").unwrap().launch_spec,
        before
    );
}

#[test]
fn revive_replays_an_adopted_spec_as_an_owned_agent_and_leaves_the_old_pane() {
    let argv = [
        CODEX,
        "resume",
        "lead-conversation",
        "--no-alt-screen",
        "--dangerously-bypass-approvals-and-sandbox",
    ];
    let (fixture, _) = adopted(Some(&argv), false);
    let old = fixture.manager().load("foreign").unwrap();
    kill(&fixture, &old);
    let plan = fixture
        .manager()
        .revive("foreign", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "revive", "{plan}");
    let result = fixture
        .manager()
        .revive("foreign", false, Some(&old.token), TIMEOUT)
        .unwrap();
    assert_eq!(result["revived"], true);
    assert_eq!(result["pane_closed"], false);
    assert_eq!(result["tab_closed"], false);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    let new = fixture.manager().load("foreign").unwrap();
    let expected = strings(&argv[1..]);
    assert_eq!(new.adapter, "herdr");
    assert_eq!(new.arguments, expected);
    assert_eq!(new.resume.as_deref(), Some("lead-conversation"));
    assert!(new.foreign_shell_identity.is_none());
    let spec = new.launch_spec.unwrap();
    assert_eq!(spec["source"], "revive");
    assert_eq!(spec["argv"], json!(expected));
    assert_eq!(spec["workspace_label"], "subagents");
}

#[test]
fn revive_refuses_a_spec_whose_program_is_not_the_harness() {
    let (fixture, _) = adopted(
        Some(&["/usr/bin/node", "/opt/cli.js", "resume", "x"]),
        false,
    );
    let old = fixture.manager().load("foreign").unwrap();
    kill(&fixture, &old);
    let plan = fixture
        .manager()
        .revive("foreign", true, None, TIMEOUT)
        .unwrap();
    assert!(
        plan["reason"]
            .as_str()
            .unwrap()
            .contains("is not the codex harness"),
        "{plan}"
    );
}

#[test]
fn record_with_a_malformed_spec_is_refused() {
    let fixture = Fixture::new();
    fixture.start(None);
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let mut document = agent::read_private_json(&path).unwrap();
    document["launch_spec"]["argv"] = json!(["", "x"]);
    agent::atomic_json(&path, &document).unwrap();
    let error = fixture.manager().load("worker").unwrap_err();
    assert!(error.to_string().contains("invalid launch spec (argv)"));
}

/// A resumed Codex launch whose readiness wait failed while the harness came up anyway.
fn failed_codex_launch() -> (Fixture, AgentRecord) {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "liteinst",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                resume: Some("goal-conversation".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load("liteinst").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("agent start: timed out waiting for agent startup".to_owned());
    record.harness_identity = None;
    record.anchor_rule = None;
    record.terminal_id = None;
    record.session_agent = None;
    record.session_value = None;
    fixture.manager().save(&record).unwrap();
    (fixture, record)
}

#[test]
fn promote_pins_a_live_harness_behind_a_failed_launch_without_touching_its_tab() {
    let (fixture, record) = failed_codex_launch();
    let result = fixture
        .manager()
        .promote("liteinst", Some(&record.token))
        .unwrap();
    assert_eq!(result["promoted"], true);
    let promoted = fixture.manager().load("liteinst").unwrap();
    assert_eq!(promoted.lifecycle, "running");
    assert!(promoted.error.is_none());
    assert!(promoted.harness_anchor().is_some());
    assert!(promoted.terminal_id.is_some());
    assert_eq!(promoted.token, record.token);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    let error = fixture.manager().promote("liteinst", None).unwrap_err();
    assert!(error
        .to_string()
        .contains("applies to a launch_failed record"));
}

#[test]
fn promote_refuses_unless_the_launched_harness_is_provably_there() {
    for failure in ["absent", "token", "unpinned"] {
        let (fixture, record) = failed_codex_launch();
        match failure {
            "absent" => {
                fixture
                    .client
                    .dead_panes
                    .lock()
                    .unwrap()
                    .insert(record.pane_id.clone().unwrap());
                fixture.client.started.store(false, Ordering::Relaxed);
            }
            "unpinned" => fixture
                .client
                .missing_harness_identity
                .store(true, Ordering::Relaxed),
            _ => {}
        }
        let token = if failure == "token" {
            Some("stale")
        } else {
            None
        };
        assert!(
            fixture.manager().promote("liteinst", token).is_err(),
            "{failure}"
        );
        assert_eq!(
            fixture.manager().load("liteinst").unwrap().lifecycle,
            "launch_failed",
            "{failure}"
        );
    }
}

/// A Codex harness started behind a root slot relay, its process pinned at launch.
fn relay_worker() -> (Fixture, AgentRecord) {
    relay_worker_of("codex")
}

fn relay_worker_of(harness: &str) -> (Fixture, AgentRecord) {
    let fixture = Fixture::new();
    *fixture.client.relay_verdict.lock().unwrap() = Some((harness.to_owned(), "idle".to_owned()));
    // The fake names a pane's harness from its launch, which a relay never makes through Herdr.
    fixture
        .client
        .launches
        .lock()
        .unwrap()
        .insert("owned".to_owned(), (harness.to_owned(), Vec::new()));
    // A relayed Claude reports no native session to Herdr.
    fixture
        .client
        .report_session
        .store(harness == "codex", Ordering::Relaxed);
    let project = fixture.root.join("project");
    fs::create_dir_all(&project).unwrap();
    let executable = fake_wrkslots(&fixture.root, &fixture.root, "root");
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                slot: Some(SlotLaunch {
                    slot: "s1".to_owned(),
                    project: Some(project),
                    executable: Some(executable),
                    ..SlotLaunch::default()
                }),
                harness: harness.to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    // The fake reports a pinned custom process alive while its pane holds it.
    fixture.client.custom_processes.lock().unwrap().insert(
        record.pane_id.clone().unwrap(),
        record.custom_process_identity.clone().unwrap(),
    );
    (fixture, record)
}

#[test]
fn a_relay_launch_records_its_spec_and_anchor_backfills_one_from_the_pinned_process() {
    let (fixture, mut record) = relay_worker();
    let spec = record.launch_spec.clone().unwrap();
    assert_eq!(spec["source"], "start");
    assert_eq!(spec["executable"], "/opt/bin/codex");
    assert_eq!(spec["argv"], json!(record.arguments));
    assert_eq!(spec["slot"], "s1");
    assert_eq!(spec["slot_isolation"], "root");
    // A record written before launch specs existed: anchor reads the pinned process.
    record.launch_spec = None;
    fixture.manager().save(&record).unwrap();
    let identity = record.custom_process_identity.clone().unwrap();
    let mut argv = vec!["/opt/bin/codex".to_owned()];
    argv.extend(record.arguments.iter().cloned());
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(identity.pid, argv);
    let result = fixture.manager().anchor("worker", false, None).unwrap();
    assert_eq!(result["launch_spec_source"], "anchor");
    assert_eq!(result["replaced"], false);
    let backfilled = fixture.manager().load("worker").unwrap();
    assert_eq!(backfilled.custom_process_identity, Some(identity.clone()));
    assert_eq!(
        backfilled.launch_spec.unwrap()["argv"],
        json!(record.arguments)
    );
    fixture.client.command_lines.lock().unwrap().clear();
    let error = fixture.manager().anchor("worker", false, None).unwrap_err();
    assert!(error.to_string().contains("cannot read the command line"));
}

#[test]
fn anchor_replace_pins_a_hand_resumed_muse_and_refuses_unrelated_processes() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--model".to_owned(), "m".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let pane = record.pane_id.clone().unwrap();
    // The launch pin is gone after a reboot: no live custom process is recorded.
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(&pane);
    let session = record
        .native_session
        .as_ref()
        .map(|native| native.value.clone())
        .or_else(|| record.session_value.clone())
        .unwrap_or_else(|| "sess-1".to_owned());
    let mut resumed = vec!["/usr/local/bin/muse".to_owned()];
    resumed.extend(record.arguments.iter().cloned());
    resumed.extend(["resume".to_owned(), session.clone()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, resumed.clone());
    let error = fixture.manager().anchor("worker", false, None).unwrap_err();
    assert!(error.to_string().contains("not provably alive"), "{error}");
    // An unrelated foreground argv is refused even with --replace.
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, vec!["/usr/bin/node".to_owned(), "app.js".to_owned()]);
    assert!(fixture.manager().anchor("worker", true, None).is_err());
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, resumed);
    let result = fixture.manager().anchor("worker", true, None).unwrap();
    assert_eq!(result["replaced"], true);
    assert_eq!(result["harness_pid"], 300);
    let saved = fixture.manager().load("worker").unwrap();
    assert_eq!(saved.custom_process_identity.unwrap().pid, 300);
    let native = saved.native_session.unwrap();
    assert_eq!(native.value, session);
    assert_eq!(native.source, "observed");
    let mut expected = record.arguments.clone();
    expected.extend(["resume".to_owned(), session]);
    assert_eq!(saved.launch_spec.unwrap()["argv"], json!(expected));
}

#[test]
fn anchor_new_conversation_rebinds_a_fresh_muse_session() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--model".to_owned(), "m".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let pane = record.pane_id.clone().unwrap();
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(&pane);
    let mut fresh = vec!["/usr/local/bin/muse".to_owned()];
    fresh.extend(record.arguments.iter().cloned());
    fresh.extend(["resume".to_owned(), "sess-new".to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, fresh);
    // The resumed-session pin refuses a different session; the explicit
    // new-conversation rebind accepts it and keeps the old one in history.
    assert!(fixture.manager().anchor("worker", true, None).is_err());
    let result = fixture
        .manager()
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    assert_eq!(result["session"], "sess-new");
    let saved = fixture.manager().load("worker").unwrap();
    let native = saved.native_session.unwrap();
    assert_eq!(native.value, "sess-new");
    // The pane does not report the asserted session, so it never pins routing (#1020).
    assert_eq!(native.source, "asserted");
    assert_eq!(result["routing"], "pane");
    assert_eq!(saved.session_value, None);
    // No goal session was recorded, so the rebind asserts none (#1603).
    assert_eq!(saved.goal_session_id, None);
    assert!(saved.extra["former_sessions"].is_array());
}

/// A Muse worker naming its conversation only in `goal_session_id`,
/// as a v2 bind or an older flat record leaves it (#1603
/// agentctl-orphaned-harness).
fn goal_only_muse() -> (Fixture, AgentRecord) {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--model".to_owned(), "m".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load("worker").unwrap();
    record.native_session = None;
    record.session_agent = None;
    record.session_value = None;
    record.resume = None;
    record.clear_launch_spec_session();
    record.goal_session_id = Some("sess-old".to_owned());
    fixture.manager().save(&record).unwrap();
    (fixture, record)
}

#[test]
fn an_ordinary_anchor_never_writes_over_a_goal_session() {
    // #1603 agentctl-orphaned-harness: only the authorised
    // new-conversation rebind may move a goal session. A spec
    // backfilled from the pinned process, a caller-named session
    // and a hand-resumed process each refuse a different id instead
    // of manufacturing the disagreement restart refuses; the
    // hand-resumed pin counts the launch spec's session too.
    let resumed_argv = |record: &AgentRecord| {
        let mut argv = vec!["/usr/local/bin/muse".to_owned()];
        argv.extend(record.arguments.iter().cloned());
        argv.extend(["resume".to_owned(), "sess-new".to_owned()]);
        argv
    };
    let (fixture, record) = goal_only_muse();
    let identity = record.custom_process_identity.clone().unwrap();
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap(), identity.clone());
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(identity.pid, resumed_argv(&record));
    for session in [None, Some("sess-new")] {
        let refused = fixture
            .manager()
            .anchor("worker", false, session)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("goal_session_id"),
            "{session:?}: {refused}"
        );
        assert_eq!(fixture.manager().load("worker").unwrap(), record);
    }
    // A caller-named session is refused before any command line is
    // read: a changed process with an unreadable one still records it.
    assert!(fixture
        .manager()
        .captured_launch_spec(&record, None, "anchor", None, Some("sess-new"))
        .is_err());

    for spec_only in [false, true] {
        let (fixture, mut record) = goal_only_muse();
        if spec_only {
            record.goal_session_id = None;
            record.launch_spec.as_mut().unwrap()["native_session"] = json!({
                "agent": "muse", "value": "sess-old", "source": "caller"
            });
            fixture.manager().save(&record).unwrap();
        }
        fixture
            .client
            .custom_processes
            .lock()
            .unwrap()
            .remove(record.pane_id.as_ref().unwrap());
        fixture
            .client
            .command_lines
            .lock()
            .unwrap()
            .insert(300, resumed_argv(&record));
        let refused = fixture
            .manager()
            .anchor("worker", true, None)
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("contradicts the recorded session"),
            "spec_only={spec_only}: {refused}"
        );
        assert_eq!(fixture.manager().load("worker").unwrap(), record);
    }
}

#[test]
fn an_ordinary_anchor_never_writes_over_a_resume_or_spec_session() {
    // #1603 agentctl-orphaned-harness: the spec capture checked the
    // goal field alone, so an argv or caller id was written over a
    // resume-only record (and a caller id silently aligned its
    // resume), and over the launch spec's own session. Every recorded
    // selector vetoes a different chosen conversation, before any
    // command line is read for a caller id; a spec-only session no
    // other evidence names is carried into the new spec, not erased.
    for field in ["resume", "launch_spec.native_session"] {
        let (fixture, mut record) = goal_only_muse();
        record.goal_session_id = None;
        if field == "resume" {
            record.resume = Some("sess-old".to_owned());
        } else {
            record.launch_spec.as_mut().unwrap()["native_session"] = json!({
                "agent": "muse", "value": "sess-old", "source": "caller"
            });
        }
        fixture.manager().save(&record).unwrap();
        let identity = record.custom_process_identity.clone().unwrap();
        fixture
            .client
            .custom_processes
            .lock()
            .unwrap()
            .insert(record.pane_id.clone().unwrap(), identity.clone());
        let mut argv = vec!["/usr/local/bin/muse".to_owned()];
        argv.extend(record.arguments.iter().cloned());
        argv.extend(["resume".to_owned(), "sess-new".to_owned()]);
        fixture
            .client
            .command_lines
            .lock()
            .unwrap()
            .insert(identity.pid, argv);
        for session in [None, Some("sess-new")] {
            let refused = fixture
                .manager()
                .anchor("worker", false, session)
                .unwrap_err()
                .to_string();
            assert!(
                refused.contains(field) && refused.contains("sess-old"),
                "{field} {session:?}: {refused}"
            );
            assert_eq!(fixture.manager().load("worker").unwrap(), record);
        }
        assert!(
            fixture
                .manager()
                .captured_launch_spec(&record, None, "anchor", None, Some("sess-new"))
                .is_err(),
            "{field}: a caller id passed before the command line"
        );
        if field != "resume" {
            // No selector in the command line and no other evidence:
            // the spec's session is the only copy, so it survives.
            let mut argv = vec!["/usr/local/bin/muse".to_owned()];
            argv.extend(record.arguments.iter().cloned());
            fixture
                .client
                .command_lines
                .lock()
                .unwrap()
                .insert(identity.pid, argv);
            fixture.manager().anchor("worker", false, None).unwrap();
            let saved = fixture.manager().load("worker").unwrap();
            assert_eq!(saved.launch_spec_session(), Some("sess-old"));
            assert_eq!(saved.session_disagreement(), None);
            // A disagreement is never healed by a capture whose argv
            // names no conversation at all.
            let mut disagreeing = saved.clone();
            disagreeing.goal_session_id = Some("sess-other".to_owned());
            fixture.manager().save(&disagreeing).unwrap();
            let refused = fixture
                .manager()
                .anchor("worker", false, None)
                .unwrap_err()
                .to_string();
            assert!(refused.contains("recorded sessions disagree"), "{refused}");
            assert_eq!(fixture.manager().load("worker").unwrap(), disagreeing);
        }
    }
}

#[test]
fn an_unreadable_changed_anchor_keeps_the_spec_session_on_the_record() {
    // #1603 agentctl-orphaned-harness: a replaced harness whose
    // command line cannot be read drops the stale spec, but that spec
    // may hold the only resumable copy of the conversation -- alone,
    // or beside a veto-only goal pin. The session moves to the top
    // field before the spec goes, with no caller id to record it.
    for goal in [false, true] {
        let (fixture, _) = adopted(Some(&[CODEX, "resume", "sess-old"]), false);
        let mut record = fixture.manager().load("foreign").unwrap();
        assert_eq!(
            record.recorded_session_selectors(),
            [("launch_spec.native_session", "sess-old")],
            "goal={goal}"
        );
        if goal {
            record.goal_session_id = Some("sess-old".to_owned());
            fixture.manager().save(&record).unwrap();
        }
        let pane = record.pane_id.clone().unwrap();
        fixture
            .client
            .harness_pids
            .lock()
            .unwrap()
            .insert(pane, 501);
        let result = fixture.manager().anchor("foreign", true, None).unwrap();
        assert_eq!(result["replaced"], true, "goal={goal}: {result}");
        assert_eq!(result["launch_spec_source"], Value::Null, "goal={goal}");
        let saved = fixture.manager().load("foreign").unwrap();
        assert!(saved.launch_spec.is_none(), "goal={goal}");
        let native = saved.native_session.as_ref().expect("spec session kept");
        assert_eq!(native.value, "sess-old", "goal={goal}");
        assert_eq!(native.source, "asserted", "goal={goal}");
        assert_eq!(
            saved.goal_session_id.as_deref(),
            goal.then_some("sess-old"),
            "goal={goal}"
        );
        assert_eq!(saved.session_disagreement(), None, "goal={goal}");
    }
}

#[test]
fn a_new_conversation_rebind_remembers_a_goal_only_session() {
    // #1603 agentctl-orphaned-harness: any selector may be the only
    // copy of the old id, so the authorised rebind's history is not
    // read from the top and flat fields alone.
    let (fixture, record) = goal_only_muse();
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(record.pane_id.as_ref().unwrap());
    let mut argv = vec!["/usr/local/bin/muse".to_owned()];
    argv.extend(record.arguments.iter().cloned());
    argv.extend(["resume".to_owned(), "sess-new".to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, argv);
    let result = fixture
        .manager()
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    assert_eq!(result["previous"]["session"], "sess-old", "{result}");
    let saved = fixture.manager().load("worker").unwrap();
    assert_eq!(saved.extra["former_sessions"], json!(["sess-old"]));
    assert_eq!(saved.goal_session_id.as_deref(), Some("sess-new"));
    assert_eq!(saved.session_disagreement(), None);
}

#[test]
fn a_new_conversation_rebind_remembers_every_disagreeing_session() {
    // #1603 agentctl-orphaned-harness: the authorised rebind is the
    // live repair for a record whose fields disagree, so its history
    // keeps every id it moves away from, not the first selector alone.
    let (fixture, mut record) = goal_only_muse();
    record.native_session = Some(NativeSession::new("muse", "sess-top", "asserted"));
    record.launch_spec.as_mut().unwrap()["native_session"] = json!({
        "agent": "muse", "value": "sess-spec", "source": "caller"
    });
    fixture.manager().save(&record).unwrap();
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(record.pane_id.as_ref().unwrap());
    let mut argv = vec!["/usr/local/bin/muse".to_owned()];
    argv.extend(record.arguments.iter().cloned());
    argv.extend(["resume".to_owned(), "sess-new".to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, argv);
    fixture
        .manager()
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    let saved = fixture.manager().load("worker").unwrap();
    assert_eq!(
        saved.extra["former_sessions"],
        json!(["sess-old", "sess-spec", "sess-top"])
    );
    assert_eq!(saved.goal_session_id.as_deref(), Some("sess-new"));
    assert_eq!(saved.session_disagreement(), None);
}

// #1020 agentctl-rebind-queue-target: a new-conversation rebind keeps the record and its queue
// bound to the same target, and never types or drops prompts queued for the old conversation
// without the operator's word.

/// A started Muse worker whose pane now runs `muse ... resume sess-new` under a process the
/// record does not pin yet; its record and queue are bound to session `sess-old`.
fn muse_worker_resumed_elsewhere() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: vec!["--model".to_owned(), "m".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    let queue = manager.queue("worker").unwrap();
    let pane_bound = record.target().unwrap();
    record.session_agent = Some("muse".to_owned());
    record.session_value = Some("sess-old".to_owned());
    record.native_session = Some(NativeSession::new("muse", "sess-old", "observed"));
    manager.save(&record).unwrap();
    agent::rebind_queue(&queue, &pane_bound, &record.target().unwrap()).unwrap();
    let pane = record.pane_id.clone().unwrap();
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .remove(&pane);
    let mut fresh = vec!["/usr/local/bin/muse".to_owned()];
    fresh.extend(record.arguments.iter().cloned());
    fresh.extend(["resume".to_owned(), "sess-new".to_owned()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, fresh);
    (fixture, queue)
}

fn queue_binding(queue: &Path) -> Value {
    serde_json::from_slice(&fs::read(queue.join("target.json")).unwrap()).unwrap()
}

#[test]
fn a_new_conversation_rebind_moves_the_queue_to_the_record_target() {
    let (fixture, queue) = muse_worker_resumed_elsewhere();
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    record.resume = Some("sess-old".to_owned());
    manager.save(&record).unwrap();
    assert_eq!(queue_binding(&queue)["kind"], "session");
    let result = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    assert_eq!(result["routing"], "pane");
    assert_eq!(result["queue_rebound_from"]["value"], "sess-old");
    let saved = manager.load("worker").unwrap();
    let binding = queue_binding(&queue);
    assert_eq!(binding["kind"], "pane");
    assert_eq!(binding["pane_id"], json!(saved.pane_id));
    assert!(
        agent::queue_binding_mismatch(&queue, &saved.target().unwrap())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        saved.extra["queue_rebinds"][0]["previous"]["value"],
        "sess-old"
    );
    // A recorded resume follows the native session, as validation requires (#948).
    assert_eq!(saved.resume.as_deref(), Some("sess-new"));
    assert!(manager.status("worker").unwrap()["queue_binding_mismatch"].is_null());
    // Repeating the rebind finds the queue already bound to the record and changes nothing.
    let again = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    assert!(again["queue_rebound_from"].is_null());
    assert_eq!(queue_binding(&queue), binding);
}

#[test]
fn a_rebind_that_wrote_the_asserted_session_into_routing_is_repaired_by_repeating_it() {
    // The live case: an earlier rebind routed by the asserted session while the queue stayed
    // bound to the pane, so every send and drain was refused.
    let (fixture, queue) = muse_worker_resumed_elsewhere();
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    let session_bound = record.target().unwrap();
    record.session_value = None;
    record.session_agent = None;
    let pane_bound = record.target().unwrap();
    agent::rebind_queue(&queue, &session_bound, &pane_bound).unwrap();
    record.session_agent = Some("muse".to_owned());
    record.session_value = Some("sess-new".to_owned());
    record.native_session = Some(NativeSession::new("muse", "sess-new", "asserted"));
    manager.save(&record).unwrap();
    let status = manager.status("worker").unwrap();
    let mismatch = &status["queue_binding_mismatch"];
    assert_eq!(mismatch["queue"]["kind"], "pane", "{status}");
    assert_eq!(mismatch["record"]["kind"], "session", "{status}");
    assert!(mismatch["fix"]
        .as_str()
        .unwrap()
        .contains("agentctl anchor worker --replace --session-id sess-new --new-conversation"));
    manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    let saved = manager.load("worker").unwrap();
    assert_eq!(saved.session_value, None);
    assert_eq!(queue_binding(&queue)["kind"], "pane");
    assert!(manager.status("worker").unwrap()["queue_binding_mismatch"].is_null());
}

#[test]
fn a_new_conversation_takes_delivery_before_the_pane() {
    // #2640: the rebind waits for the queue's delivery and binding
    // locks, so it holds both before it waits for the pane. While this
    // test holds the pane, the anchor must already hold delivery; in
    // the old order it waited for the pane with delivery free, and a
    // drain holding the pane and waiting for delivery wedged with it.
    let (fixture, queue) = muse_worker_resumed_elsewhere();
    let pane = fixture.manager().load("worker").unwrap().pane_id.unwrap();
    let pane_lock = agent::lock_target(&pane, "host-wide target lock").unwrap();
    std::thread::scope(|scope| {
        let anchor = scope.spawn(|| {
            fixture
                .manager()
                .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        });
        let delivery = queue.join(".delivery.lock");
        let end = Instant::now() + Duration::from_secs(3);
        let mut held = false;
        while Instant::now() < end && !anchor.is_finished() {
            let file = agent::open_private_lock(&delivery, "queue delivery lock").unwrap();
            match FileExt::try_lock_exclusive(&file) {
                Ok(()) => {
                    let _ = FileExt::unlock(&file);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    held = true;
                    break;
                }
                Err(error) => panic!("try delivery: {error}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(pane_lock);
        let result = anchor.join().unwrap();
        assert!(held, "anchor waited for the pane without holding delivery");
        result.unwrap();
    });
}

#[test]
fn prompts_queued_for_the_old_conversation_wait_for_the_operator_word() {
    let (fixture, queue) = muse_worker_resumed_elsewhere();
    let manager = fixture.manager();
    agent::enqueue(
        &queue,
        "an instruction for the old conversation",
        Some("old-1"),
    )
    .unwrap();
    agent::enqueue(&queue, "another one", Some("old-2")).unwrap();
    let before = manager.load("worker").unwrap();
    let error = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap_err()
        .to_string();
    for needle in [
        "2 prompt(s)",
        "old-1 (queued",
        "old-2",
        "--deliver-pending",
        "--cancel-pending",
    ] {
        assert!(error.contains(needle), "{needle}: {error}");
    }
    // Refused before any change: record, binding and queue as they were.
    assert_eq!(manager.load("worker").unwrap(), before);
    assert_eq!(queue_binding(&queue)["kind"], "session");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), ["old-1", "old-2"]);

    let kept = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Deliver)
        .unwrap();
    assert_eq!(kept["pending"][0]["message_id"], "old-1");
    assert_eq!(kept["pending"][0]["action"], "kept");
    assert_eq!(agent::queued_prompts(&queue).unwrap(), ["old-1", "old-2"]);

    let cancelled = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Cancel)
        .unwrap();
    // Set aside under the rebind's own delivery lock: at once, never left for a later drain.
    for (index, identifier) in ["old-1", "old-2"].iter().enumerate() {
        assert_eq!(cancelled["pending"][index]["message_id"], *identifier);
        assert_eq!(cancelled["pending"][index]["action"], "set_aside");
        assert!(queue.join(format!("cancelled/{identifier}.json")).is_file());
    }
    assert!(agent::queued_prompts(&queue).unwrap().is_empty());
    assert!(fixture.client.runs.lock().unwrap().is_empty());
}

#[test]
fn a_new_session_the_pane_reports_pins_routing_and_the_queue_follows() {
    let (fixture, queue) = muse_worker_resumed_elsewhere();
    *fixture.client.session_override.lock().unwrap() =
        Some((Some("muse".into()), Some("sess-new".into())));
    let manager = fixture.manager();
    let result = manager
        .anchor_new_conversation("worker", "sess-new", PendingChoice::Refuse)
        .unwrap();
    assert_eq!(result["routing"], "session");
    let saved = manager.load("worker").unwrap();
    assert_eq!(saved.session_value.as_deref(), Some("sess-new"));
    assert_eq!(saved.native_session.unwrap().source, "observed");
    let binding = queue_binding(&queue);
    assert_eq!(binding["kind"], "session");
    assert_eq!(binding["value"], "sess-new");
}

#[test]
fn anchor_replace_pins_a_hand_resumed_claude_behind_a_relay() {
    let (fixture, mut record) = relay_worker_of("claude");
    // Simulate the reboot: the launch pin names a dead generation.
    let mut dead = record.custom_process_identity.clone().unwrap();
    dead.pid = 9999;
    record.custom_process_identity = Some(dead.clone());
    record.native_session = None;
    record.session_value = None;
    record.resume = None;
    fixture.manager().save(&record).unwrap();
    let pane = record.pane_id.clone().unwrap();
    let mut candidate = dead.clone();
    candidate.pid = 4242;
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .insert(pane.clone(), candidate);
    let mut resumed = vec!["/usr/local/bin/claude".to_owned()];
    resumed.extend(record.arguments.iter().cloned());
    let recorded_session = record.launch_spec.as_ref().unwrap()["native_session"]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    resumed.extend(["--resume".to_owned(), recorded_session.clone()]);
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(4242, resumed);
    let result = fixture.manager().anchor("worker", true, None).unwrap();
    assert_eq!(result["replaced"], true);
    let saved = fixture.manager().load("worker").unwrap();
    assert_eq!(saved.custom_process_identity.unwrap().pid, 4242);
    assert_eq!(saved.native_session.unwrap().value, recorded_session);
}

#[test]
fn promote_marks_a_failed_relay_launch_running_when_its_pinned_harness_runs() {
    let (fixture, mut record) = relay_worker();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("timed out".to_owned());
    record.pane_reported_by_agentctl = false;
    fixture.manager().save(&record).unwrap();
    let result = fixture
        .manager()
        .promote("worker", Some(&record.token))
        .unwrap();
    assert_eq!(result["promoted"], true);
    let promoted = fixture.manager().load("worker").unwrap();
    assert_eq!(promoted.lifecycle, "running");
    assert!(promoted.error.is_none());
    assert!(promoted.pane_reported_by_agentctl);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    let mut failed = promoted;
    failed.lifecycle = "launch_failed".to_owned();
    fixture.manager().save(&failed).unwrap();
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(failed.pane_id.clone().unwrap());
    assert!(fixture.manager().promote("worker", None).is_err());
    assert_eq!(
        fixture.manager().load("worker").unwrap().lifecycle,
        "launch_failed"
    );
}

#[test]
fn stop_closes_a_launch_failed_pane_whose_name_was_never_applied() {
    // #1207 codex-start-ready: the startup wait timed out, Herdr dropped
    // the agent name, and the harness kept running in the recorded pane.
    // `stop` must still find that pane by the record's own identity and
    // close exactly it; a by-name resolution cannot, because the name
    // was never applied.
    let fixture = Fixture::new();
    fixture.start(None);
    let mut record = fixture.manager().load("worker").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("timed out waiting for agent startup".to_owned());
    record.pane_reported_by_agentctl = true;
    let pane = record.pane_id.clone().unwrap();
    fixture.manager().save(&record).unwrap();
    fixture
        .client
        .agent_get_missing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .custom_alive
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let stopped = fixture.manager().stop("worker").unwrap();
    assert_eq!(stopped["pane_closed"], true, "{stopped}");
    assert_eq!(
        *fixture.client.closed.lock().unwrap(),
        vec![pane],
        "only the recorded pane is closed"
    );
    assert!(fixture.manager().load("worker").is_err());
}

#[test]
fn stop_refuses_a_launch_failed_pane_claimed_by_a_replacement_name() {
    // The differential's replacement case: the recorded pane now
    // belongs to another agent name, so stop must not close it.
    let fixture = Fixture::new();
    fixture.start(None);
    let mut record = fixture.manager().load("worker").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("timed out waiting for agent startup".to_owned());
    record.pane_reported_by_agentctl = true;
    let pane = record.pane_id.clone().unwrap();
    fixture.manager().save(&record).unwrap();
    fixture
        .client
        .agent_get_missing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .custom_alive
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .herdr_names
        .lock()
        .unwrap()
        .insert("replacement".to_owned(), pane.clone());
    let error = fixture.manager().stop("worker").unwrap_err().to_string();
    assert!(
        error.contains("not found") || error.contains("unavailable"),
        "{error}"
    );
    assert!(
        fixture.client.closed.lock().unwrap().is_empty(),
        "the replacement pane must not be closed"
    );
    assert!(fixture.manager().load("worker").is_ok());
}

#[test]
fn deliver_while_working_queues_behind_a_working_claude_behind_a_root_slot_relay() {
    let (fixture, _) = relay_worker_of("claude");
    *fixture.client.relay_verdict.lock().unwrap() =
        Some(("claude".to_owned(), "working".to_owned()));
    let waiting = agent::DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_secs(1),
        ..agent::DrainOptions::default()
    };
    let refused = fixture
        .manager()
        .send("worker", "steer the busy lane", waiting.clone())
        .unwrap_err();
    assert!(
        refused.to_string().contains("remains pending")
            && refused.to_string().contains("last status=working"),
        "{refused}"
    );
    assert!(!fixture
        .client
        .runs
        .lock()
        .unwrap()
        .iter()
        .any(|text| text == "steer the busy lane"));
    let delivered = fixture
        .manager()
        .drain(
            "worker",
            agent::DrainOptions {
                deliver_while_working: true,
                ..waiting
            },
        )
        .unwrap();
    assert_eq!(delivered.delivered.len(), 1, "{delivered:?}");
    assert!(fixture
        .client
        .runs
        .lock()
        .unwrap()
        .iter()
        .any(|text| text == "steer the busy lane"));
}

/// An empty Codex composer with a recognised footer and no running turn.
const RELAY_CODEX_IDLE: &str =
    "• Done.\n\n» \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n  ? for shortcuts\n";
/// A Codex turn in progress, with its empty composer below the progress row.
const RELAY_CODEX_WORKING: &str = "• Working (12s • esc to interrupt)\n\n\
    » \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n  ? for shortcuts\n";

#[test]
fn a_relayed_codex_that_herdr_reads_as_unknown_is_idle_on_an_empty_composer() {
    // Herdr's Codex rules have no idle verdict: `agent explain` reports an idle Codex as
    // unknown (codex_state_ambiguous). The screen decides, as for a native Codex pane.
    let (fixture, _) = relay_worker();
    *fixture.client.relay_verdict.lock().unwrap() =
        Some(("codex".to_owned(), "unknown".to_owned()));
    let waiting = agent::DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_secs(1),
        ..agent::DrainOptions::default()
    };
    *fixture.client.screen.lock().unwrap() =
        Some("• Done.\n\n» draft text\n  ? for shortcuts\n".to_owned());
    let refused = fixture
        .manager()
        .send("worker", "first relay prompt", waiting.clone())
        .unwrap_err();
    assert!(
        refused.to_string().contains("remains pending")
            && refused.to_string().contains("last status=unknown"),
        "{refused}"
    );
    assert!(!fixture
        .client
        .runs
        .lock()
        .unwrap()
        .iter()
        .any(|text| text == "first relay prompt"));
    *fixture.client.screen.lock().unwrap() = Some(RELAY_CODEX_IDLE.to_owned());
    *fixture.client.relay_verdict_after_prompt.lock().unwrap() =
        Some(("codex".to_owned(), "working".to_owned()));
    let delivered = fixture.manager().drain("worker", waiting).unwrap();
    assert_eq!(delivered.delivered.len(), 1, "{delivered:?}");
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert!(
        runs.iter().any(|text| text == "first relay prompt"),
        "{runs:?}"
    );
}

#[test]
fn a_working_relayed_codex_takes_a_follow_up_that_steers_its_turn() {
    // A native Codex pane takes an ordinary follow-up while it works; so does a relayed one.
    let (fixture, _) = relay_worker();
    *fixture.client.relay_verdict.lock().unwrap() =
        Some(("codex".to_owned(), "working".to_owned()));
    *fixture.client.screen.lock().unwrap() = Some(RELAY_CODEX_WORKING.to_owned());
    let options = agent::DrainOptions {
        ready_timeout: Duration::ZERO,
        working_timeout: Duration::from_secs(1),
        ..agent::DrainOptions::default()
    };
    for (text, deliver_while_working) in [("steer one", false), ("steer two", true)] {
        let delivered = fixture
            .manager()
            .send(
                "worker",
                text,
                agent::DrainOptions {
                    deliver_while_working,
                    ..options.clone()
                },
            )
            .unwrap();
        assert_eq!(delivered.delivered.len(), 1, "{text}: {delivered:?}");
        assert!(fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == text));
    }
}

#[test]
fn a_goal_for_a_relayed_codex_is_refused_before_anything_is_queued() {
    let (fixture, _) = relay_worker();
    let error = fixture
        .manager()
        .goal(
            "worker",
            Some("finish the brief"),
            agent::DrainOptions {
                ready_timeout: Duration::ZERO,
                ..agent::DrainOptions::default()
            },
            None,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("nothing was queued")
            && error.to_string().contains("agentctl send"),
        "{error}"
    );
    let record = fixture.manager().load("worker").unwrap();
    assert!(
        record.goal.is_none() && record.goal_message_id.is_none(),
        "{record:?}"
    );
    let inbox = fixture.manager().queue("worker").unwrap().join("inbox");
    assert!(
        fs::read_dir(&inbox).map_or(true, |mut entries| entries.next().is_none()),
        "nothing is queued"
    );
}

// --- #1993: attach a launch profile at adoption, or afterwards by pinned verb -------------

/// Write `profiles` as the fixture project's `.agentctl/profiles.json`, one `name -> argv` per
/// entry, for the codex harness the adoption fixture runs.
fn write_profiles(fixture: &Fixture, profiles: &[(&str, &str, &[&str])]) {
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test profile config", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": profiles
                .iter()
                .map(|(name, harness, argv)| {
                    (
                        (*name).to_owned(),
                        json!({"harness": harness, "mode": "interactive", "argv": argv}),
                    )
                })
                .collect::<serde_json::Map<String, Value>>(),
        }),
    )
    .unwrap();
}

fn adopt_with_profile(fixture: &Fixture, profile: Option<&str>) -> Result<Value> {
    fixture.prepare_foreign();
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    let mut options = fixture.adopt_options();
    options.profile = profile.map(str::to_owned);
    fixture.manager().adopt("foreign", options)
}

#[test]
fn adopt_with_profile_records_it_and_status_shows_it() {
    let fixture = Fixture::new();
    write_profiles(&fixture, &[("fast", "codex", &["--yolo"])]);
    let result = adopt_with_profile(&fixture, Some("fast")).unwrap();
    assert_eq!(result["profile"], "fast", "{result}");
    let record = fixture.manager().load("foreign").unwrap();
    assert_eq!(record.profile.as_deref(), Some("fast"));
    let status = fixture.manager().status("foreign").unwrap();
    assert_eq!(status["profile"], "fast", "{status}");
}

#[test]
fn adopt_refuses_a_missing_or_mismatched_profile() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[("other", "claude", &["--dangerously-skip-permissions"])],
    );
    let missing = adopt_with_profile(&fixture, Some("nope")).unwrap_err();
    assert!(missing.to_string().contains("is not defined"), "{missing}");
    // The profile names another harness kind: never attached to a codex lane.
    let mismatched = adopt_with_profile(&fixture, Some("other")).unwrap_err();
    assert!(
        mismatched.to_string().contains("names harness"),
        "{mismatched}"
    );
    // A refused adoption registers nothing, so the name is still free.
    let fixture = Fixture::new();
    write_profiles(&fixture, &[("fast", "codex", &["--yolo"])]);
    let result = adopt_with_profile(&fixture, Some("fast")).unwrap();
    assert_eq!(result["profile"], "fast");
}

#[test]
fn promote_accepts_the_printed_marker_and_refuses_it_after_replacement() {
    // #2743: the marker from default output is a promote input for its own
    // generation only.
    let (fixture, record) = failed_codex_launch();
    let marker = crate::subagents::token_marker(&record.token);
    let result = fixture
        .manager()
        .promote("liteinst", Some(&marker))
        .unwrap();
    assert_eq!(result["promoted"], true);

    let (fixture, mut record) = failed_codex_launch();
    let old_marker = crate::subagents::token_marker(&record.token);
    record.token = "replacement-generation".to_owned();
    fixture.manager().save(&record).unwrap();
    let error = fixture
        .manager()
        .promote("liteinst", Some(&old_marker))
        .unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(
        !error.to_string().contains("replacement-generation"),
        "{error}"
    );
    assert_eq!(
        fixture.manager().load("liteinst").unwrap().lifecycle,
        "launch_failed"
    );
}

#[test]
fn bind_profile_accepts_the_printed_marker_and_refuses_it_after_replacement() {
    // #2743: the marker binds its own generation; after replacement the old
    // marker refuses, and the refusal prints no token value.
    let fixture = Fixture::new();
    write_profiles(&fixture, &[("fast", "codex", &["--yolo"])]);
    fixture.adopt();
    let old = fixture.manager().load("foreign").unwrap();
    let bound = fixture
        .manager()
        .bind_profile(
            "foreign",
            "fast",
            &crate::subagents::token_marker(&old.token),
        )
        .unwrap();
    assert_eq!(bound["profile"], "fast", "{bound}");

    let fixture = Fixture::new();
    write_profiles(&fixture, &[("fast", "codex", &["--yolo"])]);
    fixture.adopt();
    let mut record = fixture.manager().load("foreign").unwrap();
    let old_token = record.token.clone();
    record.token = "replacement-generation".to_owned();
    fixture.manager().save(&record).unwrap();
    let error = fixture
        .manager()
        .bind_profile(
            "foreign",
            "fast",
            &crate::subagents::token_marker(&old_token),
        )
        .unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
    assert!(!error.to_string().contains(&old_token), "{error}");
    assert!(
        !error.to_string().contains("replacement-generation"),
        "{error}"
    );
    assert_eq!(fixture.manager().load("foreign").unwrap().profile, None);
}

#[test]
fn bind_profile_attaches_only_with_the_exact_token() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[
            ("fast", "codex", &["--yolo"]),
            ("slow", "claude", &["--dangerously-skip-permissions"]),
        ],
    );
    fixture.adopt();
    let old = fixture.manager().load("foreign").unwrap();
    assert_eq!(old.profile, None);

    // The exact token binds, and status names the profile.
    let bound = fixture
        .manager()
        .bind_profile("foreign", "fast", &old.token)
        .unwrap();
    assert_eq!(bound["profile"], "fast", "{bound}");

    // Binding the same profile again is a no-op success.
    let again = fixture
        .manager()
        .bind_profile("foreign", "fast", &old.token)
        .unwrap();
    assert_eq!(again["profile"], "fast");

    let record = fixture.manager().load("foreign").unwrap();
    assert_eq!(record.profile.as_deref(), Some("fast"));
    let status = fixture.manager().status("foreign").unwrap();
    assert_eq!(status["profile"], "fast", "{status}");

    // Wrong token, missing profile, another profile already attached, and another harness'
    // profile all refuse and change nothing.
    let wrong = fixture
        .manager()
        .bind_profile("foreign", "fast", "replaced-token")
        .unwrap_err();
    assert!(wrong.to_string().contains("was replaced"), "{wrong}");
    let missing = fixture
        .manager()
        .bind_profile("foreign", "nope", &record.token)
        .unwrap_err();
    assert!(missing.to_string().contains("is not defined"), "{missing}");
    let attached = fixture
        .manager()
        .bind_profile("foreign", "fast", &record.token)
        .unwrap();
    assert_eq!(attached["profile"], "fast");
    write_profiles(
        &fixture,
        &[
            ("fast", "codex", &["--yolo"]),
            ("fast2", "codex", &["--yolo", "--profile-arg"]),
            ("other", "claude", &["--dangerously-skip-permissions"]),
        ],
    );
    let second = fixture
        .manager()
        .bind_profile("foreign", "fast2", &record.token)
        .unwrap_err();
    assert!(
        second.to_string().contains("already has launch profile"),
        "{second}"
    );
    let mismatched = fixture
        .manager()
        .bind_profile("foreign", "other", &record.token)
        .unwrap_err();
    assert!(
        mismatched.to_string().contains("names harness"),
        "{mismatched}"
    );
    assert_eq!(
        fixture
            .manager()
            .load("foreign")
            .unwrap()
            .profile
            .as_deref(),
        Some("fast")
    );
}

#[test]
fn revive_after_binding_rebuilds_from_the_attached_profile() {
    let fixture = Fixture::new();
    write_profiles(&fixture, &[("fast", "codex", &["--yolo", "--profile-arg"])]);
    let argv = [CODEX, "resume", "argv-conversation", "--yolo"];
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(300, strings(&argv));
    let adopted = fixture.adopt();
    assert!(adopted["profile"].is_null(), "{adopted}");
    let old = fixture.manager().load("foreign").unwrap();
    fixture
        .manager()
        .bind_profile("foreign", "fast", &old.token)
        .unwrap();
    let record = fixture.manager().load("foreign").unwrap();
    kill(&fixture, &record);
    let revived = fixture
        .manager()
        .revive("foreign", false, Some(&record.token), TIMEOUT)
        .unwrap();
    assert_eq!(revived["revived"], true, "{revived}");
    let new = fixture.manager().load("foreign").unwrap();
    assert_eq!(new.profile.as_deref(), Some("fast"));
    assert!(
        new.arguments.contains(&"--profile-arg".to_owned()),
        "{new:?}"
    );
}

#[test]
fn harness_switch_plan_keeps_identity() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[
            ("muse-fast", "muse", &["--yolo"]),
            ("codex-fast", "codex", &["--yolo"]),
        ],
    );
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: strings(&["--dangerously-skip-permissions"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let before = fixture.manager().load("worker").unwrap();
    let plan = fixture
        .manager()
        .harness_switch_plan("worker", "muse-fast", &before.token)
        .unwrap();
    assert_eq!(plan["pane_id"], json!(before.pane_id));
    assert_eq!(plan["to"]["harness"], "muse");
    assert_eq!(fixture.manager().load("worker").unwrap(), before);
    assert_eq!(
        fixture
            .manager()
            .harness_switch_plan("worker", "codex-fast", &before.token)
            .unwrap()["to"]["harness"],
        "codex"
    );
    let error = fixture
        .manager()
        .harness_switch_plan("worker", "muse-fast", "wrong")
        .unwrap_err();
    assert!(error.to_string().contains("was replaced"), "{error}");
}

#[test]
fn harness_switch_applies_in_the_same_pane() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[("claude-fast", "claude", &["--dangerously-skip-permissions"])],
    );
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
    ));
    fixture
        .client
        .started
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .custom_alive
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .exit_to_shell
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let before = fixture.manager().load("worker").unwrap();
    let error = fixture
        .manager()
        .harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("does not already trust"),
        "{error}"
    );
    assert_eq!(fixture.manager().load("worker").unwrap(), before);
    let config = fixture.root.join("claude-config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join(".claude.json"),
        json!({"projects": {before.cwd.clone(): {"hasTrustDialogAccepted": true}}}).to_string(),
    )
    .unwrap();
    crate::subagents::revive::CLAUDE_CONFIG_ROOTS.with(|c| *c.borrow_mut() = Some(vec![config]));
    let result = fixture
        .manager()
        .harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    let after = fixture.manager().load("worker").unwrap();
    assert_eq!(after.harness, "claude", "{result}");
    assert_eq!(after.pane_id, before.pane_id);
    assert_eq!(after.tab_id, before.tab_id);
    assert_ne!(after.token, before.token);
    assert!(
        after.former_tokens().contains(&before.token),
        "{:?}",
        after.extra
    );
    // Owner 358: the switched conversation is fresh, so the generic
    // revive path taught it before the switch notice, exactly once.
    let runs = fixture.client.runs.lock().unwrap().clone();
    let taught: Vec<_> = runs
        .iter()
        .filter(|text| text.contains("Run agentctl orientation to read this again."))
        .collect();
    assert_eq!(taught.len(), 1, "{runs:?}");
    assert_eq!(
        taught[0],
        &crate::orientation::render(
            Some("worker"),
            None,
            &crate::orientation::default_markers(),
            false,
        )
    );
    // The notice must exist and sit behind the teaching. An if-let
    // here passed for a notice that never typed at all, which is the
    // very failure the barrier exists to prevent.
    let notice = runs
        .iter()
        .position(|text| text.contains("[agentctl harness switch]"))
        .unwrap_or_else(|| panic!("no switch notice typed: {runs:?}"));
    let orientation = runs
        .iter()
        .position(|text| text.contains("Run agentctl orientation"))
        .unwrap();
    assert!(orientation < notice, "{runs:?}");
}

#[test]
fn harness_switch_refuses_busy_and_draft_without_a_journal_and_locks_the_exit() {
    let fixture = Fixture::new();
    write_profiles(&fixture, &[("muse-fast", "muse", &["--yolo"])]);
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: strings(&["--yolo"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    fixture
        .client
        .started
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .exit_to_shell
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let before = fixture.manager().load("worker").unwrap();
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", before.token));
    let switch = |fixture: &Fixture| {
        fixture.manager().harness_switch(
            "worker",
            "muse-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
    };
    // Codex restores an interrupted queue into its composer, so a draft
    // there is real input `/exit` would be glued onto.
    *fixture.client.screen.lock().unwrap() = Some(
        "\u{2022} done\n\n\u{bb} half-typed operator note\n\n  model \u{b7} /work\n".to_owned(),
    );
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let error = switch(&fixture).unwrap_err();
    assert!(error.to_string().contains("not idle"), "{error}");
    assert!(!journal.exists(), "busy refusal left {journal:?}");
    *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
    let error = switch(&fixture).unwrap_err();
    assert!(error.to_string().contains("composer draft"), "{error}");
    assert!(
        !error.to_string().contains("half-typed"),
        "draft quoted: {error}"
    );
    assert!(!journal.exists(), "draft refusal left {journal:?}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "a refusal typed /exit"
    );
    assert_eq!(fixture.manager().load("worker").unwrap(), before);
    // The lifecycle lock, which every managed send holds while typing,
    // is held when `/exit` goes into the pane.
    let locked = Arc::new(std::sync::Mutex::new(None));
    let probe = Arc::clone(&locked);
    let lock_path = fixture.root.join("registry/locks/worker.lock");
    *fixture.client.on_run.lock().unwrap() = Some(Box::new(move |text: &str| {
        if text == "/exit" {
            let file = agent::open_private_lock(&lock_path, "test lifecycle lock").unwrap();
            *probe.lock().unwrap() = Some(FileExt::try_lock_exclusive(&file).is_err());
        }
    }));
    *fixture.client.screen.lock().unwrap() = Some(
        "\u{2022} done\n\n\u{bb} Ask Codex to do anything\n\n  model \u{b7} /work\n".to_owned(),
    );
    let rule = "\u{2500}".repeat(40);
    *fixture.client.screen_after_run.lock().unwrap() = Some(format!(
        "fresh\n{rule}\n\u{276f}\n{rule}\nmodel-a-preview \u{b7} xhigh \u{b7} /work \u{b7} YOLO\n"
    ));
    let result = switch(&fixture).unwrap();
    assert_eq!(*locked.lock().unwrap(), Some(true), "exit was unlocked");
    let after = fixture.manager().load("worker").unwrap();
    assert_eq!(after.harness, "muse", "{result}");
    assert_eq!(after.pane_id, before.pane_id);
}

fn switch_to_capture_slot(
    target: &str,
    mode: &str,
    paused: bool,
) -> (Fixture, AgentRecord, Value, AgentRecord) {
    switch_to_capture_in(target, mode, paused, false)
}

fn switch_to_capture_in(
    target: &str,
    mode: &str,
    paused: bool,
    slotted: bool,
) -> (Fixture, AgentRecord, Value, AgentRecord) {
    let fixture = Fixture::new();
    let profile = format!("{target}-fast");
    write_profiles(
        &fixture,
        &[(
            profile.as_str(),
            target,
            if target == "codex" {
                &["--yolo"]
            } else {
                &["--dangerously-skip-permissions"]
            },
        )],
    );
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let rule = "\u{2500}".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old\n{rule}\n\u{276f}\n{rule}\nmodel-a-preview \u{b7} xhigh \u{b7} /work \u{b7} YOLO\n"
    ));
    for flag in [
        &fixture.client.started,
        &fixture.client.custom_alive,
        &fixture.client.exit_to_shell,
    ] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let ids = [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
    ];
    let held = |count: usize| -> Vec<PathBuf> {
        ids[..count]
            .iter()
            .map(|id| {
                if target == "codex" {
                    let dir = fixture.root.join("sessions/2026/12/15");
                    fs::create_dir_all(&dir).unwrap();
                    let path = dir.join(format!("rollout-2026-12-15T00-00-00-{id}.jsonl"));
                    fs::write(
                        &path,
                        format!(
                            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{}\"}}}}\n",
                            fixture.root.display()
                        ),
                    )
                    .unwrap();
                    path
                } else {
                    let dir = fixture.root.join("antigravity-cli/conversations");
                    fs::create_dir_all(&dir).unwrap();
                    let path = dir.join(format!("{id}.db"));
                    fs::write(&path, "").unwrap();
                    path
                }
            })
            .collect()
    };
    match mode {
        "reported" => {}
        "held" | "duplicate" | "absent" | "late" | "late-peer" => {
            fixture
                .client
                .report_session
                .store(false, std::sync::atomic::Ordering::Relaxed);
            crate::subagents::revive::pretend_held_files(Some(held(match mode {
                "held" => 1,
                "duplicate" => 2,
                _ => 0,
            })));
            if mode.starts_with("late") {
                // Codex writes its rollout only once a turn runs: the
                // held set is empty through launch and gains it when
                // the handoff prompt goes in.
                let late = held(1);
                *fixture.client.on_run.lock().unwrap() = Some(Box::new(move |text: &str| {
                    if text.contains("[agentctl harness switch]") {
                        crate::subagents::revive::pretend_held_files(Some(late.clone()));
                    }
                }));
                if mode == "late-peer" {
                    fixture
                        .manager()
                        .start(
                            "peer",
                            &fixture.root,
                            StartOptions {
                                harness: "muse".to_owned(),
                                ..StartOptions::default()
                            },
                        )
                        .unwrap();
                    let mut peer = fixture.manager().load("peer").unwrap();
                    peer.harness = target.to_owned();
                    peer.adapter = "herdr".to_owned();
                    peer.nested = None;
                    peer.harness_identity = peer.custom_process_identity.take();
                    peer.launch_spec = None;
                    peer.resume = None;
                    peer.session_agent = None;
                    peer.session_value = None;
                    peer.goal_session_id = None;
                    peer.native_session = Some(NativeSession::new(
                        target,
                        "11111111-1111-4111-8111-111111111111",
                        "observed",
                    ));
                    fixture.manager().save(&peer).unwrap();
                }
            }
        }
        _ => unreachable!(),
    }
    if paused {
        let mut record = fixture.manager().load("worker").unwrap();
        record.paused = true;
        fixture.manager().save(&record).unwrap();
    }
    let mut manager = fixture.manager();
    if slotted {
        // The revive fixture's shape: the lane already holds its
        // slot, and a fake at the team folder's `bin/wrkslots`
        // answers shell-command, status and transfer-owner while
        // logging every call, so the test can prove the rebinds ran
        // rather than only that nothing complained.
        let mut record = fixture.manager().load("worker").unwrap();
        record.slot = Some("existing_slot".to_owned());
        record.slot_project = Some(fixture.root.to_string_lossy().into_owned());
        record.slot_isolation = Some("userns".to_owned());
        if let Some(spec) = record.launch_spec.as_mut() {
            spec["slot"] = json!("existing_slot");
            spec["slot_isolation"] = json!("userns");
            spec["slot_project"] = json!(fixture.root.to_string_lossy());
        }
        fixture.manager().save(&record).unwrap();
        let bin_directory = fixture.root.join("bin");
        fs::create_dir_all(&bin_directory).unwrap();
        let bin = bin_directory.join("wrkslots");
        let status = json!({"active": [{
            "slot": "existing_slot", "generation": 3, "agent": "worker",
            "owner": {"pid": 4242}, "owner_state": "live",
        }]})
        .to_string();
        let shell = json!({
            "command": "exec preserved-owner-policy",
            "slot_path": fixture.root, "cwd": fixture.root, "isolation": "userns",
        })
        .to_string();
        fs::write(
            &bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in\n\
                 *transfer-owner*) echo transferred ;;\n\
                 *status*) printf '%s\\n' '{}' ;;\n\
                 *) printf '%s\\n' '{}' ;;\nesac\n",
                fixture.root.join("wrkslots-calls").display(),
                status,
                shell,
            ),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        manager.revive_wrkslots_executable = Some(bin);
    }
    let before = fixture.manager().load("worker").unwrap();
    let result = manager.harness_switch(
        "worker",
        &profile,
        &before.token,
        false,
        Duration::from_secs(30),
        Duration::from_secs(30),
        true,
        false,
    );
    crate::subagents::revive::pretend_held_files(None);
    let result = result.unwrap_or_else(|error| panic!("{target}/{mode}: {error}"));
    let after = fixture.manager().load("worker").unwrap();
    (fixture, before, result, after)
}

fn switch_to_capture(target: &str, mode: &str) -> (Fixture, AgentRecord, Value, AgentRecord) {
    switch_to_capture_slot(target, mode, false)
}

#[test]
fn a_slotted_switch_finishes_its_rebinds_and_its_journal() {
    // Both rebinds this switch owes would otherwise stop it. The
    // revive's finish holds the ranked lifecycle lock, which isn't
    // reentrant, so the public rebind command waited on itself
    // there; the handoff's rebind runs beside the switch's own
    // journal, which the public command refuses as a pin. A clean
    // result alone wouldn't prove either ran, so the fake's call
    // log has to show the transfers.
    let (fixture, _before, result, after) = switch_to_capture_in("codex", "reported", false, true);
    assert_eq!(after.harness, "codex", "{result}");
    assert_eq!(after.slot.as_deref(), Some("existing_slot"));
    assert_eq!(result["notes"], json!([]), "{result}");
    let restarts = fixture.root.join("registry/.restarts");
    assert!(
        !restarts.exists() || fs::read_dir(&restarts).unwrap().next().is_none(),
        "a switch journal still stands after a clean handoff"
    );
    let calls = fs::read_to_string(fixture.root.join("wrkslots-calls")).unwrap();
    assert!(
        calls
            .lines()
            .filter(|line| line.contains("transfer-owner"))
            .count()
            >= 2,
        "the revive and handoff rebinds didn't both transfer the slot: {calls}"
    );
}

fn assert_switch_capture(target: &str) {
    for mode in ["reported", "held", "duplicate", "absent"] {
        let (fixture, before, result, after) = switch_to_capture(target, mode);
        assert_eq!(after.harness, target, "{mode}: {result}");
        assert_eq!(after.pane_id, before.pane_id, "{mode}");
        // The revive finished under the switch's own journal, and
        // its debt amended beside exactly that journal rather than
        // standing as though a stranger pinned the lane. Left
        // standing, it outranked every later revive plan.
        assert!(
            result.get("revive_debt_standing").is_none(),
            "{target}/{mode}: {result}"
        );
        let marker = result["harness_switch"]["session"].as_str().unwrap();
        let selectors = [
            after.resume.as_deref(),
            after.native_session.as_ref().map(|n| n.value.as_str()),
            after.session_value.as_deref(),
            after.goal_session_id.as_deref(),
            after
                .launch_spec
                .as_ref()
                .and_then(|spec| spec["native_session"]["value"].as_str()),
        ];
        assert!(
            selectors.iter().all(|value| *value != Some(marker)),
            "{target}/{mode}: marker {marker} in {selectors:?}"
        );
        match mode {
            "reported" | "held" => {
                let native = after.native_session.as_ref().expect("captured session");
                assert_eq!(native.agent, target, "{mode}");
                assert_eq!(native.source, "observed", "{mode}");
                if mode == "held" {
                    assert_eq!(native.value, "11111111-1111-4111-8111-111111111111");
                }
            }
            "duplicate" => {
                assert!(after.native_session.is_none(), "{after:?}");
                assert_eq!(
                    after.extra["native_session_unknown"]["candidates"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );
            }
            _ => {
                assert!(after.native_session.is_none(), "{after:?}");
                assert!(after.resume.is_none());
                // The next revive of a sessionless record, pinned down
                // rather than guessed from a light read.
                fixture
                    .client
                    .dead_panes
                    .lock()
                    .unwrap()
                    .insert(after.pane_id.clone().unwrap());
                fixture
                    .client
                    .started
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                fixture
                    .client
                    .custom_alive
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                let plan = fixture
                    .manager()
                    .revive("worker", true, Some(&after.token), TIMEOUT)
                    .unwrap();
                assert!(
                    result["warnings"].to_string().contains("bind-session"),
                    "{target}: {result}"
                );
                assert_eq!(plan["action"], "blocked", "{target}: {plan}");
                assert!(
                    plan["reason"]
                        .as_str()
                        .unwrap()
                        .contains("no native conversation"),
                    "{target}: {plan}"
                );
            }
        }
    }
}

#[test]
fn harness_switch_captures_codex_target_sessions() {
    assert_switch_capture("codex");
}

#[test]
fn harness_switch_captures_agy_target_sessions() {
    assert_switch_capture("agy");
}

#[test]
fn harness_switch_handoff_journal_is_reachable_by_the_live_token() {
    // A paused record refuses the handoff send, so the switch finishes
    // the harness and owes the notice. The journal must move under the
    // live record's token, or no rerun can find it.
    let (fixture, before, result, after) = switch_to_capture_slot("codex", "reported", true);
    let notes = result["notes"].to_string();
    assert!(notes.contains("handoff notice not queued"), "{result}");
    assert!(notes.contains("--expected-token"), "{result}");
    assert!(after.extra.contains_key("harness_switch"));
    let restarts = fixture.root.join("registry/.restarts");
    assert!(!restarts.join(format!("{}.json", before.token)).exists());
    let journal = restarts.join(format!("{}.json", after.token));
    assert!(journal.exists(), "no journal under the live token");
    // The operator's explicit resume is what ends human input
    // ownership, and it's allowed beside a handoff journal alone:
    // a guarded resume would leave the rerun unable to queue the
    // notice and the operator unable to unpause the lane, while
    // pausing again still refuses beside the standing journal.
    let refused = fixture
        .manager()
        .pause("worker", true)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("pending restart journal"), "{refused}");
    assert_eq!(
        fixture.manager().pause("worker", false).unwrap()["paused"],
        false
    );
    // The owed work goes away, and the named rerun finishes cleanly
    // without reviving the live harness again.
    let result = fixture
        .manager()
        .harness_switch(
            "worker",
            "codex-fast",
            &after.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    assert_eq!(
        result["action"], "harness-switch-handoff-retried",
        "{result}"
    );
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists());
    let done = fixture.manager().load("worker").unwrap();
    assert!(!done.extra.contains_key("harness_switch"));
    assert_eq!(done.token, after.token);
    assert_eq!(done.pane_id, before.pane_id);
}

#[test]
fn harness_switch_late_rollout_captures_only_when_unbound() {
    let (_, _, _, after) = switch_to_capture("codex", "late");
    assert_eq!(
        after.native_session.as_ref().map(|n| n.value.as_str()),
        Some("11111111-1111-4111-8111-111111111111"),
        "the post-handoff retry didn't capture the late rollout"
    );
    let (_, _, result, after) = switch_to_capture("codex", "late-peer");
    assert!(
        after.native_session.is_none(),
        "a peer's session was bound: {after:?}"
    );
    assert!(
        after.extra["native_session_unknown"]["reason"]
            .as_str()
            .unwrap()
            .contains("already bound"),
        "{after:?}"
    );
    assert!(result["warnings"].to_string().contains("bind-session"));
}

/// A finished Muse lane in the fake, idle on screen and ready to exit.
fn finished_muse(name: &str) -> Fixture {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: strings(&["--approval-mode", "never"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let rule = "\u{2500}".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old work\n{rule}\n\u{276f}\n{rule}\nmodel-a-preview \u{b7} xhigh \u{b7} /work \u{b7} YOLO\n"
    ));
    for flag in [
        &fixture.client.started,
        &fixture.client.custom_alive,
        &fixture.client.exit_to_shell,
    ] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fixture
}

fn replace_options(brief: &str) -> ReplaceOptions {
    ReplaceOptions {
        brief: brief.to_owned(),
        sender_header: "[from coordinator via agentctl \u{b7} reply: agentctl send coordinator]"
            .to_owned(),
        handoff: None,
        profile: None,
        model: None,
        effort: None,
        purpose: None,
        pending: ReplacePending::Refuse,
        when_idle: false,
        force: false,
        wait_idle: Duration::from_secs(30),
        startup_timeout: Duration::from_secs(30),
        stop_background_tasks: true,
        discard_queued_input: false,
        keep_bindings: false,
        new_name: None,
        bindings: RenameBindings::Refuse,
        brief_inspected: false,
        keep_checkout: false,
        task: None,
        bases: Vec::new(),
        branches: Vec::new(),
        expected_token: None,
        message_id: None,
    }
}

/// Every prompt in the lane's queue, whatever phase it reached. The fake
/// can't prove Muse read-back, so a carried brief lands quarantined as
/// possibly submitted; its document is still the exact text that was typed.
fn typed(fixture: &Fixture) -> Vec<String> {
    let mut texts = fixture.client.runs.lock().unwrap().clone();
    fn walk(path: &Path, texts: &mut Vec<String>) {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.filter_map(|e| e.ok()) {
                if entry.path().is_dir() {
                    walk(&entry.path(), texts);
                } else if let Ok(text) = fs::read_to_string(entry.path()) {
                    if let Ok(doc) = serde_json::from_str::<Value>(&text) {
                        if let Some(prompt) = doc["text"].as_str().or(doc["prompt"].as_str()) {
                            texts.push(prompt.to_owned());
                        }
                    }
                }
            }
        }
    }
    walk(&fixture.root.join("registry/agents"), &mut texts);
    texts
}

#[test]
fn replace_gives_a_finished_lane_a_fresh_session_and_the_brief_first() {
    let fixture = finished_muse("mu-worker");
    let mut before = fixture.manager().load("mu-worker").unwrap();
    before.goal = Some("the old goal".to_owned());
    before.set_purpose(Some("the old task"));
    fixture.manager().save(&before).unwrap();
    let before = fixture.manager().load("mu-worker").unwrap();
    let result = fixture
        .manager()
        .replace(
            "mu-worker",
            &replace_options("Fix the parser\n\nDetails follow."),
        )
        .unwrap();
    let after = fixture.manager().load("mu-worker").unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert_eq!(after.pane_id, before.pane_id);
    assert_eq!(after.tab_id, before.tab_id);
    assert_ne!(after.token, before.token);
    assert!(
        after.former_tokens().is_empty(),
        "bindings should not follow a new task"
    );
    assert_eq!(after.harness, "muse");
    assert!(after.goal.is_none(), "the old goal leaked: {after:?}");
    assert_eq!(after.purpose(), Some("Fix the parser".to_owned()));
    assert_eq!(result["replace"]["same_pane"], true);
    let prompts = typed(&fixture);
    let brief = prompts
        .iter()
        .find(|text| text.contains("Fix the parser"))
        .unwrap_or_else(|| panic!("brief never queued: {prompts:?}"));
    assert!(
        brief.starts_with("[from coordinator via agentctl"),
        "{brief}"
    );
    assert!(brief.contains("[agentctl replace]"), "{brief}");
    assert!(brief.contains("## Your task"), "{brief}");
    // The old generation stays archived, with its goal still on it.
    let archives: Vec<_> = fs::read_dir(fixture.root.join("registry/archive"))
        .map(|entries| entries.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();
    assert!(!archives.is_empty(), "nothing archived");
}

#[test]
fn replace_refuses_a_working_lane_unless_forced() {
    let fixture = finished_muse("mu-worker");
    let rule = "\u{2500}".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "Working\u{2026} (3m 12s \u{b7} esc to interrupt)\n{rule}\n\u{276f}\n{rule}\nmodel-a-preview \u{b7} xhigh\n"
    ));
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let before = fixture.manager().load("mu-worker").unwrap();
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("isn't idle"), "{error}");
    assert!(error.contains("--force"), "{error}");
    assert_eq!(
        fixture.manager().load("mu-worker").unwrap().token,
        before.token,
        "a refused replace changed the record"
    );
    assert!(
        !fixture
            .root
            .join(format!("registry/.restarts/{}.json", before.token))
            .exists(),
        "a refused replace left a journal"
    );
}

#[test]
fn replace_keeps_prompts_queued_for_the_old_task_out_of_the_new_one() {
    let fixture = finished_muse("mu-worker");
    fixture
        .manager()
        .queue_identified(
            "mu-worker",
            "also fix the old thing",
            None,
            None,
            Some("old-1"),
        )
        .unwrap();
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("old-1"), "{error}");
    assert!(error.contains("--cancel-pending"), "{error}");
    let mut options = replace_options("New work");
    options.pending = ReplacePending::Cancel;
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(
        result["replace"]["pending_cancelled"][0]["message_id"], "old-1",
        "{result}"
    );
    assert!(
        !result["queued_carried"].to_string().contains("old-1"),
        "a prompt for the old task was carried to the new context: {result}"
    );
    assert_eq!(
        result["queued_carried"].as_array().unwrap().len(),
        1,
        "only the brief should carry: {result}"
    );
}

#[test]
fn replace_carries_a_handoff_only_when_the_caller_has_one() {
    let fixture = finished_muse("mu-worker");
    let mut options = replace_options("Continue the parser");
    options.handoff = Some("The lexer is done; the printer isn't.".to_owned());
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["replace"]["handoff"], true, "{result}");
    let brief = typed(&fixture)
        .into_iter()
        .find(|text| text.contains("Continue the parser"))
        .expect("brief typed");
    assert!(
        brief.contains("## Handoff from the previous session"),
        "{brief}"
    );
    assert!(
        brief.find("The lexer is done").unwrap() < brief.find("## Your task").unwrap(),
        "{brief}"
    );
}

#[test]
fn replace_fences_bare_revive_and_restart_behind_its_journal() {
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    agent::atomic_json(
        &restarts.join(format!("{}.json", record.token)),
        &json!({
            "schema": "agentctl-restart/v1", "name": "mu-worker",
            "token": record.token, "phase": "exited",
            "harness_switch": {"from": "muse", "harness": "muse",
                               "profile": null, "session": "fresh"},
            "replace": {"brief": "b", "digest": "d", "message_id": "replace-1"},
        }),
    )
    .unwrap();
    let error = fixture
        .manager()
        .revive("mu-worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted replace"), "{error}");
    let error = fixture
        .manager()
        .restart("mu-worker", false, TIMEOUT, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted replace"), "{error}");
    // A rerun with a different brief refuses rather than briefing the
    // session the caller isn't thinking about.
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("Other work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("different brief"), "{error}");
}

#[test]
fn replace_plan_names_the_prefix_a_harness_change_would_strand() {
    let fixture = finished_muse("mu-worker");
    write_profiles(
        &fixture,
        &[("claude-fast", "claude", &["--dangerously-skip-permissions"])],
    );
    let mut options = replace_options("New work");
    options.profile = Some("claude-fast".to_owned());
    let plan = fixture
        .manager()
        .replace_plan("mu-worker", &options)
        .unwrap();
    assert_eq!(plan["to"]["harness"], "claude", "{plan}");
    assert!(plan["warnings"].to_string().contains("prefix"), "{plan}");
    assert_eq!(plan["dry_run"], true);
}

#[test]
fn replace_force_interrupts_a_working_lane_and_records_it() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "cx-worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: strings(&["--yolo"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    for flag in [&fixture.client.started, &fixture.client.exit_to_shell] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    *fixture.client.screen.lock().unwrap() =
        Some("$ sleep 3600\nsome shell output\nesc to interrupt\n".to_owned());
    *fixture.client.screen_after_escape.lock().unwrap() = Some(
        "\u{2022} done\n\n\u{bb} Ask Codex to do anything\n\n  model \u{b7} /work\n".to_owned(),
    );
    let mut options = replace_options("New work");
    options.force = true;
    let result = fixture.manager().replace("cx-worker", &options).unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|mut e| e.next().is_none())
            .unwrap_or(true),
        "a clean replace left its journal standing: {result}"
    );
    assert!(
        result["replace"]["forced"].is_object(),
        "the interrupt wasn't recorded: {result}"
    );
    assert!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "Escape"),
        "no Escape was sent"
    );
}

#[test]
fn replace_matches_deleting_and_starting_new() {
    // The equivalence table, checked against a real stop and start rather
    // than against replace's own idea of itself (#3137).
    let replaced = finished_muse("mu-worker");
    let mut before = replaced.manager().load("mu-worker").unwrap();
    before.goal = Some("the old goal".to_owned());
    before.set_purpose(Some("the old task"));
    replaced.manager().save(&before).unwrap();
    replaced
        .manager()
        .replace("mu-worker", &replace_options("Fix the parser"))
        .unwrap();
    let after = replaced.manager().load("mu-worker").unwrap();

    let fresh = finished_muse("mu-worker");
    let mut before = fresh.manager().load("mu-worker").unwrap();
    before.goal = Some("the old goal".to_owned());
    before.set_purpose(Some("the old task"));
    fresh.manager().save(&before).unwrap();
    fresh.manager().stop("mu-worker").unwrap();
    fresh
        .manager()
        .start(
            "mu-worker",
            &fresh.root,
            StartOptions {
                harness: "muse".to_owned(),
                harness_args: strings(&["--approval-mode", "never"]),
                purpose: Some("Fix the parser".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let started = fresh.manager().load("mu-worker").unwrap();

    for (label, a, b) in [
        ("harness", json!(after.harness), json!(started.harness)),
        ("goal", json!(after.goal), json!(started.goal)),
        ("purpose", json!(after.purpose()), json!(started.purpose())),
        (
            "former tokens",
            json!(after.former_tokens()),
            json!(started.former_tokens()),
        ),
        ("profile", json!(after.profile), json!(started.profile)),
        (
            "lifecycle",
            json!(after.lifecycle),
            json!(started.lifecycle),
        ),
    ] {
        assert_eq!(a, b, "{label} differs from delete-and-new");
    }
    // The named deviation: replace keeps the seat the owner was watching.
    assert_eq!(after.pane_id, Some("owned".to_owned()));
}

#[test]
fn rename_moves_a_muse_pane_by_its_tab_label() {
    let fixture = finished_muse("mu-worker");
    let before = fixture.manager().load("mu-worker").unwrap();
    assert_eq!(before.adapter, "herdr-pane");
    let result = fixture.manager().rename("mu-worker", "mu-parser").unwrap();
    let after = fixture.manager().load("mu-parser").unwrap();
    assert_eq!(after.token, before.token, "{result}");
    assert_eq!(after.pane_id, before.pane_id);
    assert_eq!(after.tab_id, before.tab_id);
    assert!(fixture.manager().load("mu-worker").is_err());
    assert_eq!(after.name_history.len(), 1);
    assert_eq!(after.name_history[0].name, "mu-worker");
}

#[test]
fn replace_renames_the_lane_for_its_new_task() {
    let fixture = finished_muse("mu-worker");
    let mut options = replace_options("Fix the parser");
    options.new_name = Some("mu-parser".to_owned());
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["name"], "mu-parser", "{result}");
    assert!(fixture.manager().load("mu-worker").is_err());
    let after = fixture.manager().load("mu-parser").unwrap();
    assert_eq!(after.purpose(), Some("Fix the parser".to_owned()));
    assert!(after.former_tokens().is_empty());
    // Owner 358: one orientation, inside the journalled first prompt
    // and under the new name the lane hasn't taken yet when it's
    // composed. The generic revive path sent no second one.
    let prompts = typed(&fixture);
    let taught: Vec<_> = prompts
        .iter()
        .filter(|text| text.contains("Run agentctl orientation to read this again."))
        .collect();
    assert_eq!(taught.len(), 1, "{prompts:?}");
    assert!(
        taught[0].starts_with("[from coordinator via agentctl"),
        "{}",
        taught[0]
    );
    assert!(
        taught[0].contains(&crate::orientation::render(
            Some("mu-parser"),
            None,
            &crate::orientation::default_markers(),
            false,
        )),
        "{}",
        taught[0]
    );
    assert!(taught[0].contains("## Your task"), "{}", taught[0]);
    // The rename ran under the replace's own journal, which
    // reserves both names, so it finished rather than owing the
    // rename on every rerun. What does stand is the brief alone:
    // the fake can't prove Muse read-back (see `typed`), so the
    // carried brief quarantined as possibly submitted and the
    // notes ask for an inspected rerun, which is the designed
    // remedy rather than a rename still owed.
    let notes = result["notes"].to_string();
    assert!(!notes.contains("rename to"), "{result}");
    assert!(notes.contains("--brief-inspected"), "{result}");
    assert!(result.get("revive_debt_standing").is_none(), "{result}");
    options.brief_inspected = true;
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["name"], "mu-parser", "{result}");
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(
        fixture.manager().load("mu-parser").unwrap().token,
        after.token,
        "the inspected rerun revived the lane again"
    );
    let restarts = fixture.root.join("registry/.restarts");
    assert!(
        !restarts.exists() || fs::read_dir(&restarts).unwrap().next().is_none(),
        "a replace journal still stands after a clean handoff"
    );
}

#[test]
fn a_replace_handoff_rerun_finishes_the_rename_it_owed() {
    // A chat binding the preflight couldn't see would refuse the
    // rename, so this stages the reachable version instead: the
    // new name's tab label is taken when the handoff first runs,
    // which owes the rename beside a live harness and a standing
    // journal. The rerun then has to rename under that same
    // journal. Calling the ordinary rename there refused both
    // names the journal reserves, so every rerun reported the
    // rename owed for ever.
    let fixture = finished_muse("mu-worker");
    let mut options = replace_options("Fix the parser");
    options.new_name = Some("mu-parser".to_owned());
    // No preflight reads tab labels, so a stray tab carrying the
    // new name is exactly the refusal only the handoff rename can
    // meet, and it meets it before its own journal exists.
    let workspace = fixture
        .manager()
        .load("mu-worker")
        .unwrap()
        .workspace_id
        .unwrap();
    fixture.client.extra_tabs.lock().unwrap().push((
        workspace,
        "stray-tab".to_owned(),
        "mu-parser".to_owned(),
    ));
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(
        result["notes"]
            .to_string()
            .contains("rename to mu-parser owed"),
        "{result}"
    );
    let live = fixture.manager().load("mu-worker").unwrap();
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", live.token));
    assert!(journal.exists(), "the handoff journal went with work owed");
    // The operator clears the label, inspects the pane the brief
    // notes named — the fake can't prove Muse read-back, so that
    // brief quarantined as possibly submitted — and reruns the
    // same replace.
    fixture.client.extra_tabs.lock().unwrap().clear();
    options.brief_inspected = true;
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert_eq!(result["name"], "mu-parser", "{result}");
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "the finished handoff kept its journal");
    let after = fixture.manager().load("mu-parser").unwrap();
    assert_eq!(after.token, live.token, "the rerun revived the lane again");
    assert!(fixture.manager().load("mu-worker").is_err());
}

#[test]
fn replace_refuses_a_typod_profile_before_cancelling_anything() {
    let fixture = finished_muse("mu-worker");
    fixture
        .manager()
        .queue_identified("mu-worker", "old work", None, None, Some("old-1"))
        .unwrap();
    let mut options = replace_options("New work");
    options.pending = ReplacePending::Cancel;
    options.profile = Some("nope".to_owned());
    assert!(fixture.manager().replace("mu-worker", &options).is_err());
    assert_eq!(
        fixture
            .manager()
            .pending_prompts("mu-worker")
            .unwrap()
            .len(),
        1,
        "a refused replace cancelled another sender's prompt"
    );
}

#[test]
fn replace_refuses_a_paused_lane_and_a_slotted_rename() {
    let fixture = finished_muse("mu-worker");
    let mut record = fixture.manager().load("mu-worker").unwrap();
    record.paused = true;
    fixture.manager().save(&record).unwrap();
    assert!(fixture
        .manager()
        .replace("mu-worker", &replace_options("New"))
        .is_err());
    record.paused = false;
    record.slot = Some("worker".to_owned());
    fixture.manager().save(&record).unwrap();
    let mut options = replace_options("New");
    options.new_name = Some("mu-parser".to_owned());
    let error = fixture
        .manager()
        .replace("mu-worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("slot"), "{error}");
}

#[test]
fn a_crashed_muse_rename_finishes_from_its_journal() {
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let directory = fixture.root.join("registry/.renames");
    agent::create_private_directory(&directory, "test renames", false, false).unwrap();
    agent::atomic_json(
        &directory.join(format!("{}.json", record.token)),
        &json!({
            "schema": "agentctl-rename/v1", "token": record.token,
            "old": "mu-worker", "new": "mu-parser", "adapter": "herdr-pane",
            "pane_id": record.pane_id, "tab_id": record.tab_id,
            "terminal_id": record.terminal_id, "workspace_id": record.workspace_id,
            "journal_id": "0123456789abcdef0123456789abcdef", "started_at": 1.0,
        }),
    )
    .unwrap();
    let result = fixture.manager().rename("mu-worker", "mu-parser").unwrap();
    assert_eq!(
        fixture.manager().load("mu-parser").unwrap().token,
        record.token,
        "{result}"
    );
}

#[test]
fn replace_force_exits_a_lane_whose_queued_input_escape_returned() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "cx-worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: strings(&["--yolo"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    for flag in [&fixture.client.started, &fixture.client.exit_to_shell] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    *fixture.client.screen.lock().unwrap() =
        Some("$ sleep 3600\nsome shell output\nesc to interrupt\n".to_owned());
    // Escape puts the queued input back in the composer as a draft.
    *fixture.client.screen_after_escape.lock().unwrap() =
        Some("\u{2022} done\n\n\u{bb} also fix the old thing\n\n  model \u{b7} /work\n".to_owned());
    let mut options = replace_options("New work");
    options.force = true;
    let result = fixture.manager().replace("cx-worker", &options).unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert!(
        fixture
            .client
            .keys_sent
            .lock()
            .unwrap()
            .iter()
            .any(|(_, key)| key == "ctrl+u"),
        "the returned draft wasn't cleared"
    );
}

#[test]
fn replace_recovers_a_crash_after_the_rename() {
    let fixture = finished_muse("mu-worker");
    let mut options = replace_options("Fix the parser");
    options.new_name = Some("mu-parser".to_owned());
    fixture.manager().replace("mu-worker", &options).unwrap();
    // Put the journal back as a crash after the rename would leave it.
    let record = fixture.manager().load("mu-parser").unwrap();
    let restarts = fixture.root.join("registry/.restarts");
    let _ = fs::remove_dir_all(&restarts);
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let digest = {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest("Fix the parser\0".as_bytes()))
    };
    // The brief a crash after the rename leaves is the composed
    // first prompt, already delivered to the fresh conversation.
    // A bare "b" beside an absent queue item used to read as clean
    // because the handoff rerun judged nothing at all.
    let brief = format!(
        "[from coordinator via agentctl]\n[agentctl replace] You are mu-parser.\n\n{}\n\n## Your task\n\nFix the parser",
        crate::orientation::render(
            Some("mu-parser"),
            None,
            &crate::orientation::default_markers(),
            false,
        )
    );
    let queue = fixture.manager().queue("mu-parser").unwrap();
    agent::create_private_directory(&queue.join("processed"), "test queue", true, false).unwrap();
    agent::atomic_json(
        &queue.join("processed/replace-1.json"),
        &json!({"id": "replace-1", "text": brief, "queued_at": 1.0,
                "delivery_order": {"kind": "barrier", "sequence": 0}}),
    )
    .unwrap();
    agent::atomic_json(
        &restarts.join("oldtoken.json"),
        &json!({
            "schema": "agentctl-restart/v1", "name": "mu-worker",
            "token": "oldtoken", "phase": "handoff", "session": "fresh",
            "harness_switch": {"from": "muse", "harness": "muse", "profile": null, "session": "fresh"},
            "replace": {"brief": brief, "digest": digest, "message_id": "replace-1",
                        "keep_bindings": false, "new_name": "mu-parser"},
            "old_record": serde_json::to_value(&record).unwrap(),
        }),
    )
    .unwrap();
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["name"], "mu-parser", "{result}");
    assert!(result["notes"].as_array().unwrap().is_empty(), "{result}");
}

#[test]
fn replace_force_never_clears_an_idle_lanes_draft() {
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "cx-worker",
            &fixture.root,
            StartOptions {
                harness: "codex".to_owned(),
                harness_args: strings(&["--yolo"]),
                ..StartOptions::default()
            },
        )
        .unwrap();
    for flag in [&fixture.client.started, &fixture.client.exit_to_shell] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    *fixture.client.screen.lock().unwrap() =
        Some("\u{2022} done\n\n\u{bb} a human typed this\n\n  model \u{b7} /work\n".to_owned());
    let mut options = replace_options("New work");
    options.force = true;
    let error = fixture
        .manager()
        .replace("cx-worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("draft"), "{error}");
    assert!(!fixture
        .client
        .keys_sent
        .lock()
        .unwrap()
        .iter()
        .any(|(_, k)| k == "ctrl+u"));
}

#[test]
fn replace_binding_policies_act_on_the_scanned_thread() {
    for (policy, active) in [(RenameBindings::End, false), (RenameBindings::Move, true)] {
        let fixture = finished_muse("mu-worker");
        let bridges = fixture.root.join("registry/bridges");
        fs::create_dir_all(&bridges).unwrap();
        let state_dir = bridges.join("bridge-1");
        let state = crate::chat_runtime::BridgeState::initialize(
            &state_dir,
            crate::chat_runtime::tests::config(),
        )
        .unwrap();
        let token = fixture.manager().load("mu-worker").unwrap().token;
        state
            .save_thread_bindings(&[crate::chat_runtime::bang::ThreadBinding {
                channel_id: "spaces/example".to_owned(),
                thread_id: "spaces/example/threads/t1".to_owned(),
                agent_name: "mu-worker".to_owned(),
                agent_token: token,
                root_message_id: "spaces/example/messages/t1".to_owned(),
                opened_at_millis: 1_000,
                state: "active".to_owned(),
                ended_reason: None,
                parent_notice_id: crate::chat_runtime::bang::parent_notice_id(
                    "spaces/example/threads/t1",
                ),
                parent_notified: false,
                replaced_by: None,
                replaced_notice_body: None,
                opened_by: Some("owner-bang".to_owned()),
                pending_notice: None,
                ended_at_millis: None,
                superseded_by_thread_id: None,
            }])
            .unwrap();
        let mut options = replace_options("Fix the parser");
        options.new_name = Some("mu-parser".to_owned());
        // The default refuses before anything changes.
        assert!(fixture.manager().replace("mu-worker", &options).is_err());
        options.bindings = policy;
        let result = fixture.manager().replace("mu-worker", &options).unwrap();
        assert_eq!(result["name"], "mu-parser", "{result}");
        let bindings = crate::chat_runtime::BridgeState::inspect(&state_dir)
            .unwrap()
            .thread_bindings()
            .unwrap();
        assert_eq!(bindings[0].is_active(), active, "{bindings:?}");
        if active {
            assert_eq!(bindings[0].agent_name, "mu-parser");
        }
    }
}

/// The exact wrkslots argument lists a slotted replace may send, as the
/// wrkslots' real parsers accept them. The fake below
/// matches whole argument lists and refuses everything else, because a
/// fake that accepts any `status` is what let `status --json` through:
/// `status` takes the global `--wait-lock 30` before the subcommand and
/// `--format json` after it, `recycle` takes `--json`, and the two
/// spellings aren't interchangeable.
struct SlottedReplaceCalls {
    status: String,
    shell_command: String,
    preflight: String,
    /// The locked pass's recheck: the same preflight carrying the
    /// plan the pure pass cached, so its bases and branches stand
    /// pinned to what that plan judged.
    pinned_preflight: String,
    preflight_other_generation: String,
    recycle: String,
    recycle_other_generation: String,
    recover: String,
}

/// The pane shell the fake client reports, which recycle carries as
/// the five --allow-shell-* flags.
const PANE_SHELL_FLAGS: &str = "--allow-shell-pid 100 --allow-shell-start-ticks 8001 \
                 --allow-shell-boot-id aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee \
                 --allow-shell-executable-device 13 --allow-shell-executable-inode 17";

fn slotted_replace_calls(fixture: &Fixture) -> SlottedReplaceCalls {
    let root = fixture.root.display();
    let pid = std::process::id();
    let shell = PANE_SHELL_FLAGS;
    // The preflight takes the caller's ref; every later call pins the
    // commit that ref judged to, so a moving base can't change the
    // operation between the exit and the recycle.
    let recycle = |generation: i64, preflight: &str, base: &str| {
        format!(
            "--project-root {root} recycle slot-a --agent mu-worker \
             --to-agent mu-parser --task parser-fix --purpose fix-parser \
             --expected-generation {generation} --coordinator-authorized \
             --coordinator-pid {pid} --json{preflight} {shell} \
             --base product={base} \
             --branch product=mu-parser/parser-fix"
        )
    };
    let pinned = "1111111111111111111111111111111111111111";
    SlottedReplaceCalls {
        status: format!("--project-root {root} --wait-lock 30 status --slot slot-a --format json"),
        shell_command: format!(
            "--project-root {root} shell-command slot-a --isolation cgroup --format json"
        ),
        preflight: recycle(1, " --preflight", "refs/remotes/origin/main"),
        pinned_preflight: recycle(1, " --preflight", pinned),
        preflight_other_generation: recycle(2, " --preflight", pinned),
        recycle: recycle(1, "", pinned),
        recycle_other_generation: recycle(2, "", pinned),
        recover: format!(
            "--project-root {root} recover --coordinator-pid {pid} \
             --coordinator-authorized --slot slot-a"
        ),
    }
}

fn slotted_replace_options() -> ReplaceOptions {
    let mut options = replace_options("Fix the parser");
    options.new_name = Some("mu-parser".to_owned());
    options.task = Some("parser-fix".to_owned());
    // One word, so the fake's whole-argument-list match stays exact.
    options.purpose = Some("fix-parser".to_owned());
    options.bases = vec!["product=refs/remotes/origin/main".to_owned()];
    options.branches = vec!["product=mu-parser/parser-fix".to_owned()];
    options
}

fn slot_the_lane(fixture: &Fixture) {
    let mut record = fixture.manager().load("mu-worker").unwrap();
    record.slot = Some("slot-a".to_owned());
    record.slot_project = Some(fixture.root.to_string_lossy().into_owned());
    if let Some(spec) = record.launch_spec.as_mut() {
        spec["slot"] = json!("slot-a");
        record.slot_isolation = Some("cgroup".to_owned());
        spec["slot_isolation"] = json!("cgroup");
        spec["slot_project"] = json!(fixture.root.to_string_lossy());
    }
    fixture.manager().save(&record).unwrap();
}

/// A wrkslots that accepts only the exact calls above and keeps the
/// slot's state in marker files beside its log. The preflight marks
/// nothing, as the real one writes no archive, journal, branch or row,
/// so the real recycle still has the slot to recycle and a test can't
/// stay green on recognition alone. `transfer-owner` is the one call
/// whose owner pid the test doesn't choose, so the fake checks its
/// argument count and that the pid is numeric instead of matching one
/// number. Modes: `happy`, `dirty` (the preflight refuses),
/// `dirty-after-pure` (the lane dirties its slot after the pure pass
/// cached a clean plan), `crash`
/// (the real recycle dies leaving its journal), `active` (it dies
/// after ACTIVE landed, so the row looks finished beside the journal),
/// `finish` (somebody else's finish journal appears after the
/// preflight), `other` (other work recycles the slot for the same
/// agent and task on a different base), `stranger` (a stranger's
/// recycle stops before ACTIVE after the preflight, leaving its
/// journal beside the row at the starting generation), `unreadable`
/// (the recycle dies after ACTIVE and status can't read the journal
/// it left), `targetless` (it dies before ACTIVE and status couldn't
/// validate the journal's target) and `no-journals` (status carries
/// no `interrupted_journals` array at all). The journal reports carry
/// `recycle_target` exactly as wrkslots now spells it, null on the
/// finish and unreadable ones, and the pinned recycle's target records
/// the base commit as its `base_ref`, as the real journal does.
fn slotted_wrkslots(fixture: &Fixture, mode: &str) -> (PathBuf, PathBuf) {
    let bin = fixture.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = fixture.root.join("wrkslots.log");
    let script = bin.join("wrkslots");
    let calls = slotted_replace_calls(fixture);
    let root = fixture.root.display().to_string();
    let text = r#"#!/bin/sh
printf '%s\n' "$*" >> '__LOG__'
mode='__MODE__'
old='{"slot":"slot-a","agent":"mu-worker","task":"old","purpose":"the-old-task","slot_type":"agent","machine":"host","generation":1,"owner":{"pid":4242},"owner_state":"live","handoff":null,"checkouts":[{"name":"product","branch":"mu-worker/old","start_point":"0000000000000000000000000000000000000000","head":"0000000000000000000000000000000000000000","landed_ref":"refs/remotes/origin/main"}]}'
new='{"slot":"slot-a","agent":"mu-parser","task":"parser-fix","purpose":"fix-parser","slot_type":"agent","machine":"host","generation":2,"owner":null,"owner_state":"indeterminate","owner_binding":"unbound","handoff":null,"checkouts":[{"name":"product","branch":"mu-parser/parser-fix","start_point":"1111111111111111111111111111111111111111","head":"1111111111111111111111111111111111111111","landed_ref":"refs/remotes/origin/main"}]}'
other='{"slot":"slot-a","agent":"mu-parser","task":"parser-fix","purpose":"fix-parser","slot_type":"agent","machine":"host","generation":2,"owner":null,"owner_state":"indeterminate","owner_binding":"unbound","handoff":null,"checkouts":[{"name":"product","branch":"mu-parser/other","start_point":"2222222222222222222222222222222222222222","head":"2222222222222222222222222222222222222222","landed_ref":"refs/remotes/origin/main"}]}'
journal='{"journal":"FINISH.1.host.6.slot-a.journal","slot":"slot-a","kind":"recycle","schema":1,"actor_pid":4243,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":{"machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"new_agent":"mu-parser","task":"parser-fix","purpose":"fix-parser","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","new_branch":"mu-parser/parser-fix","base_ref":"1111111111111111111111111111111111111111","base_sha":"1111111111111111111111111111111111111111"}]},"reason":"actor PID 4243 is dead"}'
stranger='{"journal":"FINISH.1.host.6.slot-a.journal","slot":"slot-a","kind":"recycle","schema":1,"actor_pid":4245,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":{"machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"new_agent":"mu-parser","task":"parser-fix","purpose":"other-work","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","new_branch":"mu-parser/other","base_ref":"2222222222222222222222222222222222222222","base_sha":"2222222222222222222222222222222222222222"}]},"reason":"actor PID 4245 is dead"}'
targetless='{"journal":"FINISH.1.host.6.slot-a.journal","slot":"slot-a","kind":"recycle","schema":1,"actor_pid":4243,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":null,"reason":"actor PID 4243 is dead"}'
unreadable='{"journal":"ACTIVE.host.journal","slot":null,"kind":null,"schema":null,"actor_pid":null,"alive":null,"state":"interrupted","age_seconds":null,"recover_command":"wrkslots recover --coordinator-pid PID","recycle_target":null,"reason":"journal cannot be read: torn JSON"}'
finish='{"journal":"ACTIVE.host.journal","slot":"slot-a","kind":"finish","schema":1,"actor_pid":4244,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":null,"reason":"actor PID 4244 is dead"}'
case "$*" in
'__STATUS__')
  if [ -e '__LOG__.recycled' ]; then row=$new
  elif [ -e '__LOG__.other' ]; then row=$other
  else row=$old; fi
  if [ -e '__LOG__.stranger' ]; then journals="[$stranger]"
  elif [ -e '__LOG__.unreadable' ]; then journals="[$unreadable]"
  elif [ -e '__LOG__.targetless' ]; then journals="[$targetless]"
  elif [ -e '__LOG__.journal' ]; then journals="[$journal]"
  elif [ -e '__LOG__.finish' ]; then journals="[$finish]"
  else journals='[]'; fi
  if [ "$mode" = no-journals ]; then printf '{"active":[%s]}\n' "$row"
  else printf '{"active":[%s],"interrupted_journals":%s}\n' "$row" "$journals"; fi ;;
'__SHELL__')
  echo '{"command":"sh","slot_path":"__ROOT__","cwd":"__ROOT__","isolation":"cgroup"}' ;;
'__PREFLIGHT__'|'__PINNED_PREFLIGHT__')
  if [ -e '__LOG__.recycled' ] || [ -e '__LOG__.journal' ]; then
    echo 'preflight after the recycle' >&2; exit 2; fi
  if [ "$mode" = dirty ] || [ -e '__LOG__.dirty' ]; then
    echo '{"message":"checkout product has uncommitted changes; state: REFUSED -- nothing changed","refusal_class":"operator","remedy":"commit or discard them","retryable":true,"schema":1,"status":"refused"}'
    echo 'REFUSED: checkout product has uncommitted changes' >&2; exit 3; fi
  # The markers stand for other work landing after this check.
  if [ "$mode" = dirty-after-pure ]; then touch '__LOG__.dirty'; fi
  if [ "$mode" = other ]; then touch '__LOG__.other'; fi
  if [ "$mode" = finish ]; then touch '__LOG__.finish'; fi
  if [ "$mode" = stranger ]; then touch '__LOG__.stranger'; fi
  echo '{"schema":1,"status":"preflight","dry_run":true,"preflight":true,"skipped_checks":["owner-death","slot-use"],"slot":"slot-a","machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"agent":"mu-parser","generation":2,"task":"parser-fix","purpose":"fix-parser","owner_process":"unbound","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","branch":"mu-parser/parser-fix","base_ref":"refs/remotes/origin/main","base_sha":"1111111111111111111111111111111111111111"}]}' ;;
'__RECYCLE__')
  if [ -e '__LOG__.recycled' ]; then
    echo 'the slot was recycled twice' >&2; exit 2; fi
  if [ "$mode" = crash ] && [ ! -e '__LOG__.journal' ]; then
    touch '__LOG__.journal'; exit 86; fi
  if [ "$mode" = active ] && [ ! -e '__LOG__.journal' ]; then
    touch '__LOG__.journal' '__LOG__.recycled'; exit 86; fi
  if [ "$mode" = unreadable ] && [ ! -e '__LOG__.unreadable' ]; then
    touch '__LOG__.unreadable' '__LOG__.recycled'; exit 86; fi
  if [ "$mode" = targetless ] && [ ! -e '__LOG__.targetless' ]; then
    touch '__LOG__.targetless'; exit 86; fi
  touch '__LOG__.recycled'
  echo '{"schema":1,"status":"recycled","dry_run":false,"preflight":false,"slot":"slot-a","previous":{"agent":"mu-worker","generation":1,"task":"old"},"agent":"mu-parser","generation":2,"task":"parser-fix","owner_process":"unbound","checkouts":[{"name":"product","branch":"mu-parser/parser-fix","base_ref":"1111111111111111111111111111111111111111","base_sha":"1111111111111111111111111111111111111111"}]}' ;;
'__RECYCLE_OTHER__'|'__PREFLIGHT_OTHER__')
  # Prose naming a recycle journal, with no journal in the status
  # document: recovery must gate on the document, never on this text.
  echo '{"message":"ownership mismatch for slot slot-a: expected mu-parser, got mu-worker; no recycle journal stands","refusal_class":"owner","retryable":true,"schema":1,"status":"refused"}'
  echo 'REFUSED: ownership mismatch for slot slot-a' >&2; exit 3 ;;
'__RECOVER__')
  if [ ! -e '__LOG__.journal' ]; then
    echo "REFUSED: no interrupted mutation is recorded for slot 'slot-a'" >&2; exit 3; fi
  rm '__LOG__.journal'; touch '__LOG__.recycled'
  echo 'recovered recycle: slot=slot-a agent=mu-parser generation=2 owner=unbound' ;;
'--project-root __ROOT__ --wait-lock 30 transfer-owner slot-a --agent mu-parser --owner-pid '*' --expected-generation 2')
  if [ "$#" -ne 12 ]; then echo "unexpected argv: $*" >&2; exit 2; fi
  case "${10}" in ''|*[!0-9]*) echo "unexpected owner pid: $*" >&2; exit 2 ;; esac
  if [ ! -e '__LOG__.recycled' ]; then
    echo 'transfer-owner before the recycle' >&2; exit 3; fi
  echo "transferred slot=slot-a agent=mu-parser generation=2 owner_pid=${10} basis=dead previous=unbound" ;;
*)
  echo "fake wrkslots: unexpected argv: $*" >&2; exit 2 ;;
esac
"#;
    let text = text
        .replace("__LOG__", &log.display().to_string())
        .replace("__MODE__", mode)
        .replace("__STATUS__", &calls.status)
        .replace("__SHELL__", &calls.shell_command)
        .replace("__PINNED_PREFLIGHT__", &calls.pinned_preflight)
        .replace("__PREFLIGHT_OTHER__", &calls.preflight_other_generation)
        .replace("__PREFLIGHT__", &calls.preflight)
        .replace("__RECYCLE_OTHER__", &calls.recycle_other_generation)
        .replace("__RECYCLE__", &calls.recycle)
        .replace("__RECOVER__", &calls.recover)
        .replace("__ROOT__", &root);
    fs::write(&script, text).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    (script, log)
}

/// The default path's calls: no `--name`, no task, no base or branch
/// from the caller, so the task is the lane's own suffix and the
/// preflight takes no `--base`/`--branch` at all. Wrkslots then judges
/// its own defaults (the landed ref, and `agent/slot-g<next>` for the
/// branch, as `_recycle_admission` spells them), and the real run pins
/// exactly what the preflight judged.
fn same_name_replace_calls(fixture: &Fixture) -> SlottedReplaceCalls {
    let root = fixture.root.display();
    let pid = std::process::id();
    let shell = PANE_SHELL_FLAGS;
    let recycle = |preflight: &str, pinned: &str| {
        format!(
            "--project-root {root} recycle slot-a --agent mu-worker \
             --to-agent mu-worker --task worker --purpose fix-parser \
             --expected-generation 1 --coordinator-authorized \
             --coordinator-pid {pid} --json{preflight} {shell}{pinned}"
        )
    };
    SlottedReplaceCalls {
        status: format!("--project-root {root} --wait-lock 30 status --slot slot-a --format json"),
        shell_command: format!(
            "--project-root {root} shell-command slot-a --isolation cgroup --format json"
        ),
        preflight: recycle(" --preflight", ""),
        pinned_preflight: recycle(
            " --preflight",
            " --base product=1111111111111111111111111111111111111111 \
             --branch product=mu-worker/slot-a-g2",
        ),
        preflight_other_generation: String::new(),
        recycle: recycle(
            "",
            " --base product=1111111111111111111111111111111111111111 \
             --branch product=mu-worker/slot-a-g2",
        ),
        recycle_other_generation: String::new(),
        recover: format!(
            "--project-root {root} recover --coordinator-pid {pid} \
             --coordinator-authorized --slot slot-a"
        ),
    }
}

/// The same exact-argv fake for a lane that keeps its name. `happy`
/// recycles cleanly; `active` dies after ACTIVE landed, leaving the
/// unbound row under the same agent beside its own journal, which is
/// the shape recognition has to tell from a slot nobody touched.
fn same_name_wrkslots(fixture: &Fixture, mode: &str) -> (PathBuf, PathBuf) {
    let bin = fixture.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let log = fixture.root.join("wrkslots.log");
    let script = bin.join("wrkslots");
    let calls = same_name_replace_calls(fixture);
    let root = fixture.root.display().to_string();
    let text = r#"#!/bin/sh
printf '%s\n' "$*" >> '__LOG__'
mode='__MODE__'
old='{"slot":"slot-a","agent":"mu-worker","task":"old","purpose":"the-old-task","slot_type":"agent","machine":"host","generation":1,"owner":{"pid":4242},"owner_state":"live","handoff":null,"checkouts":[{"name":"product","branch":"mu-worker/old","start_point":"0000000000000000000000000000000000000000","head":"0000000000000000000000000000000000000000","landed_ref":"refs/remotes/origin/main"}]}'
new='{"slot":"slot-a","agent":"mu-worker","task":"worker","purpose":"fix-parser","slot_type":"agent","machine":"host","generation":2,"owner":null,"owner_state":"indeterminate","owner_binding":"unbound","handoff":null,"checkouts":[{"name":"product","branch":"mu-worker/slot-a-g2","start_point":"1111111111111111111111111111111111111111","head":"1111111111111111111111111111111111111111","landed_ref":"refs/remotes/origin/main"}]}'
journal='{"journal":"FINISH.1.host.6.slot-a.journal","slot":"slot-a","kind":"recycle","schema":1,"actor_pid":4243,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":{"machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"new_agent":"mu-worker","task":"worker","purpose":"fix-parser","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","new_branch":"mu-worker/slot-a-g2","base_ref":"1111111111111111111111111111111111111111","base_sha":"1111111111111111111111111111111111111111"}]},"reason":"actor PID 4243 is dead"}'
case "$*" in
'__STATUS__')
  if [ -e '__LOG__.recycled' ]; then row=$new; else row=$old; fi
  if [ -e '__LOG__.journal' ]; then journals="[$journal]"; else journals='[]'; fi
  printf '{"active":[%s],"interrupted_journals":%s}\n' "$row" "$journals" ;;
'__SHELL__')
  echo '{"command":"sh","slot_path":"__ROOT__","cwd":"__ROOT__","isolation":"cgroup"}' ;;
'__PREFLIGHT__'|'__PINNED_PREFLIGHT__')
  if [ -e '__LOG__.recycled' ] || [ -e '__LOG__.journal' ]; then
    echo 'preflight after the recycle' >&2; exit 2; fi
  echo '{"schema":1,"status":"preflight","dry_run":true,"preflight":true,"skipped_checks":["owner-death","slot-use"],"slot":"slot-a","machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"agent":"mu-worker","generation":2,"task":"worker","purpose":"fix-parser","owner_process":"unbound","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","branch":"mu-worker/slot-a-g2","base_ref":"refs/remotes/origin/main","base_sha":"1111111111111111111111111111111111111111"}]}' ;;
'__RECYCLE__')
  if [ -e '__LOG__.recycled' ]; then
    echo 'the slot was recycled twice' >&2; exit 2; fi
  if [ "$mode" = active ] && [ ! -e '__LOG__.journal' ]; then
    touch '__LOG__.journal' '__LOG__.recycled'; exit 86; fi
  touch '__LOG__.recycled'
  echo '{"schema":1,"status":"recycled","dry_run":false,"preflight":false,"slot":"slot-a","machine":"host","previous":{"agent":"mu-worker","generation":1,"task":"old"},"agent":"mu-worker","generation":2,"task":"worker","purpose":"fix-parser","owner_process":"unbound","checkouts":[{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","branch":"mu-worker/slot-a-g2","base_ref":"1111111111111111111111111111111111111111","base_sha":"1111111111111111111111111111111111111111"}]}' ;;
'__RECOVER__')
  if [ ! -e '__LOG__.journal' ]; then
    echo "REFUSED: no interrupted mutation is recorded for slot 'slot-a'" >&2; exit 3; fi
  rm '__LOG__.journal'; touch '__LOG__.recycled'
  echo 'recovered recycle: slot=slot-a agent=mu-worker generation=2 owner=unbound' ;;
'--project-root __ROOT__ --wait-lock 30 transfer-owner slot-a --agent mu-worker --owner-pid '*' --expected-generation 2')
  if [ "$#" -ne 12 ]; then echo "unexpected argv: $*" >&2; exit 2; fi
  case "${10}" in ''|*[!0-9]*) echo "unexpected owner pid: $*" >&2; exit 2 ;; esac
  if [ ! -e '__LOG__.recycled' ]; then
    echo 'transfer-owner before the recycle' >&2; exit 3; fi
  echo "transferred slot=slot-a agent=mu-worker generation=2 owner_pid=${10} basis=dead previous=unbound" ;;
*)
  echo "fake wrkslots: unexpected argv: $*" >&2; exit 2 ;;
esac
"#;
    let text = text
        .replace("__LOG__", &log.display().to_string())
        .replace("__MODE__", mode)
        .replace("__STATUS__", &calls.status)
        .replace("__SHELL__", &calls.shell_command)
        .replace("__PINNED_PREFLIGHT__", &calls.pinned_preflight)
        .replace("__PREFLIGHT__", &calls.preflight)
        .replace("__RECYCLE__", &calls.recycle)
        .replace("__RECOVER__", &calls.recover)
        .replace("__ROOT__", &root);
    fs::write(&script, text).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    (script, log)
}

/// How many times one exact call appears in the fake's log.
fn wrkslots_call_count(log: &Path, call: &str) -> usize {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == call)
        .count()
}

#[test]
fn replace_recycles_a_slotted_lane_under_its_new_name() {
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "happy");
    slot_the_lane(&fixture);
    let options = slotted_replace_options();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script.clone());
    let result = manager.replace("mu-worker", &options).unwrap();
    assert_eq!(result["name"], "mu-parser", "{result}");
    assert_eq!(result["replace"]["recycled"]["generation"], 2, "{result}");
    assert_eq!(
        result["replace"]["recycled"]["status"], "recycled",
        "this run recycled the slot itself; recognition would say so: {result}"
    );
    assert!(
        !result["notes"].to_string().contains("slot rebind"),
        "the slot work is owed, not done: {result}"
    );
    // Deleting the real recycle can't stay green here. The preflight
    // marked nothing, so the slot still stood bound at generation 1
    // and only the real call could advance it, report "recycled" and
    // let the generation-2 transfer-owner through.
    let expected = slotted_replace_calls(&fixture);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(wrkslots_call_count(&log, &expected.preflight), 1, "{calls}");
    assert_eq!(
        wrkslots_call_count(&log, &expected.pinned_preflight),
        1,
        "the locked pass rechecked the cached plan: {calls}"
    );
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 1, "{calls}");
    assert_eq!(wrkslots_call_count(&log, &expected.recover), 0, "{calls}");
    assert!(
        wrkslots_call_count(&log, &expected.status) >= 2,
        "the status read wasn't the shared helper's spelling: {calls}"
    );
    assert!(!calls.contains("status --json"), "{calls}");
}

#[test]
fn replace_recovers_its_own_crashed_recycle_journal_once() {
    // Both crash windows: before ACTIVE lands, and after it, where the
    // row already looks finished beside the standing journal. The
    // second is why journals are judged before the row is believed.
    for mode in ["crash", "active"] {
        let fixture = finished_muse("mu-worker");
        let (script, log) = slotted_wrkslots(&fixture, mode);
        slot_the_lane(&fixture);
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(script);
        let result = manager
            .replace("mu-worker", &slotted_replace_options())
            .unwrap_or_else(|error| panic!("{mode}: {error}"));
        assert_eq!(
            result["replace"]["recycled"]["recognized"], true,
            "{mode}: {result}"
        );
        assert_eq!(result["replace"]["recycled"]["generation"], 2);
        let expected = slotted_replace_calls(&fixture);
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(
            wrkslots_call_count(&log, &expected.recycle),
            1,
            "{mode}: {calls}"
        );
        assert_eq!(
            wrkslots_call_count(&log, &expected.recover),
            1,
            "{mode}: {calls}"
        );
    }
}

#[test]
fn replace_never_recovers_a_finish_journal() {
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "finish");
    slot_the_lane(&fixture);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let error = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted finish"), "{error}");
    let expected = slotted_replace_calls(&fixture);
    let calls = fs::read_to_string(&log).unwrap();
    // Recovering it would complete somebody else's removal.
    assert_eq!(wrkslots_call_count(&log, &expected.recover), 0, "{calls}");
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 0, "{calls}");
}

#[test]
fn replace_wont_claim_a_slot_other_work_recycled_on_another_base() {
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "other");
    slot_the_lane(&fixture);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let error = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap_err()
        .to_string();
    // Same agent, same task, different branch and base commit:
    // recognition holds the row to the whole plan. The locked
    // recheck is where that surfaces now, so the harness never
    // exits for a slot other work already recycled and the planned
    // journal doesn't fence a rerun.
    assert!(error.contains("ownership mismatch"), "{error}");
    let expected = slotted_replace_calls(&fixture);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(
        wrkslots_call_count(&log, &expected.preflight_other_generation),
        1,
        "{calls}"
    );
    assert_eq!(
        wrkslots_call_count(&log, &expected.recycle_other_generation),
        0,
        "nothing reached the real recycle: {calls}"
    );
    // The refusal's prose names a recycle journal, but the status
    // document holds none, so nothing recovers.
    assert_eq!(wrkslots_call_count(&log, &expected.recover), 0, "{calls}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "the session exited for a slot other work had recycled"
    );
    let journals: Vec<_> = fs::read_dir(fixture.root.join("registry/.restarts"))
        .map(|entries| entries.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();
    assert!(journals.is_empty(), "a clean refusal left its journal");
}

#[test]
fn replace_recycles_a_slotted_lane_that_keeps_its_name() {
    // The default path, which no fixture covered while every slotted
    // one renamed: no name or task from the caller, so the new agent
    // equals the old one and only the generation, the unbound owner
    // and the planned checkouts tell the finished recycle from a slot
    // nobody touched. `active` adds the crash after ACTIVE landed,
    // where the same-name row looks finished beside its own journal.
    for mode in ["happy", "active"] {
        let fixture = finished_muse("mu-worker");
        let (script, log) = same_name_wrkslots(&fixture, mode);
        slot_the_lane(&fixture);
        let mut options = replace_options("Fix the parser");
        // One word, so the fake's whole-argument-list match stays exact.
        options.purpose = Some("fix-parser".to_owned());
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(script);
        let result = manager
            .replace("mu-worker", &options)
            .unwrap_or_else(|error| panic!("{mode}: {error}"));
        assert_eq!(result["name"], "mu-worker", "{mode}: {result}");
        assert_eq!(
            result["replace"]["recycled"]["generation"], 2,
            "{mode}: {result}"
        );
        if mode == "happy" {
            assert_eq!(
                result["replace"]["recycled"]["status"], "recycled",
                "this run recycled the slot itself; recognition would say so: {result}"
            );
        } else {
            assert_eq!(
                result["replace"]["recycled"]["recognized"], true,
                "{result}"
            );
        }
        assert!(
            !result["notes"].to_string().contains("slot rebind"),
            "{mode}: the slot work is owed, not done: {result}"
        );
        let expected = same_name_replace_calls(&fixture);
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(
            wrkslots_call_count(&log, &expected.preflight),
            1,
            "{mode}: {calls}"
        );
        assert_eq!(
            wrkslots_call_count(&log, &expected.pinned_preflight),
            1,
            "{mode}: the locked pass rechecked the cached plan: {calls}"
        );
        assert_eq!(
            wrkslots_call_count(&log, &expected.recycle),
            1,
            "{mode}: {calls}"
        );
        assert_eq!(
            wrkslots_call_count(&log, &expected.recover),
            usize::from(mode == "active"),
            "{mode}: {calls}"
        );
        // The lane is still itself, in its slot, with the brief typed.
        let record = fixture.manager().load("mu-worker").unwrap();
        assert_eq!(record.slot.as_deref(), Some("slot-a"));
        assert!(
            typed(&fixture)
                .iter()
                .any(|text| text.contains("Fix the parser")),
            "{mode}: the brief never reached the fresh session"
        );
    }
}

#[test]
fn replace_never_recovers_a_strangers_recycle_at_the_starting_generation() {
    // The hole the target closes: somebody recycles the same slot
    // during the downtime and stops before ACTIVE lands, leaving one
    // interrupted recycle journal beside a row still at the starting
    // generation. That shape alone used to read as this operation's
    // own crash. Here even the previous row, the agent and the task
    // agree, and only the purpose, branch and base commit differ.
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "stranger");
    slot_the_lane(&fixture);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let error = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("recycle_target doesn't match the plan"),
        "{error}"
    );
    assert!(error.contains("somebody else started"), "{error}");
    let expected = slotted_replace_calls(&fixture);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(wrkslots_call_count(&log, &expected.recover), 0, "{calls}");
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 0, "{calls}");
}

#[test]
fn replace_refuses_a_journal_status_cant_name_or_validate() {
    // Three readings that prove nothing, each refusing rather than
    // disappearing. The unreadable one stands beside a row that
    // otherwise looks finished, which is where dropping it launched
    // into the slot; the targetless recycle has a null target; and a
    // status document with no array at all isn't an empty one.
    for (mode, named) in [
        ("unreadable", "can't name a slot for"),
        ("targetless", "recycle_target, which stands null"),
        ("no-journals", "no interrupted_journals array"),
    ] {
        let fixture = finished_muse("mu-worker");
        let (script, log) = slotted_wrkslots(&fixture, mode);
        slot_the_lane(&fixture);
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(script);
        let error = manager
            .replace("mu-worker", &slotted_replace_options())
            .unwrap_err()
            .to_string();
        assert!(error.contains(named), "{mode}: {error}");
        let expected = slotted_replace_calls(&fixture);
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(
            wrkslots_call_count(&log, &expected.recover),
            0,
            "{mode}: {calls}"
        );
        if mode == "no-journals" {
            // The first status read already proves nothing, so the
            // preflight never runs and nothing is exited for it.
            assert_eq!(wrkslots_call_count(&log, &expected.preflight), 0, "{calls}");
            assert!(
                !fixture
                    .client
                    .runs
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|run| run == "/exit"),
                "the session exited on a status reading that proved nothing"
            );
        }
    }
}

#[test]
fn a_recycle_target_matches_the_plan_whole_or_not_at_all() {
    let plan = json!({
        "slot": "slot-a", "machine": "host", "generation": 1,
        "previous": {"agent": "mu-worker", "generation": 1, "task": "old"},
        "agent": "mu-parser", "task": "parser-fix", "purpose": "fix-parser",
        "checkouts": [
            {"name": "product", "old_branch": "mu-worker/old",
             "old_head": "0000000000000000000000000000000000000000",
             "branch": "mu-parser/parser-fix",
             "base_ref": "refs/remotes/origin/main",
             "base_sha": "1111111111111111111111111111111111111111"},
            {"name": "docs", "old_branch": "mu-worker/docs",
             "old_head": "3333333333333333333333333333333333333333",
             "branch": "mu-parser/docs",
             "base_ref": "refs/remotes/origin/main",
             "base_sha": "4444444444444444444444444444444444444444"},
        ],
    });
    // The checkouts stand in the other order, and base_ref holds the
    // pinned commit rather than the preflight's ref: both are this
    // operation's own journal as wrkslots writes it.
    let target = json!({
        "machine": "host",
        "previous": {"agent": "mu-worker", "generation": 1, "task": "old"},
        "new_agent": "mu-parser", "task": "parser-fix", "purpose": "fix-parser",
        "checkouts": [
            {"name": "docs", "old_branch": "mu-worker/docs",
             "old_head": "3333333333333333333333333333333333333333",
             "new_branch": "mu-parser/docs",
             "base_ref": "4444444444444444444444444444444444444444",
             "base_sha": "4444444444444444444444444444444444444444"},
            {"name": "product", "old_branch": "mu-worker/old",
             "old_head": "0000000000000000000000000000000000000000",
             "new_branch": "mu-parser/parser-fix",
             "base_ref": "1111111111111111111111111111111111111111",
             "base_sha": "1111111111111111111111111111111111111111"},
        ],
    });
    let row = json!({"slot": "slot-a", "machine": "host", "generation": 1});
    let matches = |target: &Value, plan: &Value, row: &Value| {
        ManagedAgents::<Fake>::recycle_target_matches_plan(
            target,
            plan,
            row,
            "slot-a",
            "mu-parser",
            "parser-fix",
        )
    };
    assert!(matches(&target, &plan, &row));
    let mut changed: Vec<(&str, Value)> = vec![("null target", Value::Null)];
    type Mutation = (&'static str, fn(&mut Value));
    let mutations: [Mutation; 7] = [
        ("machine", |t| t["machine"] = json!("other-host")),
        ("previous agent", |t| {
            t["previous"]["agent"] = json!("mu-other")
        }),
        ("previous generation", |t| {
            t["previous"]["generation"] = json!(2)
        }),
        ("previous task", |t| {
            t["previous"]["task"] = json!("another")
        }),
        ("new agent", |t| t["new_agent"] = json!("mu-other")),
        ("task", |t| t["task"] = json!("another")),
        ("purpose", |t| t["purpose"] = json!("other-work")),
    ];
    for (what, mutate) in mutations {
        let mut target = target.clone();
        mutate(&mut target);
        changed.push((what, target));
    }
    for (what, key, value) in [
        ("checkout name", "name", "other"),
        ("old branch", "old_branch", "mu-worker/other"),
        (
            "old head",
            "old_head",
            "5555555555555555555555555555555555555555",
        ),
        ("new branch", "new_branch", "mu-parser/other"),
        (
            "base commit",
            "base_sha",
            "2222222222222222222222222222222222222222",
        ),
        // An unpinned base ref isn't the journal this replace's real
        // run leaves, however well the rest agrees.
        ("base ref", "base_ref", "refs/remotes/origin/main"),
    ] {
        let mut target = target.clone();
        target["checkouts"][1][key] = json!(value);
        changed.push((what, target));
    }
    let mut short = target.clone();
    short["checkouts"].as_array_mut().unwrap().pop();
    changed.push(("a checkout missing", short));
    let mut doubled = target.clone();
    doubled["checkouts"][0] = doubled["checkouts"][1].clone();
    changed.push(("one checkout twice", doubled));
    for (what, target) in &changed {
        assert!(!matches(target, &plan, &row), "{what} still matched");
    }
    // Another shard can hold the same slot name, so the row's machine
    // answers too.
    let elsewhere = json!({"slot": "slot-a", "machine": "other-host", "generation": 1});
    assert!(!matches(&target, &plan, &elsewhere));
    // A plan recorded before it carried the previous identity can't
    // prove a journal its own, nulls included.
    let old_plan = json!({
        "generation": 1,
        "checkouts": [{"name": "product", "branch": "mu-parser/parser-fix",
                       "base_ref": "refs/remotes/origin/main",
                       "base_sha": "1111111111111111111111111111111111111111"}],
    });
    assert!(!matches(&target, &old_plan, &row));
}

#[test]
fn standing_journals_refuse_what_they_cant_name() {
    let standing = |document: &Value| {
        ManagedAgents::<Fake>::standing_journals(document, "slot-a").map(|journals| journals.len())
    };
    // Status lists every outstanding journal, so another slot's named
    // journal is that slot's business.
    let named = json!({"interrupted_journals": [
        {"journal": "a.journal", "slot": "slot-b", "kind": "finish"},
        {"journal": "b.journal", "slot": "slot-a", "kind": "recycle"},
    ]});
    assert_eq!(standing(&named).unwrap(), 1);
    assert_eq!(standing(&json!({"interrupted_journals": []})).unwrap(), 0);
    for (what, document) in [
        ("missing array", json!({"active": []})),
        (
            "non-array",
            json!({"interrupted_journals": {"slot": "slot-a"}}),
        ),
        ("null array", json!({"interrupted_journals": null})),
        (
            "unreadable beside another slot's",
            json!({"interrupted_journals": [
                {"journal": "a.journal", "slot": "slot-b", "kind": "finish"},
                {"journal": "ACTIVE.host.journal", "slot": null, "kind": null,
                 "recycle_target": null, "reason": "journal cannot be read"},
            ]}),
        ),
        (
            "empty slot",
            json!({"interrupted_journals": [{"journal": "a.journal", "slot": ""}]}),
        ),
        (
            "no slot key",
            json!({"interrupted_journals": [{"journal": "a.journal"}]}),
        ),
        ("non-object report", json!({"interrupted_journals": ["a"]})),
    ] {
        assert!(standing(&document).is_err(), "{what} didn't refuse");
    }
}

#[test]
fn replace_judges_prompts_that_arrive_during_the_idle_wait() {
    // The prompt lands after the first queue check, while the exit
    // waits for the turn. The old weaker poll preflighted past it and
    // let the exit drain it into the old session.
    for policy in [ReplacePending::Cancel, ReplacePending::Refuse] {
        let fixture = finished_muse("mu-worker");
        let (script, log) = slotted_wrkslots(&fixture, "happy");
        slot_the_lane(&fixture);
        *fixture.client.status.lock().unwrap() = Some("working".to_owned());
        let mut options = slotted_replace_options();
        options.when_idle = true;
        options.pending = policy;
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                // The launch plan's shell-command proves the first
                // queue check is behind us; no duration is asserted.
                while !fs::read_to_string(&log)
                    .unwrap_or_default()
                    .contains("shell-command")
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                fixture
                    .manager()
                    .queue_identified(
                        "mu-worker",
                        "also fix the old thing",
                        None,
                        None,
                        Some("arrival-1"),
                    )
                    .unwrap();
                *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
            });
            let mut manager = fixture.manager();
            manager.revive_wrkslots_executable = Some(script);
            manager.replace("mu-worker", &options)
        });
        let expected = slotted_replace_calls(&fixture);
        let calls = fs::read_to_string(&log).unwrap();
        match policy {
            ReplacePending::Cancel => {
                let result = result.unwrap();
                assert_eq!(
                    result["replace"]["pending_cancelled"][0]["message_id"], "arrival-1",
                    "{result}"
                );
                assert!(
                    !result["queued_carried"].to_string().contains("arrival-1"),
                    "{result}"
                );
                assert_eq!(wrkslots_call_count(&log, &expected.preflight), 1, "{calls}");
                assert_eq!(
                    wrkslots_call_count(&log, &expected.pinned_preflight),
                    1,
                    "{calls}"
                );
                assert_eq!(wrkslots_call_count(&log, &expected.recycle), 1, "{calls}");
            }
            _ => {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("arrival-1"), "{error}");
                assert_eq!(wrkslots_call_count(&log, &expected.preflight), 0, "{calls}");
                assert!(
                    !fixture
                        .client
                        .runs
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|run| run == "/exit"),
                    "the session exited past a refused arrival"
                );
            }
        }
    }
}

#[test]
fn a_preflight_refusal_names_the_prompts_already_cancelled() {
    // The cancellation happens during the wait and the preflight then
    // refuses the dirty tree, which removes the planned journal. The
    // error has to name the prompt, because nothing else records it.
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "dirty");
    slot_the_lane(&fixture);
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    let mut options = slotted_replace_options();
    options.when_idle = true;
    options.pending = ReplacePending::Cancel;
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("shell-command")
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            fixture
                .manager()
                .queue_identified(
                    "mu-worker",
                    "also fix the old thing",
                    None,
                    None,
                    Some("arrival-1"),
                )
                .unwrap();
            *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
        });
        let mut manager = fixture.manager();
        manager.revive_wrkslots_executable = Some(script);
        manager.replace("mu-worker", &options)
    });
    let error = result.unwrap_err().to_string();
    assert!(error.contains("uncommitted"), "{error}");
    assert!(error.contains("arrival-1"), "{error}");
    assert!(error.contains("already cancelled"), "{error}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "the session exited for a slot that couldn't recycle"
    );
}

#[test]
fn replace_preflights_a_dead_lanes_slot_and_a_dirty_tree_never_exits() {
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "happy");
    slot_the_lane(&fixture);
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .custom_alive
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let result = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap();
    assert_eq!(
        result["replace"]["recycled"]["status"], "recycled",
        "{result}"
    );
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "a dead harness was typed at"
    );
    let expected = slotted_replace_calls(&fixture);
    assert_eq!(wrkslots_call_count(&log, &expected.preflight), 1);
    assert_eq!(wrkslots_call_count(&log, &expected.pinned_preflight), 1);
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 1);

    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "dirty");
    slot_the_lane(&fixture);
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let error = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap_err()
        .to_string();
    assert!(error.contains("uncommitted"), "{error}");
    assert!(error.contains("wasn't"), "{error}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "the session exited for a slot that couldn't recycle"
    );
    let expected = slotted_replace_calls(&fixture);
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 0);
}

#[test]
fn a_slot_dirtied_after_the_pure_pass_refuses_at_the_locked_recheck() {
    // A long re-wait is work, and work dirties slots. The cache kept
    // the pure pass from judging the slot again and again, but it
    // also skipped the locked pass entirely, so a tree dirtied
    // during the wait surfaced only at the real recycle — after the
    // harness had already exited for it.
    let fixture = finished_muse("mu-worker");
    let (script, log) = slotted_wrkslots(&fixture, "dirty-after-pure");
    slot_the_lane(&fixture);
    let before = fixture.manager().load("mu-worker").unwrap();
    let mut manager = fixture.manager();
    manager.revive_wrkslots_executable = Some(script);
    let error = manager
        .replace("mu-worker", &slotted_replace_options())
        .unwrap_err()
        .to_string();
    assert!(error.contains("uncommitted"), "{error}");
    let expected = slotted_replace_calls(&fixture);
    let calls = fs::read_to_string(&log).unwrap();
    assert_eq!(wrkslots_call_count(&log, &expected.preflight), 1, "{calls}");
    assert_eq!(
        wrkslots_call_count(&log, &expected.pinned_preflight),
        1,
        "the locked pass didn't recheck the cached plan: {calls}"
    );
    assert_eq!(wrkslots_call_count(&log, &expected.recycle), 0, "{calls}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "the session exited for a slot that couldn't recycle"
    );
    assert_eq!(
        fixture.manager().load("mu-worker").unwrap().token,
        before.token
    );
}

fn coordination_record(fixture: &Fixture, name: &str) -> Value {
    agent::read_private_json(
        &agent_queue::registry::directory(&fixture.root.join("registry"), name)
            .unwrap()
            .join("agent.json"),
    )
    .unwrap()
}

fn edit_coordination_record(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
    let path = agent_queue::registry::directory(&fixture.root.join("registry"), name)
        .unwrap()
        .join("agent.json");
    let mut value = agent::read_private_json(&path).unwrap();
    change(&mut value);
    agent::atomic_json(&path, &value).unwrap();
}

/// One more registered lane beside the started one, copied from its
/// record the way the coordination fixtures build theirs. Its pane
/// never has to answer: preparation reads records, not terminals.
fn put_coordination_record(fixture: &Fixture, template: &Value, name: &str) -> String {
    let pid = 20_000
        + name.bytes().fold(0_u64, |held, byte| {
            held.wrapping_mul(131).wrapping_add(u64::from(byte))
        }) % 40_000;
    let mut value = template.clone();
    let token = format!("{name}-generation");
    value["name"] = json!(name);
    value["token"] = json!(token);
    value["pane_id"] = json!(format!("{name}-pane"));
    value["tab_id"] = json!(format!("{name}-tab"));
    value["terminal_id"] = Value::Null;
    value["lifecycle"] = json!("running");
    value["paused"] = json!(false);
    value["slot"] = Value::Null;
    if let Some(identity) = value["harness_identity"].as_object_mut() {
        identity.insert("pid".to_owned(), json!(pid));
        identity.insert("starttime_ticks".to_owned(), json!(pid));
    }
    if let Some(identity) = value["custom_process_identity"].as_object_mut() {
        identity.insert("pid".to_owned(), json!(pid));
        identity.insert("starttime_ticks".to_owned(), json!(pid));
    }
    for key in [
        "native_session",
        "session_agent",
        "session_value",
        "goal_session_id",
        "resume",
    ] {
        value[key] = Value::Null;
    }
    if let Some(spec) = value["launch_spec"].as_object_mut() {
        // Null, never removed: the spec's slot keys are required
        // fields whose unslotted value is null, exactly as the
        // coordination builder leaves the template's own.
        for key in [
            "native_session",
            "slot",
            "slot_isolation",
            "slot_project",
            "slot_path",
            "slot_checkout_alias",
        ] {
            spec.insert(key.to_owned(), Value::Null);
        }
    }
    for key in [
        "created_by",
        "managed_by",
        "purpose",
        "team_speaker",
        "manager_role",
        "parked",
        "unowned",
        "finished",
        "former_tokens",
        "slot_project",
        "slot_isolation",
        "slot_path",
        "slot_checkout_alias",
    ] {
        value.as_object_mut().unwrap().remove(key);
    }
    let directory = agent_queue::registry::directory(&fixture.root.join("registry"), name).unwrap();
    if !directory.exists() {
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
    }
    agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
    token
}

fn coordination_edge(fixture: &Fixture, agent: &str, token: &str) -> Value {
    json!({
        "agent": agent,
        "registry": fs::canonicalize(fixture.root.join("registry")).unwrap().display().to_string(),
        "token": token,
        "proof": "assigned",
    })
}

fn grant_coordination_record(fixture: &Fixture, manager: &str) {
    let registry = fs::canonicalize(fixture.root.join("registry"))
        .unwrap()
        .display()
        .to_string();
    edit_coordination_record(fixture, manager, |document| {
        document["manager_role"] = json!({
            "schema": "agentctl-manager-role/v1", "state": "granted",
            "grant_id": "0123456789abcdef0123456789abcdef",
            "root": {"name": "coord", "registry": registry, "token": "coord-generation"},
            "changed_at": 1.0,
            "proof": {"kind": "designated-coordinator", "agent": "coord", "token": "coord-generation"},
            "charter_attempt": 1,
        });
    });
}

/// The debt file a published revive leaves, spelled as restore's
/// fixture spells it.
fn owe_revive_debt(fixture: &Fixture, name: &str, published: &str) {
    let debts = fixture.root.join("registry/.revive-debts");
    agent::create_private_directory(&debts, "revive debt directory", false, false).unwrap();
    agent::atomic_json(
        &debts.join(format!("{published}.json")),
        &json!({
            "schema": "agentctl-revive-debt/v1",
            "name": name,
            "journal": "old-generation.json",
            "published_token": published,
            "archive_identity": "old-generation",
            "old_tokens": ["old-generation"],
            "owed_at": 100.0,
        }),
    )
    .unwrap();
}

#[test]
fn a_severing_replace_rehomes_its_reports_and_keeps_none_of_the_span() {
    // The real replace, whole: the exit attempt prepares the
    // departure, the harness exits, and the revive mints a severed
    // generation. A severing replace doesn't keep its span — only
    // `Move` and `--keep-bindings` do — so both reports land on the
    // coordinator, the parked one in its memory, and the new lane
    // answers to none of the old tokens.
    let fixture = finished_muse("mu-worker");
    let manager = fixture.manager();
    let before = manager.load("mu-worker").unwrap();
    let template = coordination_record(&fixture, "mu-worker");
    for name in ["coord", "helper", "parked"] {
        put_coordination_record(&fixture, &template, name);
    }
    manager
        .coordinator_set_in("coord", &fixture.root.join("none"))
        .unwrap();
    grant_coordination_record(&fixture, "mu-worker");
    let under_coord = coordination_edge(&fixture, "coord", "coord-generation");
    edit_coordination_record(&fixture, "mu-worker", |d| d["managed_by"] = under_coord);
    let under_worker = coordination_edge(&fixture, "mu-worker", &before.token);
    edit_coordination_record(&fixture, "helper", |d| {
        d["managed_by"] = under_worker.clone();
        d["created_by"] = under_worker.clone();
    });
    let now = unix_seconds();
    edit_coordination_record(&fixture, "parked", |d| {
        d["parked"] = json!({
            "schema": "agentctl-parked/v1",
            "parked_at": now - 3600.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished; awaiting retirement",
            "review_at": now + 3600.0,
            "previous_managed_by": under_worker,
        });
    });

    let result = manager
        .replace("mu-worker", &replace_options("New work"))
        .unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    let moved = result["departure"]["moved"].to_string();
    for named in ["helper", "parked", "coord"] {
        assert!(moved.contains(named), "{named} missing from {result}");
    }

    let after = manager.load("mu-worker").unwrap();
    assert_ne!(after.token, before.token);
    assert!(
        after.former_tokens().is_empty() && !after.answers_to(&before.token),
        "the severed generation still answers to the old token"
    );
    assert_eq!(
        coordination_record(&fixture, "mu-worker")["managed_by"]["agent"],
        "coord",
        "its own edge still stands"
    );
    let helper = coordination_record(&fixture, "helper");
    assert_eq!(helper["managed_by"]["agent"], "coord", "{helper}");
    assert_eq!(
        helper["managed_by"]["token"], "coord-generation",
        "{helper}"
    );
    assert!(
        helper.get("unowned").is_none(),
        "an eligible coordinator takes the report, not the marker: {helper}"
    );
    assert_eq!(
        helper["created_by"]["token"], before.token,
        "provenance doesn't move: {helper}"
    );
    let parked = coordination_record(&fixture, "parked");
    assert!(parked.get("managed_by").is_none(), "{parked}");
    assert!(parked.get("unowned").is_none(), "{parked}");
    assert_eq!(
        parked["parked"]["previous_managed_by"]["agent"], "coord",
        "the park stays and its memory settles: {parked}"
    );
    // No marker stands for a generation that's already gone, and
    // the brief reached the fresh session.
    let departures = fixture.root.join("registry/departures");
    assert!(
        fs::read_dir(&departures)
            .map(|entries| entries.count())
            .unwrap_or(0)
            == 0,
        "a departure marker outlived the replace"
    );
    assert!(typed(&fixture).iter().any(|text| text.contains("New work")));
}

#[test]
fn a_replace_settles_a_standing_debt_before_anything_is_typed() {
    // A switch or replace fences the debt shortcut out of its own
    // revive, since its restart journal has to let that revive
    // through. A standing debt therefore used to surface only after
    // `/exit`, beside a bare shell, with the target already saved
    // over the edge the amendment would have rejudged.
    let fixture = finished_muse("mu-worker");
    let manager = fixture.manager();
    let before = manager.load("mu-worker").unwrap();
    let template = coordination_record(&fixture, "mu-worker");
    for name in ["coord", "lead"] {
        put_coordination_record(&fixture, &template, name);
    }
    manager
        .coordinator_set_in("coord", &fixture.root.join("none"))
        .unwrap();
    let under_lead = coordination_edge(&fixture, "lead", "lead-generation");
    edit_coordination_record(&fixture, "mu-worker", |d| d["managed_by"] = under_lead);
    owe_revive_debt(&fixture, "mu-worker", &before.token);
    // The manager won't decode, so the amendment can't exclude it
    // and the debt stays standing. That refusal belongs here, with
    // the harness still running.
    let lead = agent_queue::registry::directory(&fixture.root.join("registry"), "lead")
        .unwrap()
        .join("agent.json");
    fs::write(&lead, "{not json").unwrap();
    fs::set_permissions(&lead, fs::Permissions::from_mode(0o600)).unwrap();

    let error = manager
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("revive debt"), "{error}");
    assert!(error.contains("exited nothing"), "{error}");
    assert!(
        !fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run == "/exit"),
        "the session exited beside a standing debt"
    );
    assert_eq!(manager.load("mu-worker").unwrap().token, before.token);
    assert!(
        fixture
            .root
            .join("registry/.revive-debts")
            .join(format!("{}.json", before.token))
            .exists(),
        "the debt stands for a rerun"
    );

    // A debt that can settle does, and the replace plans from the
    // record the amendment rewrote rather than the stale copy.
    put_coordination_record(&fixture, &template, "lead");
    grant_coordination_record(&fixture, "lead");
    let under_coord = coordination_edge(&fixture, "coord", "coord-generation");
    edit_coordination_record(&fixture, "lead", |d| d["managed_by"] = under_coord);
    let result = manager
        .replace("mu-worker", &replace_options("New work"))
        .unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert!(
        !fixture
            .root
            .join("registry/.revive-debts")
            .join(format!("{}.json", before.token))
            .exists(),
        "the standing debt settled first"
    );
    assert_eq!(
        coordination_record(&fixture, "mu-worker")["managed_by"]["agent"],
        "lead"
    );
}

#[test]
fn a_replace_journal_write_never_becomes_a_stub() {
    let fixture = Fixture::new();
    let path = fixture.root.join("journal.json");
    let whole = json!({
        "schema": "agentctl-restart/v1", "name": "mu-worker",
        "replace": {"brief": "the brief", "slot_plan": {"generation": 1}},
    });
    fs::write(&path, "{ torn").unwrap();
    let torn = fs::read(&path).unwrap();
    assert!(
        ManagedAgents::<Fake>::record_in_replace_journal(&path, "the arrivals", |doc| {
            doc["replace"]["arrivals_cancelled"] = json!(["arrival-1"])
        })
        .is_err()
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        torn,
        "the torn journal was stubbed"
    );
    assert!(ManagedAgents::<Fake>::record_in_replace_journal(
        &fixture.root.join("missing.json"),
        "the arrivals",
        |_| {},
    )
    .is_err());
    agent::atomic_json(&path, &whole).unwrap();
    ManagedAgents::<Fake>::record_in_replace_journal(&path, "the arrivals", |doc| {
        doc["replace"]["arrivals_cancelled"] = json!(["arrival-1"])
    })
    .unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["replace"]["brief"], "the brief", "{doc}");
    assert_eq!(doc["replace"]["arrivals_cancelled"][0], "arrival-1");
}

fn standing_replace(fixture: &Fixture, token: &str, name: &str, new: &str, phase: &str) -> PathBuf {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let path = restarts.join(format!("{token}.json"));
    agent::atomic_json(
        &path,
        &json!({
            "schema": "agentctl-restart/v1", "name": name, "token": token,
            "session": "fresh", "phase": phase,
            "harness_switch": {"from": "muse", "harness": "muse", "profile": null, "session": "fresh"},
            "replace": {"new_name": new, "brief": "b", "digest": "d"},
        }),
    )
    .unwrap();
    path
}

#[test]
fn a_replace_claim_refuses_what_took_its_new_name_during_the_lock_wait() {
    // Only the claim locks the new name, so a registered waiter
    // proves the unlocked entry checks already passed. The change
    // is a plain file write, never a manager call, because the
    // claim holds chat-binding here.
    for (kind, needle) in [
        (
            "stranger",
            "agent 'mu-parser' has an interrupted replace in its planned phase",
        ),
        ("record", "agent 'mu-parser' is already registered"),
    ] {
        let fixture = finished_muse("mu-worker");
        let manager = fixture.manager();
        let before = manager.load("mu-worker").unwrap();
        let template = coordination_record(&fixture, "mu-worker");
        let mut options = replace_options("New work");
        options.new_name = Some("mu-parser".to_owned());
        let holder = manager.lock_exact("mu-parser").unwrap();
        let error = during_lock_wait(
            &fixture,
            holder,
            "mu-parser",
            || match kind {
                "stranger" => {
                    standing_replace(
                        &fixture,
                        "other-generation",
                        "other",
                        "mu-parser",
                        "planned",
                    );
                }
                _ => {
                    put_coordination_record(&fixture, &template, "mu-parser");
                }
            },
            || {
                let _processes = super::pretend_processes(Vec::new());
                manager
                    .replace("mu-worker", &options)
                    .map_err(|e| e.to_string())
            },
        )
        .unwrap_err();
        assert!(error.contains(needle), "{kind}: {error}");
        assert!(
            !fixture
                .root
                .join(format!("registry/.restarts/{}.json", before.token))
                .exists(),
            "{kind}: a refused claim wrote its planned journal"
        );
        assert_eq!(
            manager.load("mu-worker").unwrap().token,
            before.token,
            "{kind}"
        );
        assert!(
            !fixture
                .client
                .runs
                .lock()
                .unwrap()
                .iter()
                .any(|run| run == "/exit"),
            "{kind}"
        );
    }
}

#[test]
fn a_departure_refuses_a_fresh_replace_and_a_severing_rerun_owns_its_marker() {
    use crate::subagents::coordination::{read_departures, write_departure};
    let fixture = finished_muse("mu-worker");
    let manager = fixture.manager();
    let before = manager.load("mu-worker").unwrap();
    write_departure(&fixture.root.join("registry"), "mu-worker", &before.token).unwrap();
    let error = manager
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("the replace refused") && error.contains("departing"),
        "{error}"
    );
    assert!(!fixture
        .root
        .join(format!("registry/.restarts/{}.json", before.token))
        .exists());
    assert!(!fixture
        .client
        .runs
        .lock()
        .unwrap()
        .iter()
        .any(|run| run == "/exit"));

    // The relaunch fails readiness once, so the marker beside the
    // exited journal can only be this operation's own.
    let fixture = finished_muse("mu-worker");
    let manager = fixture.manager();
    let before = manager.load("mu-worker").unwrap();
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    let options = replace_options("New work");
    assert!(manager.replace("mu-worker", &options).is_err());
    let journal = fixture
        .root
        .join(format!("registry/.restarts/{}.json", before.token));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&journal).unwrap()).unwrap()["phase"],
        "exited"
    );
    assert_eq!(
        read_departures(&fixture.root.join("registry"))
            .markers
            .len(),
        1
    );
    assert!(fixture
        .root
        .join(format!("registry/.revives/{}.json", before.token))
        .exists());
    let result = manager.replace("mu-worker", &options).unwrap();
    assert_eq!(result["action"], "replaced", "{result}");
    assert_ne!(manager.load("mu-worker").unwrap().token, before.token);
    assert!(read_departures(&fixture.root.join("registry"))
        .markers
        .is_empty());
}

#[test]
fn a_replace_rename_refuses_a_second_journal_beside_its_own() {
    let fixture = finished_muse("mu-worker");
    let manager = fixture.manager();
    let record = manager.load("mu-worker").unwrap();
    let own = standing_replace(&fixture, &record.token, "mu-worker", "mu-parser", "handoff");
    let second = standing_replace(
        &fixture,
        "other-generation",
        "other",
        "mu-parser",
        "planned",
    );
    let error = manager
        .rename_with_bindings_for_replace(
            "mu-worker",
            "mu-parser",
            None,
            RenameBindings::Refuse,
            &[],
            &own,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("rename refused")
            && error.contains("agent 'mu-parser' has an interrupted replace"),
        "{error}"
    );
    assert!(!fixture.root.join("registry/agents/mu-parser").exists());
    assert_eq!(manager.load("mu-worker").unwrap().token, record.token);
    fs::remove_file(&second).unwrap();
    manager
        .rename_with_bindings_for_replace(
            "mu-worker",
            "mu-parser",
            None,
            RenameBindings::Refuse,
            &[],
            &own,
        )
        .unwrap();
    assert_eq!(manager.load("mu-parser").unwrap().token, record.token);
}

#[test]
fn an_oversized_replace_refuses_before_the_journal_the_exit_or_the_queue() {
    // MUST 3, in both shapes. Brief plus handoff fits alone, so the
    // old CLI subset check passed it; the composed prompt doesn't.
    // The forced variant is the expensive one, because the old order
    // spent the lane's turn and its queue before refusing.
    for forced in [false, true] {
        let fixture = if forced {
            let fixture = Fixture::new();
            fixture
                .client
                .fresh_presentations
                .store(true, std::sync::atomic::Ordering::Relaxed);
            fixture
                .manager()
                .start(
                    "worker",
                    &fixture.root,
                    StartOptions {
                        harness: "codex".to_owned(),
                        harness_args: strings(&["--yolo"]),
                        ..StartOptions::default()
                    },
                )
                .unwrap();
            for flag in [&fixture.client.started, &fixture.client.exit_to_shell] {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            *fixture.client.status.lock().unwrap() = Some("working".to_owned());
            *fixture.client.screen.lock().unwrap() =
                Some("$ sleep 3600\nsome shell output\nesc to interrupt\n".to_owned());
            *fixture.client.screen_after_escape.lock().unwrap() = Some(
                "\u{2022} done\n\n\u{bb} Ask Codex to do anything\n\n  model \u{b7} /work\n"
                    .to_owned(),
            );
            fixture
        } else {
            finished_muse("worker")
        };
        fixture
            .manager()
            .queue_identified("worker", "old work", None, None, Some("old-1"))
            .unwrap();
        let before = fixture.manager().load("worker").unwrap();
        let mut options = replace_options(&"x".repeat(agent::MAX_TYPED_PROMPT_BYTES - 500));
        options.handoff = Some("h".repeat(100));
        options.pending = ReplacePending::Cancel;
        options.force = forced;
        assert!(
            agent::enqueue_refusal(
                &format!("{}{}", options.brief, options.handoff.as_deref().unwrap()),
                false,
                Some(agent::MAX_TYPED_PROMPT_BYTES),
            )
            .is_none(),
            "the old subset fits"
        );
        // The plan refuses the identical bytes, so a dry run is proof.
        let plan_error = fixture
            .manager()
            .replace_plan("worker", &options)
            .unwrap_err()
            .to_string();
        assert!(
            plan_error.contains("limit for one typed prompt"),
            "{forced}: {plan_error}"
        );
        let error = fixture
            .manager()
            .replace("worker", &options)
            .unwrap_err()
            .to_string();
        assert_eq!(error, plan_error, "{forced}");
        assert_eq!(
            fixture.manager().load("worker").unwrap(),
            before,
            "{forced}"
        );
        assert_eq!(
            fixture.manager().pending_prompts("worker").unwrap().len(),
            1,
            "{forced}: the queue stands"
        );
        assert!(
            !fixture
                .root
                .join("registry/.restarts")
                .join(format!("{}.json", before.token))
                .exists(),
            "{forced}: no journal"
        );
        assert!(
            !fixture
                .client
                .keys_sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, key)| key == "Escape"),
            "{forced}: the turn wasn't spent"
        );
        assert!(
            !fixture
                .client
                .runs
                .lock()
                .unwrap()
                .iter()
                .any(|run| run == "/exit"),
            "{forced}: nothing exited"
        );
    }
    // A padded handoff trims into the limit, so the plan passes it
    // although the old subset check refused it.
    let fixture = finished_muse("worker");
    let mut options = replace_options("New work");
    options.handoff = Some(format!(
        "the handoff{}",
        " ".repeat(agent::MAX_TYPED_PROMPT_BYTES)
    ));
    fixture.manager().replace_plan("worker", &options).unwrap();
}

#[test]
fn a_switch_whose_teaching_hasnt_landed_keeps_its_journal() {
    // A dialog opens after the launch, so the rerun's drain can't
    // type the barrier. The handoff notice queues behind it — queued,
    // not "not queued" — and success doesn't delete the journal.
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[("claude-fast", "claude", &["--dangerously-skip-permissions"])],
    );
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
    ));
    for flag in [
        &fixture.client.started,
        &fixture.client.custom_alive,
        &fixture.client.exit_to_shell,
    ] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let before = fixture.manager().load("worker").unwrap();
    let config = fixture.root.join("claude-config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join(".claude.json"),
        json!({"projects": {before.cwd.clone(): {"hasTrustDialogAccepted": true}}}).to_string(),
    )
    .unwrap();
    crate::subagents::revive::CLAUDE_CONFIG_ROOTS.with(|c| *c.borrow_mut() = Some(vec![config]));
    let switch = |fixture: &Fixture| {
        fixture.manager().harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
    };
    super::super::revive::fail_once("queue-carried");
    assert!(switch(&fixture).is_err());
    *fixture.client.status.lock().unwrap() = Some("blocked".to_owned());
    let result = switch(&fixture).unwrap();
    let notes = result["notes"].to_string();
    assert!(notes.contains("not delivered"), "{result}");
    assert!(notes.contains("is queued and held"), "{result}");
    assert!(!notes.contains("handoff notice not queued"), "{result}");
    assert_eq!(result["orientation"]["delivered"], false, "{result}");
    let journals: Vec<_> = fs::read_dir(fixture.root.join("registry/.restarts"))
        .map(|entries| entries.filter_map(|e| e.ok()).collect())
        .unwrap_or_default();
    assert_eq!(journals.len(), 1, "the switch journal stands: {result}");
}

// Owner 358 journal reruns: the journal decides the teaching,
// whoever finishes it, and a handoff rerun judges the queue.

/// A finished Muse lane with a trusted Claude profile to land on,
/// whose fake can actually deliver a prompt.
fn finished_muse_to_claude(name: &str) -> Fixture {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &[("claude-fast", "claude", &["--dangerously-skip-permissions"])],
    );
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
    fixture
        .manager()
        .start(
            name,
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let rule = "─".repeat(40);
    *fixture.client.screen.lock().unwrap() = Some(format!(
        "old\n{rule}\n❯\n{rule}\nmodel-a-preview · xhigh · /work · YOLO\n"
    ));
    for flag in [
        &fixture.client.started,
        &fixture.client.custom_alive,
        &fixture.client.exit_to_shell,
    ] {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let before = fixture.manager().load(name).unwrap();
    let config = fixture.root.join("claude-config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join(".claude.json"),
        json!({"projects": {before.cwd.clone(): {"hasTrustDialogAccepted": true}}}).to_string(),
    )
    .unwrap();
    crate::subagents::revive::CLAUDE_CONFIG_ROOTS.with(|c| *c.borrow_mut() = Some(vec![config]));
    fixture
}

fn queue_item(queue: &Path, lane: &str, id: &str, document: Value) {
    let directory = queue.join(lane);
    agent::create_private_directory(&directory, "test queue lane", true, false).unwrap();
    agent::atomic_json(&directory.join(format!("{id}.json")), &document).unwrap();
}

fn queue_ids(queue: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    for lane in [
        "inbox",
        "inbox.v2",
        "inflight",
        "processed",
        "failed",
        "cancelled",
    ] {
        if let Ok(entries) = fs::read_dir(queue.join(lane)) {
            ids.extend(entries.filter_map(|entry| {
                entry.ok().and_then(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .strip_suffix(".json")
                        .map(str::to_owned)
                })
            }));
        }
    }
    ids.sort();
    ids
}

fn composed_brief(taught: &str, task: &str) -> String {
    format!(
        "[from coordinator via agentctl · reply: agentctl send coordinator]\n\
         [agentctl replace] You are {taught}, starting a fresh session.\n\n{}\n\n## Your task\n\n{task}",
        crate::orientation::render(
            Some(taught),
            None,
            &crate::orientation::default_markers(),
            false,
        )
    )
}

fn brief_digest(brief: &str) -> String {
    use sha2::Digest;
    format!(
        "{:x}",
        sha2::Sha256::digest(format!("{brief}\0").as_bytes())
    )
}

/// A standing replace journal for a live record, as a crash leaves it.
fn standing_replace_journal(
    fixture: &Fixture,
    record: &AgentRecord,
    phase: &str,
    session: &str,
    brief: &str,
    task: &str,
    id: &str,
) -> PathBuf {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let path = restarts.join(format!("{}.json", record.token));
    agent::atomic_json(
        &path,
        &json!({
            "schema": "agentctl-restart/v1", "name": record.name,
            "token": record.token, "phase": phase, "session": session,
            "harness_switch": {"from": record.harness, "harness": record.harness,
                               "profile": null, "session": session},
            "replace": {"brief": brief, "digest": brief_digest(task), "message_id": id},
            "old_record": serde_json::to_value(record).unwrap(),
        }),
    )
    .unwrap();
    path
}

#[test]
fn a_bare_revive_of_a_replace_journal_teaches_nobody_twice() {
    // The caller used to decide: a bare revive passed
    // orient_fresh=true, so finishing a published replace queued a
    // generic barrier under the old name beside the brief that
    // already taught the lane under its new one. The strict journal
    // fence closes that route outright now, because a bare revive
    // owns its revive journal and no restart journal at all; only
    // the replace rerun, naming exactly the journal it owns, may
    // finish the revive under it. An owner prompt queued during
    // the relaunch also has to wait behind the brief's own barrier,
    // which the brief didn't carry at all.
    let fixture = finished_muse_to_claude("mu-worker");
    let mut options = replace_options("Fix the parser");
    options.profile = Some("claude-fast".to_owned());
    options.new_name = Some("cl-parser".to_owned());
    super::super::revive::fail_once("published");
    assert!(fixture.manager().replace("mu-worker", &options).is_err());
    let queue = fixture.root.join("registry/agents/mu-worker/queue");
    queue_item(
        &queue,
        "inbox",
        "arrival-1",
        json!({"id": "arrival-1", "text": "an owner prompt during the relaunch",
               "send_kind": "ordinary",
               "queued_at": agent_queue::queue::unix_seconds() - 100.0}),
    );
    fixture.client.runs.lock().unwrap().clear();

    // The dry plan blocks and the real bare revive refuses, in the
    // strict fence's own words, and neither types or queues a
    // generic teaching beside the brief.
    let plan = fixture
        .manager()
        .revive("mu-worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let reason = plan["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("interrupted replace"), "{plan}");
    assert!(reason.contains("agentctl replace mu-worker"), "{plan}");
    assert!(reason.contains("--brief-inspected"), "{plan}");
    assert!(
        plan["notes"].to_string().contains("handoff is still owed"),
        "{plan}"
    );
    let error = fixture
        .manager()
        .revive("mu-worker", false, None, TIMEOUT)
        .unwrap_err();
    let error = error.to_string();
    assert!(error.contains("interrupted replace"), "{error}");
    assert!(error.contains("agentctl replace mu-worker"), "{error}");
    assert!(error.contains("--brief-inspected"), "{error}");
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert!(
        runs.is_empty(),
        "a refused bare revive typed something: {runs:?}"
    );
    assert!(
        queue.join("inbox/arrival-1.json").is_file(),
        "the arrival moved behind a refusal: {:?}",
        queue_ids(&queue)
    );
    assert!(
        !queue_ids(&queue)
            .iter()
            .any(|id| id.starts_with("orientation-")),
        "a generic teaching stands beside the brief: {:?}",
        queue_ids(&queue)
    );

    // The replace rerun owns the restart journal, so it finishes
    // the revive and the handoff in one run. The journal's brief
    // is the teaching, under the new name and exactly once, and
    // its barrier puts the arrival behind it however old the
    // arrival's timestamp is.
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["name"], "cl-parser", "{result}");
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(result["replace"]["brief_delivered"], true, "{result}");
    let queue = fixture.root.join("registry/agents/cl-parser/queue");
    assert!(
        !queue_ids(&queue)
            .iter()
            .any(|id| id.starts_with("orientation-")),
        "a generic teaching stands beside the brief: {:?}",
        queue_ids(&queue)
    );
    let brief_id = result["replace"]["brief_message_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no brief id: {result}"));
    let copies = queue_copies(&queue, brief_id);
    assert_eq!(copies.len(), 1, "{copies:?}");
    let brief = agent::read_private_json(&copies[0]).unwrap();
    assert_eq!(brief["send_kind"], "brief", "{brief}");
    assert_eq!(
        brief["delivery_order"],
        json!({"kind": "barrier", "sequence": 0}),
        "the brief carries its own barrier: {brief}"
    );
    let runs = fixture.client.runs.lock().unwrap().clone();
    let taught: Vec<_> = runs
        .iter()
        .filter(|text| text.contains("Run agentctl orientation to read this again."))
        .collect();
    assert_eq!(taught.len(), 1, "{runs:?}");
    assert!(taught[0].contains("You are cl-parser"), "{}", taught[0]);
    let brief_at = runs
        .iter()
        .position(|text| text.contains("## Your task"))
        .unwrap_or_else(|| panic!("no brief typed: {runs:?}"));
    let arrival_at = runs
        .iter()
        .position(|text| text.contains("an owner prompt during the relaunch"))
        .unwrap_or_else(|| panic!("no arrival typed: {runs:?}"));
    assert!(brief_at < arrival_at, "the arrival typed first: {runs:?}");
}

#[test]
fn a_switch_handoff_rerun_judges_a_cancelled_or_failed_barrier() {
    // A kept journal asks for exactly this rerun, and it used to
    // build a bare result with no orientation to judge. A cancelled
    // or failed barrier let the notice deliver, the notes come back
    // empty, and the journal go over an untaught conversation.
    for settle in ["cancelled", "failed"] {
        let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
        let queue = fixture.manager().queue("worker").unwrap();
        let id = queue_ids(&queue)
            .into_iter()
            .find(|id| id.starts_with("orientation-"))
            .unwrap_or_else(|| panic!("{settle}: no teaching queued"));
        if settle == "cancelled" {
            fixture
                .manager()
                .cancel_message("worker", &id, "the operator set it aside")
                .unwrap();
        } else {
            let mut document =
                agent::read_private_json(&queue.join(format!("inbox/{id}.json"))).unwrap();
            document["delivery_error"] = json!("the paste may have been submitted");
            agent::create_private_directory(&queue.join("failed"), "test queue", true, false)
                .unwrap();
            agent::atomic_json(&queue.join(format!("failed/{id}.json")), &document).unwrap();
            fs::remove_file(queue.join(format!("inbox/{id}.json"))).unwrap();
        }
        // The operator's resume is the one write a handoff journal
        // allows beside it; a guarded save would refuse the pin.
        fixture.manager().pause("worker", false).unwrap();
        let result = fixture
            .manager()
            .harness_switch(
                "worker",
                "codex-fast",
                &after.token,
                false,
                Duration::from_secs(30),
                Duration::from_secs(30),
                true,
                false,
            )
            .unwrap();
        assert_eq!(result["orientation"]["state"], settle, "{settle}: {result}");
        assert_eq!(
            result["orientation"]["delivered"], false,
            "{settle}: {result}"
        );
        assert!(
            result["notes"].to_string().contains("not delivered"),
            "{settle}: {result}"
        );
        assert!(
            fixture
                .root
                .join("registry/.restarts")
                .join(format!("{}.json", after.token))
                .exists(),
            "{settle}: the journal stands over an untaught conversation: {result}"
        );
    }
}

#[test]
fn a_taken_brief_id_refuses_a_fresh_replace_and_a_mismatched_rerun() {
    // Any existing brief id used to count as the brief. A caller
    // reusing an id processed yesterday skipped the composed size
    // check, got the old item answered as delivered, and never
    // queued the new brief at all.
    let fixture = finished_muse("mu-worker");
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "processed",
        "brief-1",
        json!({"id": "brief-1", "text": "yesterday's prompt", "queued_at": 1.0}),
    );
    let before = fixture.manager().load("mu-worker").unwrap();
    let mut options = replace_options(&"x".repeat(agent::MAX_TYPED_PROMPT_BYTES));
    options.message_id = Some("brief-1".to_owned());
    for error in [
        fixture
            .manager()
            .replace_plan("mu-worker", &options)
            .unwrap_err(),
        fixture
            .manager()
            .replace("mu-worker", &options)
            .unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("brief-1")
                || error.to_string().contains("limit for one typed prompt"),
            "{error}"
        );
    }
    // The id alone refuses, with a brief that fits.
    let mut options = replace_options("New work");
    options.message_id = Some("brief-1".to_owned());
    let error = fixture
        .manager()
        .replace("mu-worker", &options)
        .unwrap_err();
    assert!(error.to_string().contains("already stands"), "{error}");
    assert_eq!(fixture.manager().load("mu-worker").unwrap(), before);
    assert!(
        !fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", before.token))
            .exists(),
        "a refused replace left a journal"
    );
    // A prior journal may find only its own brief standing.
    let brief = composed_brief("mu-worker", "New work");
    standing_replace_journal(
        &fixture,
        &before,
        "exited",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let error = fixture
        .manager()
        .replace("mu-worker", &options)
        .unwrap_err();
    assert!(error.to_string().contains("different prompt"), "{error}");
    assert_eq!(fixture.manager().load("mu-worker").unwrap(), before);
}

#[test]
fn a_cancelled_or_failed_brief_keeps_its_phase_and_its_journal() {
    // The rerun ignored the queue result entirely, so the carry kept
    // a settled brief, the drain didn't quarantine it, and the brief
    // check saw neither a pending id nor a drain error.
    for settle in ["cancelled", "failed"] {
        let fixture = finished_muse("mu-worker");
        let record = fixture.manager().load("mu-worker").unwrap();
        let brief = composed_brief("mu-worker", "New work");
        let journal = standing_replace_journal(
            &fixture,
            &record,
            "exited",
            "11111111-1111-4111-8111-111111111111",
            &brief,
            "New work",
            "brief-1",
        );
        let queue = fixture.manager().queue("mu-worker").unwrap();
        queue_item(
            &queue,
            settle,
            "brief-1",
            json!({"id": "brief-1", "text": brief, "queued_at": 1.0,
                   "delivery_error": "the paste may have been submitted",
                   "cancel_reason": "cancelled", "cancel_detail": "set aside by hand"}),
        );
        let result = fixture
            .manager()
            .replace("mu-worker", &replace_options("New work"))
            .unwrap();
        let notes = result["notes"].to_string();
        assert!(notes.contains("still owed"), "{settle}: {result}");
        assert!(notes.contains("--brief-inspected"), "{settle}: {result}");
        assert_eq!(
            result["replace"]["brief_delivered"], false,
            "{settle}: {result}"
        );
        let queue = fixture.manager().queue("mu-worker").unwrap();
        assert!(
            queue.join(format!("{settle}/brief-1.json")).exists(),
            "{settle}: the brief kept its phase: {:?}",
            queue_ids(&queue)
        );
        if settle == "failed" {
            let document = agent::read_private_json(&queue.join("failed/brief-1.json")).unwrap();
            assert_eq!(
                document["delivery_order"],
                json!({"kind": "barrier", "sequence": 0}),
                "a failed brief has to keep holding the queue"
            );
        }
        let _ = journal;
        assert_eq!(
            fs::read_dir(fixture.root.join("registry/.restarts"))
                .unwrap()
                .count(),
            1,
            "{settle}: the journal stands: {result}"
        );
    }
}

#[test]
fn a_handoff_rerun_clears_a_brief_a_watcher_delivered() {
    // The narrow window beside the switch's: the journal moves to
    // `handoff` before `brief_owed` is recorded, so a crash between
    // them left a quarantined brief reading as clean. The queue
    // decides now, which also means a brief delivered hours ago
    // doesn't still need `--brief-inspected`.
    let fixture = finished_muse("mu-worker");
    let options = replace_options("Fix the parser");
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(
        result["notes"].to_string().contains("still owed"),
        "{result}"
    );
    let id = result["replace"]["brief_message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let restarts = fixture.root.join("registry/.restarts");
    let journal = fs::read_dir(&restarts)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut document = agent::read_private_json(&journal).unwrap();
    assert_eq!(document["phase"], "handoff", "{document}");
    document["replace"]
        .as_object_mut()
        .unwrap()
        .remove("brief_owed");
    agent::atomic_json(&journal, &document).unwrap();
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(
        result["notes"].to_string().contains("still owed"),
        "absent fields don't read as clean: {result}"
    );
    assert!(journal.exists());
    // A watcher lands it. The next rerun closes the journal on the
    // queue's word alone, with no inspection flag.
    let queue = fixture.manager().queue("mu-worker").unwrap();
    let failed = queue.join(format!("failed/{id}.json"));
    let document = agent::read_private_json(&failed).unwrap();
    agent::create_private_directory(&queue.join("processed"), "test queue", true, false).unwrap();
    agent::atomic_json(&queue.join(format!("processed/{id}.json")), &document).unwrap();
    fs::remove_file(&failed).unwrap();
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(result["replace"]["brief_delivered"], true, "{result}");
    assert!(!journal.exists(), "the delivered brief closed its journal");
}

#[test]
fn a_legacy_replace_takes_a_barrier_or_names_its_gap() {
    // An older build's brief carries no orientation anywhere. One
    // that hasn't been delivered can still take a teaching barrier
    // in front of it; one that has can't, and the result says so in
    // words instead of leaving the gap unnamed.
    let fixture = finished_muse_to_claude("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let brief = "[from coordinator via agentctl]\n[agentctl replace] You are mu-worker, \
                 starting a fresh session.\n\n## Your task\n\nNew work"
        .to_owned();
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "exited",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let mut document = agent::read_private_json(&journal).unwrap();
    document["harness_switch"]["profile"] = json!("claude-fast");
    document["harness_switch"]["harness"] = json!("claude");
    agent::atomic_json(&journal, &document).unwrap();
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "inbox",
        "brief-1",
        json!({"id": "brief-1", "text": brief,
               "queued_at": agent_queue::queue::unix_seconds() - 100.0}),
    );
    let mut options = replace_options("New work");
    options.profile = Some("claude-fast".to_owned());
    // The crash fell after the exit, so the old harness is gone
    // and only its journal and queue stand.
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .custom_alive
        .store(false, std::sync::atomic::Ordering::Relaxed);
    fixture.client.runs.lock().unwrap().clear();
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(result["replace"]["orientation_gap"].is_null(), "{result}");
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    let runs = fixture.client.runs.lock().unwrap().clone();
    let teaching = runs
        .iter()
        .position(|text| text.contains("Run agentctl orientation to read this again."))
        .unwrap_or_else(|| panic!("no teaching typed: {runs:?}"));
    let brief_at = runs
        .iter()
        .position(|text| text.contains("## Your task"))
        .unwrap_or_else(|| panic!("no brief typed: {runs:?}"));
    assert!(teaching < brief_at, "the barrier didn't lead: {runs:?}");
    let stored = agent::read_private_json(&queue.join("processed/brief-1.json")).unwrap();
    assert_eq!(
        stored["delivery_order"],
        json!({"kind": "barrier", "sequence": 1})
    );

    // Delivered already, at the handoff: no barrier can go in front
    // of it, so the journal closes and the gap is named.
    let fixture = finished_muse("mu-worker");
    let options = replace_options("Fix the parser");
    fixture.manager().replace("mu-worker", &options).unwrap();
    let record = fixture.manager().load("mu-worker").unwrap();
    let restarts = fixture.root.join("registry/.restarts");
    let _ = fs::remove_dir_all(&restarts);
    let brief = "[from coordinator via agentctl]\n[agentctl replace] You are mu-worker.\n\n\
                 ## Your task\n\nFix the parser"
        .to_owned();
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "handoff",
        "22222222-2222-4222-8222-222222222222",
        &brief,
        "Fix the parser",
        "brief-legacy",
    );
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "processed",
        "brief-legacy",
        json!({"id": "brief-legacy", "text": brief, "queued_at": 1.0}),
    );
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(
        result["orientation_gap"]
            .as_str()
            .is_some_and(|gap| gap.contains("finished untaught")),
        "{result}"
    );
    assert!(
        result["warnings"].to_string().contains("finished untaught"),
        "{result}"
    );
    assert_eq!(
        result["replace"]["orientation_gap"],
        result["orientation_gap"]
    );
    assert!(
        !queue_ids(&queue)
            .iter()
            .any(|id| id.starts_with("orientation-")),
        "no late barrier pretends the brief was taught: {:?}",
        queue_ids(&queue)
    );
    assert!(!journal.exists());
}

#[test]
fn a_prior_oversized_journal_names_its_phase_honestly() {
    // `exiting` is written before the exit is typed and a dead lane
    // never exits at all, so neither phase may claim the harness
    // hasn't exited. The later phases can say it has.
    for phase in ["planned", "exiting", "exited", "handoff"] {
        let fixture = finished_muse("mu-worker");
        let record = fixture.manager().load("mu-worker").unwrap();
        let task = "x".repeat(agent::MAX_TYPED_PROMPT_BYTES);
        let brief = composed_brief("mu-worker", &task);
        standing_replace_journal(
            &fixture,
            &record,
            phase,
            "11111111-1111-4111-8111-111111111111",
            &brief,
            &task,
            "brief-1",
        );
        let error = fixture
            .manager()
            .replace("mu-worker", &replace_options(&task))
            .unwrap_err()
            .to_string();
        assert!(error.contains("can never be queued"), "{phase}: {error}");
        if matches!(phase, "planned" | "exiting") {
            assert!(
                error.contains("doesn't prove whether the old harness has exited"),
                "{phase}: {error}"
            );
            assert!(!error.contains("session hasn't exited"), "{phase}: {error}");
        } else {
            assert!(error.contains("already exited"), "{phase}: {error}");
        }
        assert_eq!(
            fixture.manager().load("mu-worker").unwrap(),
            record,
            "{phase}"
        );
    }
    // A fresh oversized replace is the caller's usage error, as an
    // oversized send's is; a standing journal's brief is state.
    let fixture = finished_muse("mu-worker");
    let options = replace_options(&"x".repeat(agent::MAX_TYPED_PROMPT_BYTES));
    assert!(fixture
        .manager()
        .replace_prompt_usage_refusal("mu-worker", &options, false)
        .is_some_and(|refusal| refusal.contains("limit for one typed prompt")));
    let record = fixture.manager().load("mu-worker").unwrap();
    standing_replace_journal(
        &fixture,
        &record,
        "exited",
        "11111111-1111-4111-8111-111111111111",
        "brief",
        &options.brief,
        "brief-1",
    );
    assert_eq!(
        fixture
            .manager()
            .replace_prompt_usage_refusal("mu-worker", &options, false),
        None
    );
}

#[test]
fn a_handoff_rerun_queues_a_brief_no_queue_holds() {
    // The journal still has the brief's exact text, so a copy that
    // never queued or didn't survive the carry queues as a barrier
    // on the rerun instead of reading as clean.
    let fixture = finished_muse("mu-worker");
    let options = replace_options("Fix the parser");
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    let id = result["replace"]["brief_message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let queue = fixture.manager().queue("mu-worker").unwrap();
    fs::remove_file(queue.join(format!("failed/{id}.json"))).unwrap();
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(
        result["notes"].to_string().contains("still owed"),
        "{result}"
    );
    let document = agent::read_private_json(&queue.join(format!("failed/{id}.json"))).unwrap();
    assert_eq!(
        document["delivery_order"],
        json!({"kind": "barrier", "sequence": 0}),
        "the rerun queued the brief as its barrier"
    );
    assert!(document["text"].as_str().unwrap().contains("## Your task"));
}

/// Every copy of `id` a queue holds, whatever directory it's in.
fn queue_copies(queue: &Path, id: &str) -> Vec<PathBuf> {
    let mut copies: Vec<PathBuf> = fs::read_dir(queue)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .map(|lane| lane.join(format!("{id}.json")))
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default();
    copies.sort();
    copies
}

/// Nothing carrying any of `needles` reached the pane, by either
/// transport the fake models.
fn assert_nothing_typed(fixture: &Fixture, needles: &[&str]) {
    let mut typed = fixture.client.runs.lock().unwrap().clone();
    typed.extend(
        fixture
            .client
            .literal_pastes
            .lock()
            .unwrap()
            .iter()
            .map(|(_, text)| text.clone()),
    );
    for needle in needles {
        assert!(
            !typed.iter().any(|text| text.contains(needle)),
            "{needle:?} typed past a failed barrier: {typed:?}"
        );
    }
}

fn forget_typed(fixture: &Fixture) {
    fixture.client.runs.lock().unwrap().clear();
    fixture.client.literal_pastes.lock().unwrap().clear();
}

#[test]
fn a_switch_handoff_rerun_types_nothing_behind_a_failed_barrier() {
    // The state-and-journal test above can't see the point of the
    // barrier: this rerun makes a real drain through its handoff
    // send, with an owner prompt already waiting, and that drain
    // must not type the prompt, the notice or the teaching.
    let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
    let queue = fixture.manager().queue("worker").unwrap();
    let id = queue_ids(&queue)
        .into_iter()
        .find(|id| id.starts_with("orientation-"))
        .expect("no teaching queued");
    let mut document = agent::read_private_json(&queue.join(format!("inbox/{id}.json"))).unwrap();
    document["delivery_error"] = json!("the paste may have been submitted");
    agent::create_private_directory(&queue.join("failed"), "test queue", true, false).unwrap();
    agent::atomic_json(&queue.join(format!("failed/{id}.json")), &document).unwrap();
    fs::remove_file(queue.join(format!("inbox/{id}.json"))).unwrap();
    queue_item(
        &queue,
        "inbox",
        "arrival-1",
        json!({"id": "arrival-1", "text": "an owner prompt behind the teaching",
               "queued_at": agent_queue::queue::unix_seconds() - 10.0}),
    );
    // The operator's resume is the one write a handoff journal
    // allows beside it; a guarded save would refuse the pin.
    fixture.manager().pause("worker", false).unwrap();
    forget_typed(&fixture);
    let result = fixture
        .manager()
        .harness_switch(
            "worker",
            "codex-fast",
            &after.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    assert_eq!(result["orientation"]["state"], "failed", "{result}");
    assert!(
        result["notes"]
            .to_string()
            .contains("nothing behind its barrier types first"),
        "{result}"
    );
    assert_nothing_typed(
        &fixture,
        &[
            "an owner prompt behind the teaching",
            "[agentctl harness switch]",
            "Run agentctl orientation to read this again.",
        ],
    );
    // Both wait in the inbox, held by name, and the journal stands.
    let notice = queue_ids(&queue)
        .into_iter()
        .find(|id| id.starts_with("harness-switch-"))
        .unwrap_or_else(|| panic!("no handoff notice queued: {result}"));
    for waiting in ["arrival-1", notice.as_str()] {
        assert!(
            queue.join(format!("inbox/{waiting}.json")).exists(),
            "{result}"
        );
        let held = agent::receipt(&queue, waiting).unwrap().0;
        assert_eq!(held["state"], "held", "{held}");
        assert!(
            held["reason"].as_str().unwrap_or_default().contains(&id),
            "{held}"
        );
    }
    assert!(
        fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", after.token))
            .exists(),
        "the journal stands: {result}"
    );
    // An operator's cancel is what releases it, which also proves
    // this pane would have typed all along.
    fixture
        .manager()
        .cancel_message("worker", &id, "the operator set it aside")
        .unwrap();
    fixture
        .manager()
        .drain(
            "worker",
            agent::DrainOptions {
                ready_timeout: Duration::from_secs(30),
                deliver_while_working: true,
                ..agent::DrainOptions::default()
            },
        )
        .unwrap();
    let runs = fixture.client.runs.lock().unwrap().clone();
    assert!(
        runs.iter()
            .any(|run| run.contains("an owner prompt behind the teaching")),
        "the released queue didn't type: {runs:?}"
    );
    assert!(
        runs.iter()
            .any(|run| run.contains("[agentctl harness switch]")),
        "the released notice didn't type: {runs:?}"
    );
}

#[test]
fn an_acknowledged_replace_brief_carries_and_the_handoff_rerun_never_requeues_it() {
    // Only a dated archive held this brief: an older build queued
    // it as an ordinary prompt, a drain filed it, and an ack tidied
    // the digest away. A carry that read `failed/` alone dropped a
    // brief an operator had already judged, so the switch rerun
    // found it missing and queued the task a second time, with
    // nothing holding the arrivals behind it either.
    const ACKED: &str = "failed-archive-2026-12-16";
    let fixture = finished_muse_to_claude("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let brief = composed_brief("mu-worker", "New work");
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "exited",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let mut document = agent::read_private_json(&journal).unwrap();
    document["harness_switch"]["profile"] = json!("claude-fast");
    document["harness_switch"]["harness"] = json!("claude");
    agent::atomic_json(&journal, &document).unwrap();
    let queue = fixture.manager().queue("mu-worker").unwrap();
    let failed = |id: &str, text: &str, order: Value| {
        let mut document = json!({
            "id": id, "text": text,
            "queued_at": agent_queue::queue::unix_seconds() - 3600.0,
            "delivery_attempts": 3,
            "delivery_error": "the paste may have been submitted",
        });
        if !order.is_null() {
            document["delivery_order"] = order;
        }
        queue_item(&queue, ACKED, id, document);
    };
    failed("brief-1", &brief, Value::Null);
    agent::atomic_json(
        &queue.join(format!("{ACKED}/brief-1.json.error")),
        &json!({"error": "the paste may have been submitted"}),
    )
    .unwrap();
    failed(
        "old-teach",
        "the old teaching",
        json!({"kind": "barrier", "sequence": 0}),
    );
    failed("old-failed", "an ordinary failure", Value::Null);
    let mut options = replace_options("New work");
    options.profile = Some("claude-fast".to_owned());
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("owned".to_owned());
    fixture
        .client
        .custom_alive
        .store(false, std::sync::atomic::Ordering::Relaxed);
    // The crash falls just after the carry, so an owner prompt can
    // arrive in the new queue while both journals still stand.
    super::super::revive::fail_once("queue-carried");
    assert!(fixture.manager().replace("mu-worker", &options).is_err());
    assert!(
        queue.join(format!("{ACKED}/brief-1.json")).exists(),
        "the carry dropped the acknowledged brief"
    );
    queue_item(
        &queue,
        "inbox",
        "arrival-1",
        json!({"id": "arrival-1", "text": "an owner prompt during the relaunch",
               "queued_at": agent_queue::queue::unix_seconds() - 10.0}),
    );
    forget_typed(&fixture);
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    let notes = result["notes"].to_string();
    assert!(notes.contains("still owed"), "{result}");
    assert!(
        notes.contains("its failed barrier keeps holding the queue"),
        "{result}"
    );
    assert_eq!(result["replace"]["brief_delivered"], false, "{result}");
    // One copy, in the same-named archive with its sidecar, now
    // carrying the barrier the older build didn't give it. The old
    // conversation's ordering went the fresh way, and the ordinary
    // acknowledged failure didn't come over at all.
    assert_eq!(
        queue_copies(&queue, "brief-1"),
        [queue.join(format!("{ACKED}/brief-1.json"))],
        "{result}"
    );
    let stored = agent::read_private_json(&queue.join(format!("{ACKED}/brief-1.json"))).unwrap();
    assert_eq!(
        stored["delivery_order"],
        json!({"kind": "barrier", "sequence": 0}),
        "{stored}"
    );
    assert!(queue.join(format!("{ACKED}/brief-1.json.error")).exists());
    let aside = agent::read_private_json(&queue.join("cancelled/old-teach.json")).unwrap();
    assert_eq!(aside["cancel_reason"], "superseded", "{aside}");
    assert!(queue_copies(&queue, "old-failed").is_empty(), "{result}");
    assert_nothing_typed(
        &fixture,
        &["an owner prompt during the relaunch", "## Your task"],
    );
    assert_eq!(
        agent::receipt(&queue, "arrival-1").unwrap().0["state"],
        "held"
    );
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .unwrap()
            .count(),
        1,
        "the journal stands: {result}"
    );

    // The handoff rerun that journal asks for judges the archived
    // brief where it sits. It queues no second copy, and its drain
    // types nothing behind the filing.
    forget_typed(&fixture);
    let result = fixture.manager().replace("mu-worker", &options).unwrap();
    assert!(
        result["notes"].to_string().contains("still owed"),
        "{result}"
    );
    assert_eq!(
        queue_copies(&queue, "brief-1"),
        [queue.join(format!("{ACKED}/brief-1.json"))],
        "the rerun requeued a judged brief: {result}"
    );
    assert_nothing_typed(
        &fixture,
        &["an owner prompt during the relaunch", "## Your task"],
    );
    assert_eq!(
        agent::receipt(&queue, "arrival-1").unwrap().0["state"],
        "held"
    );
    // The Rust cancel verb reaches the archived copy and releases
    // the queue, which proves the pane would have typed all along.
    fixture
        .manager()
        .cancel_message("mu-worker", "brief-1", "the operator set it aside")
        .unwrap();
    let drained = fixture
        .manager()
        .drain(
            "mu-worker",
            agent::DrainOptions {
                ready_timeout: Duration::from_secs(30),
                deliver_while_working: true,
                ..agent::DrainOptions::default()
            },
        )
        .unwrap();
    assert_eq!(drained.delivered, ["arrival-1"], "{drained:?}");
    assert_eq!(
        *fixture.client.runs.lock().unwrap(),
        ["an owner prompt during the relaunch"]
    );
}

#[test]
fn a_plain_restart_refuses_a_published_switch_journal() {
    // The review's recipe: the switch has published, its teaching
    // filed failed and an operator cancelled it, and the handoff
    // notice then delivered on the rerun. The journal at
    // `.restarts/<new-token>.json` is the only record that the fresh
    // conversation wasn't taught, and a plain restart used to
    // overwrite it at `planned` and remove it on success, because
    // the fence compared harnesses the switch had already made equal.
    let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
    let queue = fixture.manager().queue("worker").unwrap();
    let id = queue_ids(&queue)
        .into_iter()
        .find(|id| id.starts_with("orientation-"))
        .expect("no teaching queued");
    let mut document = agent::read_private_json(&queue.join(format!("inbox/{id}.json"))).unwrap();
    document["delivery_error"] = json!("the paste may have been submitted");
    agent::create_private_directory(&queue.join("failed"), "test queue", true, false).unwrap();
    agent::atomic_json(&queue.join(format!("failed/{id}.json")), &document).unwrap();
    fs::remove_file(queue.join(format!("inbox/{id}.json"))).unwrap();
    fixture
        .manager()
        .cancel_message("worker", &id, "the operator set it aside")
        .unwrap();
    // The operator's resume is the one write a handoff journal
    // allows beside it; a guarded save would refuse the pin.
    fixture.manager().pause("worker", false).unwrap();
    let result = fixture
        .manager()
        .harness_switch(
            "worker",
            "codex-fast",
            &after.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    assert!(
        result["notes"].to_string().contains("not delivered"),
        "{result}"
    );
    assert!(
        fixture
            .client
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.contains("[agentctl harness switch]")),
        "the notice didn't deliver: {result}"
    );
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", after.token));
    let owed = fs::read(&journal).expect("the owed journal stands");
    forget_typed(&fixture);
    let error = fixture
        .manager()
        .restart("worker", false, TIMEOUT, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(error.contains("--switch-profile codex-fast"), "{error}");
    assert!(error.contains("--orientation-inspected"), "{error}");
    assert_eq!(fs::read(&journal).unwrap(), owed, "the journal changed");
    assert_eq!(fixture.manager().load("worker").unwrap().token, after.token);
    assert_nothing_typed(&fixture, &["/exit"]);
}

/// The teaching a queue holds, wherever it settled.
fn teaching_id(queue: &Path) -> String {
    queue_ids(queue)
        .into_iter()
        .find(|id| id.starts_with("orientation-"))
        .expect("no teaching queued")
}

/// File one pending queue item failed, as a drain that couldn't
/// prove its paste would.
fn fail_queue_item(queue: &Path, id: &str) {
    let mut document = agent::read_private_json(&queue.join(format!("inbox/{id}.json"))).unwrap();
    document["delivery_error"] = json!("the paste may have been submitted");
    agent::create_private_directory(&queue.join("failed"), "test queue", true, false).unwrap();
    agent::atomic_json(&queue.join(format!("failed/{id}.json")), &document).unwrap();
    fs::remove_file(queue.join(format!("inbox/{id}.json"))).unwrap();
}

fn switch_rerun(fixture: &Fixture, token: &str, inspected: bool) -> Result<Value> {
    fixture.manager().harness_switch_inspected(
        "worker",
        "codex-fast",
        token,
        false,
        Duration::from_secs(30),
        Duration::from_secs(30),
        true,
        false,
        inspected,
    )
}

/// The harness is gone and its pane with it, as a crash leaves it.
fn kill_lane(fixture: &Fixture, record: &AgentRecord) {
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture
        .client
        .started
        .store(false, std::sync::atomic::Ordering::Relaxed);
    fixture
        .client
        .custom_alive
        .store(false, std::sync::atomic::Ordering::Relaxed);
}

/// A published switch whose teaching failed and was cancelled, with
/// the notice already delivered. Only the journal still owes.
fn owed_switch() -> (Fixture, AgentRecord, PathBuf) {
    let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
    let queue = fixture.manager().queue("worker").unwrap();
    let id = teaching_id(&queue);
    fail_queue_item(&queue, &id);
    fixture
        .manager()
        .cancel_message("worker", &id, "the operator set it aside")
        .unwrap();
    // The operator's resume is the one write a handoff journal
    // allows beside it; a guarded save would refuse the pin.
    fixture.manager().pause("worker", false).unwrap();
    let result = switch_rerun(&fixture, &after.token, false).unwrap();
    assert!(
        result["notes"].to_string().contains("not delivered"),
        "{result}"
    );
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", after.token));
    assert!(journal.exists(), "{result}");
    (fixture, after, journal)
}

#[test]
fn an_inspected_switch_closes_its_journal_and_a_pending_teaching_keeps_it() {
    // The fence and the escape are one change. Fencing the
    // journal alone would turn silent loss into a wedge, since no
    // other verb may touch the lane and a rerun would keep the
    // journal over the same filing.
    let (fixture, after, journal) = owed_switch();
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(result["orientation"]["inspected"], true, "{result}");
    assert_eq!(result["orientation"]["delivered"], false, "{result}");
    assert!(!journal.exists(), "the inspected journal stands: {result}");
    let done = fixture.manager().load("worker").unwrap();
    assert!(!done.extra.contains_key("harness_switch"), "{done:?}");
    assert_eq!(done.token, after.token);
    // The lane is ordinary again, which is the point of the escape.
    let restarted = fixture
        .manager()
        .restart("worker", false, TIMEOUT, TIMEOUT)
        .unwrap();
    assert_eq!(restarted["action"], "restarted", "{restarted}");

    // A teaching nobody has answered still keeps the journal,
    // inspected or not, because a drain can land it.
    let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
    // The operator's resume is the one write a handoff journal
    // allows beside it; a guarded save would refuse the pin.
    fixture.manager().pause("worker", false).unwrap();
    *fixture.client.status.lock().unwrap() = Some("blocked".to_owned());
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert!(
        result["notes"].to_string().contains("not delivered"),
        "{result}"
    );
    assert!(
        fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", after.token))
            .exists(),
        "inspection closed a pending teaching: {result}"
    );
}

#[test]
fn every_new_plan_refuses_a_switch_journal_and_a_pending_revive_names_it() {
    // A crash just after publication leaves the switch's revive
    // journal pending beside its own journal at `exited` under the
    // old token. The pending branch used to fence nothing, so a
    // bare revive finished that journal and left the switch to
    // discover a lane it didn't relaunch; now a bare revive owns
    // its revive journal and no restart journal at all, and only
    // the switch rerun, naming exactly the journal it owns, may
    // finish the revive under it. The fence still has to hold
    // once no revive journal stands beside the switch's, too,
    // because the copy under the old token is exactly the one the
    // next restart's stale sweep used to delete, since a switch
    // journal carries `token` rather than `old_token`.
    let switch = |fixture: &Fixture, token: &str| {
        fixture.manager().harness_switch(
            "worker",
            "claude-fast",
            token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
    };
    let fixture = finished_muse_to_claude("worker");
    let before = fixture.manager().load("worker").unwrap();
    super::super::revive::fail_once("published");
    assert!(switch(&fixture, &before.token).is_err());
    // The candidate is already published, though an ordinary
    // load refuses the pending journal beside it.
    let published = fixture.manager().read_record("worker").unwrap();
    assert_ne!(published.token, before.token);
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", before.token));
    let owed = fs::read(&journal).expect("the switch journal stands under the old token");
    assert_eq!(
        agent::read_private_json(&journal).unwrap()["phase"],
        "exited"
    );
    let revive_journal = fixture
        .root
        .join(format!("registry/.revives/{}.json", before.token));
    let pending = fs::read(&revive_journal).expect("the revive journal still stands");
    forget_typed(&fixture);

    // The dry row blocks rather than promising the pending
    // revive, with the owed handoff in its notes as well as its
    // reason, since restore reads that row. The real bare revive
    // refuses in the same words, and both name the switch rerun
    // under the old token the pending journal still answers to.
    let rerun = format!(
        "rerun `agentctl restart worker --switch-profile claude-fast \
         --expected-token {}`",
        crate::subagents::token_marker(&before.token)
    );
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert_eq!(plan["transaction_phase"], "ready", "{plan}");
    let reason = plan["reason"].as_str().unwrap_or_default().to_owned();
    assert!(
        plan["notes"].to_string().contains("handoff is still owed"),
        "{plan}"
    );
    assert!(plan["notes"].to_string().contains(&rerun), "{plan}");
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    for refusal in [&reason, &error] {
        assert!(
            refusal.contains("interrupted harness switch in its exited phase"),
            "{refusal}"
        );
        assert!(refusal.contains(&rerun), "{refusal}");
        assert!(refusal.contains("--orientation-inspected"), "{refusal}");
        assert!(refusal.contains("instead of a bare revive"), "{refusal}");
    }
    assert_eq!(
        fs::read(&journal).unwrap(),
        owed,
        "the switch journal changed"
    );
    assert_eq!(
        fs::read(&revive_journal).unwrap(),
        pending,
        "a refused bare revive finished or abandoned the pending journal"
    );
    assert_eq!(
        fixture.manager().read_record("worker").unwrap().token,
        published.token
    );
    assert!(
        fixture.client.runs.lock().unwrap().is_empty()
            && fixture.client.literal_pastes.lock().unwrap().is_empty(),
        "a refused bare revive typed something"
    );

    // The switch rerun every refusal named owns both journals, so
    // it finishes the pending revive and the handoff in one run,
    // on the candidate already published rather than minting
    // another generation.
    let result = switch(&fixture, &before.token).unwrap();
    assert_eq!(result["revived"], true, "{result}");
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    assert!(!revive_journal.exists(), "{result}");
    let done = fixture.manager().load("worker").unwrap();
    assert_eq!(done.token, published.token);
    assert!(!done.extra.contains_key("harness_switch"), "{done:?}");

    // The published shape with no revive journal beside it is
    // what a crash leaves between the revive finishing and the
    // switch moving its journal under the new token. No
    // checkpoint stands in that window, so this crash falls just
    // after the queue carry and the test unlinks the revive
    // journal the finished revive would have unlinked; what
    // remains for the fence is the same live candidate beside
    // the same `exited` journal under the old token.
    let fixture = finished_muse_to_claude("worker");
    let before = fixture.manager().load("worker").unwrap();
    super::super::revive::fail_once("queue-carried");
    assert!(switch(&fixture, &before.token).is_err());
    fs::remove_file(
        fixture
            .root
            .join(format!("registry/.revives/{}.json", before.token)),
    )
    .unwrap();
    let after = fixture.manager().load("worker").unwrap();
    assert_ne!(after.token, before.token);
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", before.token));
    let owed = fs::read(&journal).expect("the switch journal stands under the old token");
    assert_eq!(
        agent::read_private_json(&journal).unwrap()["phase"],
        "exited"
    );
    forget_typed(&fixture);

    // Every path that plans a new launch, exits the lane or
    // rewrites its record refuses by name, dry plans included:
    // restore and `revive --all` act on the dry row, and a fresh
    // mark or a profile refresh used to land before the refusal.
    // The restart is the one that proves the sweep, since its
    // claim sweeps stale journals before it fences, and this
    // journal stands under another generation's name.
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted harness switch in its exited phase"),
        "{plan}"
    );
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("--switch-profile claude-fast"),
        "{plan}"
    );
    let all = fixture.manager().revive_all(true, TIMEOUT).unwrap();
    assert_eq!(all["blocked"], 1, "{all}");
    for error in [
        fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err(),
        fixture
            .manager()
            .restart("worker", false, TIMEOUT, TIMEOUT)
            .unwrap_err(),
        fixture
            .manager()
            .mark_fresh_revive("worker", "a test mark")
            .unwrap_err(),
        fixture.manager().refresh_profile("worker").unwrap_err(),
        fixture
            .manager()
            .harness_switch_plan("worker", "claude-fast", &after.token)
            .unwrap_err(),
        fixture
            .manager()
            .replace_plan("worker", &replace_options("New work"))
            .unwrap_err(),
    ] {
        assert!(
            error
                .to_string()
                .contains("interrupted harness switch in its exited phase"),
            "{error}"
        );
        assert!(
            error.to_string().contains("--switch-profile claude-fast"),
            "{error}"
        );
        assert!(
            error.to_string().contains("--orientation-inspected"),
            "{error}"
        );
    }
    assert_eq!(fs::read(&journal).unwrap(), owed, "the journal changed");
    assert_nothing_typed(&fixture, &["/exit"]);
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.token, after.token);
    assert!(
        !record.extra.contains_key("fresh_revive"),
        "a fresh mark landed behind the refusal: {record:?}"
    );
    // The rerun every refusal named finishes the handoff on the
    // lane that's already running, without reviving it again.
    let result = switch(&fixture, &after.token).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    let done = fixture.manager().load("worker").unwrap();
    assert_eq!(done.token, after.token);
    assert!(!done.extra.contains_key("harness_switch"), "{done:?}");
}

#[test]
fn a_handoff_rerun_revives_a_dead_switch_lane() {
    // The journal fenced bare revive, restart and restore, while
    // the rerun it named assumed the harness still ran and only
    // drained a dead pane. Now that rerun brings the lane back
    // under ordinary revive rules, then judges the handoff.
    let (fixture, after, journal) = owed_switch();
    kill_lane(&fixture, &after);
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    let live = fixture.manager().load("worker").unwrap();
    assert_ne!(live.token, after.token, "the dead lane wasn't revived");
    assert!(!live.extra.contains_key("harness_switch"));
}

#[test]
fn a_legacy_replace_whose_lane_dies_comes_back_on_inspection() {
    // An older build's brief needed a separate teaching, and that
    // teaching was cancelled. Once the lane died, nothing in
    // either edition could bring it back: the journal refused a
    // plain restart and a bare revive, restore went through the
    // same refusal, Python has no replace, and the replace rerun
    // wouldn't revive a handoff journal. One inspection now
    // covers the teaching and the brief together.
    let fixture = finished_muse_to_claude("worker");
    let before = fixture.manager().load("worker").unwrap();
    fixture
        .manager()
        .harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let session = "33333333-3333-4333-8333-333333333333";
    let brief = "[from coordinator via agentctl]\n[agentctl replace] You are worker, \
                 starting a fresh session.\n\n## Your task\n\nNew work"
        .to_owned();
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "handoff",
        session,
        &brief,
        "New work",
        "brief-legacy",
    );
    let queue = fixture.manager().queue("worker").unwrap();
    let teaching = {
        use sha2::Digest;
        format!(
            "orientation-{}",
            &format!("{:x}", sha2::Sha256::digest(session.as_bytes()))[..16]
        )
    };
    queue_item(
        &queue,
        "cancelled",
        &teaching,
        json!({"id": teaching, "text": "the teaching", "queued_at": 1.0,
               "delivery_order": {"kind": "barrier", "sequence": 0},
               "cancel_reason": "cancelled", "cancel_detail": "set aside by hand"}),
    );
    // Both filings settled: a pending brief would deliver on the
    // revive and close through the legacy gap instead.
    queue_item(
        &queue,
        "cancelled",
        "brief-legacy",
        json!({"id": "brief-legacy", "text": brief, "queued_at": 1.0,
               "delivery_order": {"kind": "barrier", "sequence": 1},
               "cancel_reason": "cancelled", "cancel_detail": "set aside by hand"}),
    );
    // Without inspection the cancelled teaching keeps the journal,
    // and the notes name the flag that covers the pair.
    kill_lane(&fixture, &record);
    let mut options = replace_options("New work");
    let result = fixture.manager().replace("worker", &options).unwrap();
    let live = fixture.manager().load("worker").unwrap();
    assert_ne!(
        live.token, record.token,
        "the dead lane wasn't revived: {result}"
    );
    let notes = result["notes"].to_string();
    assert!(notes.contains("not delivered"), "{result}");
    assert!(notes.contains("--brief-inspected"), "{result}");
    let journals: Vec<_> = fs::read_dir(fixture.root.join("registry/.restarts"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    assert_eq!(journals.len(), 1, "the journal stands: {result}");
    // One inspection covers both filings.
    options.brief_inspected = true;
    let result = fixture.manager().replace("worker", &options).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(result["orientation"]["inspected"], true, "{result}");
    assert!(!journal.exists());
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{result}"
    );
}

#[test]
fn a_handoff_journal_beside_a_cleared_marker_never_exits_the_lane() {
    // Success used to clear the marker before unlinking the
    // journal and ignore an unlink failure. A crash in that window
    // left a handoff journal beside a record with no marker, and
    // the rerun rebuilt a target from it and exited the live lane.
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    assert!(!record.extra.contains_key("harness_switch"));
    let brief = composed_brief("mu-worker", "New work");
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "handoff",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "processed",
        "brief-1",
        json!({"id": "brief-1", "text": brief, "queued_at": 1.0,
               "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    forget_typed(&fixture);
    let result = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    assert_eq!(
        fixture.manager().load("mu-worker").unwrap().token,
        record.token
    );
    assert_nothing_typed(&fixture, &["/exit", "## Your task"]);

    // The switch half of the same window: the journal carries the
    // facts the marker did, so the rerun teaches and notifies the
    // lane that's already running instead of refusing its own
    // harness as an indistinct pair.
    let (fixture, _before, _result, after) = switch_to_capture_slot("codex", "reported", true);
    let mut record = fixture.manager().load("worker").unwrap();
    record.extra.remove("harness_switch");
    // The crash this stands for cleared the marker as the journal's
    // owner, and the operator's resume is the one later write a
    // handoff journal allows.
    fixture.manager().save_as_owner(&record).unwrap();
    fixture.manager().pause("worker", false).unwrap();
    forget_typed(&fixture);
    let result = switch_rerun(&fixture, &after.token, false).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert_eq!(result["orientation"]["delivered"], true, "{result}");
    assert_eq!(fixture.manager().load("worker").unwrap().token, after.token);
    assert_nothing_typed(&fixture, &["/exit"]);
}

/// The `exited` copy a crash between the handoff copy and the old
/// unlink leaves, under the earlier token, as the move wrote it:
/// the same document, one phase behind.
fn crash_duplicate(fixture: &Fixture, journal: &Path, old_token: &str) -> PathBuf {
    let mut old = agent::read_private_json(journal).unwrap();
    old["phase"] = json!("exited");
    let path = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{old_token}.json"));
    agent::atomic_json(&path, &old).unwrap();
    path
}

#[test]
fn a_duplicate_switch_journal_closes_whole_on_success() {
    // A crash between the atomic handoff copy and the old unlink.
    // Success used to remove only the exact-token copy and clear
    // the marker, so the leftover `exited` copy fenced everything
    // while its own rerun couldn't even reach it past the
    // distinctness check: only a hand deletion recovered the lane.
    let (fixture, after, journal) = owed_switch();
    let old = crash_duplicate(&fixture, &journal, "oldtokenprobe123");
    forget_typed(&fixture);
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    assert!(!old.exists(), "the duplicate stands: {result}");
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{result}"
    );
    let done = fixture.manager().load("worker").unwrap();
    assert!(!done.extra.contains_key("harness_switch"), "{done:?}");
    assert_eq!(done.token, after.token);
    assert_nothing_typed(&fixture, &["/exit"]);
    // Ordinary again, which is what the leftover used to refuse.
    let restarted = fixture
        .manager()
        .restart("worker", false, TIMEOUT, TIMEOUT)
        .unwrap();
    assert_eq!(restarted["action"], "restarted", "{restarted}");
}

#[test]
fn a_duplicate_switch_journal_lets_its_rerun_revive_a_dead_lane() {
    // The claim isn't the only fence a copy has to pass. A lane
    // that died after the crash comes back through the rerun's own
    // revive, whose minting round fences strangers again, and its
    // debt amendment reads the same set; exempting the copy at the
    // claim alone would still leave the rerun refused one step in.
    let (fixture, after, journal) = owed_switch();
    let old = crash_duplicate(&fixture, &journal, "oldtokenprobe321");
    kill_lane(&fixture, &after);
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists() && !old.exists(), "{result}");
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{result}"
    );
    let live = fixture.manager().load("worker").unwrap();
    assert_ne!(live.token, after.token, "the dead lane wasn't revived");
    assert!(!live.extra.contains_key("harness_switch"), "{live:?}");
}

#[test]
fn a_second_switch_operation_is_no_crash_copy() {
    // Naming the lane isn't what earns the exemption. A journal
    // for another session is a second operation, whatever phase
    // it stands in, so the claim refuses it and success can't
    // sweep it away beside the operation it did finish.
    let (fixture, after, journal) = owed_switch();
    let mut other = agent::read_private_json(&journal).unwrap();
    other["phase"] = json!("exited");
    other["session"] = json!("another-fresh-session");
    other["harness_switch"]["session"] = json!("another-fresh-session");
    let stranger = fixture
        .root
        .join("registry/.restarts")
        .join("othertokenprobe9.json");
    agent::atomic_json(&stranger, &other).unwrap();
    let owed = fs::read(&journal).unwrap();
    let error = switch_rerun(&fixture, &after.token, true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(error.contains("doesn't own"), "{error}");
    assert_eq!(fs::read(&journal).unwrap(), owed);
    assert!(stranger.exists(), "the stranger went in a sweep");
}

#[test]
fn a_duplicate_replace_journal_never_exits_the_taught_lane_again() {
    // The replace half is worse in kind: distinctness doesn't
    // refuse a replace and no idle check runs for a prior journal,
    // so the leftover `exited` copy took the exit path and
    // replaced the live, already-taught lane a second time.
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let brief = composed_brief("mu-worker", "New work");
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "handoff",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let old = crash_duplicate(&fixture, &journal, "oldtokenprobe456");
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "processed",
        "brief-1",
        json!({"id": "brief-1", "text": brief, "queued_at": 1.0,
               "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    forget_typed(&fixture);
    let result = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists(), "{result}");
    assert!(!old.exists(), "the duplicate stands: {result}");
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{result}"
    );
    let done = fixture.manager().load("mu-worker").unwrap();
    assert_eq!(done.token, record.token);
    assert!(!done.extra.contains_key("harness_switch"), "{done:?}");
    assert_nothing_typed(&fixture, &["/exit", "## Your task"]);
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "the taught lane was ended again"
    );
}

#[test]
fn a_journal_copy_that_wont_go_leaves_the_handoff_reachable() {
    // The sweep removes duplicates first and this run's journal
    // last, so a copy that won't go leaves the exact-token handoff
    // and the marker standing for the rerun the note names, rather
    // than manufacturing the leftover-alone shape on its own.
    use std::os::unix::fs::PermissionsExt as _;
    let (fixture, after, journal) = owed_switch();
    let old = crash_duplicate(&fixture, &journal, "oldtokenprobe789");
    let directory = fixture.root.join("registry/.restarts");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
    let result = switch_rerun(&fixture, &after.token, true);
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let result = result.unwrap();
    assert!(
        result["notes"]
            .to_string()
            .contains("journals couldn't all be removed"),
        "{result}"
    );
    assert!(journal.exists() && old.exists(), "{result}");
    assert!(
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .extra
            .contains_key("harness_switch"),
        "the marker went beside journals that stand"
    );
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists() && !old.exists(), "{result}");
}

/// The token the replace started under, before its first revive
/// minted the live one and the handoff move copied the journal
/// under that live token.
const HANDOFF_ORIGINAL_TOKEN: &str = "1798000000000000000-1111111";

/// A handoff as a real replace leaves it, rather than the tidier
/// shape a journal written straight under the live record makes:
/// the journal stands at the live token's path while the document
/// still names the original token and its record, the severing
/// departure that first relaunch settled rides in the document,
/// and the live record carries the marker unless success already
/// cleared it. The token gap is the whole point, since a revive
/// the handoff rerun starts carries the live token as its old
/// token and can't be matched against the document's.
fn realistic_handoff(marker: bool) -> (Fixture, AgentRecord, PathBuf) {
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    let brief = composed_brief("mu-worker", "New work");
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "handoff",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let mut document = agent::read_private_json(&journal).unwrap();
    document["token"] = json!(HANDOFF_ORIGINAL_TOKEN);
    document["old_record"]["token"] = json!(HANDOFF_ORIGINAL_TOKEN);
    document["started_at"] = json!(1.0);
    document["replace"]["departure"] = json!({
        "nonce": "1798000000000000001-1111111",
        "old_token": HANDOFF_ORIGINAL_TOKEN,
        "moved": [], "warnings": [], "unreadable": [],
    });
    agent::atomic_json(&journal, &document).unwrap();
    if marker {
        let mut record = fixture.manager().load("mu-worker").unwrap();
        record.extra.insert(
            "harness_switch".into(),
            json!({"from": "muse", "from_session": null,
                   "session": "11111111-1111-4111-8111-111111111111",
                   "profile": null, "sever_bindings": true}),
        );
        fixture.manager().save_as_owner(&record).unwrap();
    }
    let queue = fixture.manager().queue("mu-worker").unwrap();
    queue_item(
        &queue,
        "processed",
        "brief-1",
        json!({"id": "brief-1", "text": brief, "queued_at": 1.0,
               "delivery_order": {"kind": "barrier", "sequence": 0}}),
    );
    let record = fixture.manager().load("mu-worker").unwrap();
    (fixture, record, journal)
}

/// Kill the taught lane and crash the revive its handoff rerun
/// starts, at one of the revive's own checkpoints.
fn crash_handoff_revive(fixture: &Fixture, record: &AgentRecord, point: &'static str) {
    kill_lane(fixture, record);
    forget_typed(fixture);
    super::super::revive::fail_once(point);
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("injected interruption"), "{point}: {error}");
    assert!(
        fixture
            .root
            .join("registry/.revives")
            .join(format!("{}.json", record.token))
            .exists(),
        "{point}: the crash left no revive journal under the live token"
    );
}

/// The rerun every fence names finishes that revive and the
/// handoff together, and leaves no journal, marker or departure
/// standing behind it.
fn finish_crashed_handoff(fixture: &Fixture, record: &AgentRecord, label: &str) -> Value {
    // A bare revive still isn't the way back, which is what made
    // the claim's refusal a wedge rather than a detour.
    let error = fixture
        .manager()
        .revive("mu-worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted replace"), "{label}: {error}");
    let result = match fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
    {
        Ok(result) => result,
        Err(error) if error.to_string().contains("refusing another launch") => {
            // A crash at `launching` recorded no pane, so nobody can
            // prove that candidate alive or dead and no automatic
            // relaunch follows it, this operation's included. The
            // rerun reaching the revive at all is what earns the
            // operator that answer instead of the stranger refusal;
            // the explicit abandon then launches nothing, the
            // minting round after it fences the replace again, and
            // the rerun it names starts the revive afresh.
            let error = error.to_string();
            assert!(error.contains("--abandon-candidate"), "{label}: {error}");
            let error = fixture
                .manager()
                .revive_with("mu-worker", false, None, TIMEOUT, true)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("candidate was abandoned") && error.contains("interrupted replace"),
                "{label}: {error}"
            );
            fixture
                .manager()
                .replace("mu-worker", &replace_options("New work"))
                .unwrap_or_else(|error| {
                    panic!("{label}: the rerun after the abandon refused: {error}")
                })
        }
        Err(error) => panic!("{label}: the handoff rerun refused: {error}"),
    };
    assert!(
        result.get("departure").is_none(),
        "{label}: the rerun prepared a departure a handoff had already settled: {result}"
    );
    // The processed brief doesn't carry into the new queue, so the
    // handoff queues it again and the fake can't prove Muse
    // read-back (see `typed`): it quarantines as possibly
    // submitted, the journal keeps the brief it still owes in the
    // current copy alone, and an inspected rerun is the designed
    // remedy. That rerun is also what has to sweep a crash copy
    // the `brief_owed` patch left behind.
    let notes = result["notes"].to_string();
    assert!(notes.contains("--brief-inspected"), "{label}: {result}");
    let mut options = replace_options("New work");
    options.brief_inspected = true;
    let result = fixture
        .manager()
        .replace("mu-worker", &options)
        .unwrap_or_else(|error| panic!("{label}: the inspected rerun refused: {error}"));
    assert_eq!(result["notes"], json!([]), "{label}: {result}");
    assert!(
        result.get("departure").is_none(),
        "{label}: the rerun prepared a departure a handoff had already settled: {result}"
    );
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{label}: a restart journal stands: {result}"
    );
    assert!(
        !fixture
            .root
            .join("registry/.revives")
            .join(format!("{}.json", record.token))
            .exists(),
        "{label}: the revive journal stands: {result}"
    );
    assert!(
        crate::subagents::coordination::read_departures(&fixture.root.join("registry"))
            .markers
            .iter()
            .all(|marker| marker.agent != "mu-worker"),
        "{label}: a departure marker for this lane stands: {result}"
    );
    let live = fixture.manager().load("mu-worker").unwrap();
    assert_ne!(live.token, record.token, "{label}: {result}");
    assert!(
        !live.extra.contains_key("harness_switch"),
        "{label}: {live:?}"
    );
    assert_nothing_typed(fixture, &["/exit"]);
    result
}

#[test]
fn a_handoff_rerun_finishes_the_revive_its_own_crash_left() {
    // The rerun learnt to revive a lane that died after its
    // handoff journal was kept, but the claim's revive ownership
    // didn't follow it: it still asked the journal's document to
    // name the revive's old token, which only the original
    // relaunch does. The replace then refused its own revive
    // journal as a stranger's while a bare revive refused the
    // replace journal, so each refusal's own instruction led
    // straight back to the other one, at every crash point, with
    // the journal move's crash copy standing or not.
    for point in ["launching", "launched", "ready", "archived", "published"] {
        for duplicate in [true, false] {
            let label = format!("{point} duplicate={duplicate}");
            let (fixture, record, journal) = realistic_handoff(true);
            let old =
                duplicate.then(|| crash_duplicate(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN));
            crash_handoff_revive(&fixture, &record, point);
            assert!(journal.exists(), "{label}");
            assert_eq!(
                old.as_ref().map(|path| path.exists()),
                duplicate.then_some(true),
                "{label}"
            );
            finish_crashed_handoff(&fixture, &record, &label);
        }
    }
}

#[test]
fn a_switch_handoff_finishes_the_revive_its_own_crash_left() {
    // The same claim serves the switch, whose handoff a real
    // switch wrote here rather than a fixture planting it: the
    // journal stands under the token its revive minted, naming the
    // generation before it, beside the copy a crash during the
    // move could have left under that earlier token. Nothing severs
    // on this half, so no departure stands anywhere in it.
    let (fixture, after, journal) = owed_switch();
    let original = agent::read_private_json(&journal).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(original, after.token);
    let old = crash_duplicate(&fixture, &journal, &original);
    kill_lane(&fixture, &after);
    super::super::revive::fail_once("ready");
    let error = switch_rerun(&fixture, &after.token, true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("injected interruption"), "{error}");
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    let result = switch_rerun(&fixture, &after.token, true).unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(!journal.exists() && !old.exists(), "{result}");
    let live = fixture.manager().load("worker").unwrap();
    assert_ne!(live.token, after.token, "{result}");
    assert!(!live.extra.contains_key("harness_switch"), "{live:?}");
}

/// The journal one window earlier than a crash copy: the original
/// revive minted the live token and saved the marker, but a crash
/// (or the designed "landed in another pane" error, which returns
/// before the move too) kept the move from ever running. The only
/// copy therefore stands in `exited` under the original token.
/// `handoff_pending`'s second disjunct reads it as a handoff while
/// no revive stands, which is exactly the fact a crash inside the
/// rerun's revive used to erase.
fn pre_move_journal(fixture: &Fixture, journal: &Path, original: &str) -> PathBuf {
    let mut document = agent::read_private_json(journal).unwrap();
    assert_eq!(document["token"], json!(original));
    document["phase"] = json!("exited");
    let path = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{original}.json"));
    agent::atomic_json(&path, &document).unwrap();
    fs::remove_file(journal).unwrap();
    path
}

/// After a crash inside the rerun's revive, the journal already
/// stands where the next run can prove that revive its own:
/// `handoff` at the revive's old token, with the document still
/// naming the generation the operation started under.
fn assert_journal_normalized(
    fixture: &Fixture,
    record: &AgentRecord,
    original: &str,
    label: &str,
) -> PathBuf {
    let journal = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", record.token));
    let document = agent::read_private_json(&journal)
        .unwrap_or_else(|error| panic!("{label}: no journal at the record's token: {error}"));
    assert_eq!(document["phase"], json!("handoff"), "{label}: {document}");
    assert_eq!(document["token"], json!(original), "{label}: {document}");
    journal
}

#[test]
fn a_pre_move_replace_journal_finishes_the_revive_its_rerun_crashes() {
    // The rerun treats the pre-move journal as its own handoff
    // whenever the lane is dead and no revive stands, and a
    // rerun nothing crashes finishes that way. A crash
    // inside its revive flipped the shape, though: a revive now
    // stood, so the second disjunct went false, and the ownership
    // proof wants `handoff` at the live token, neither of which
    // held. The replace sent the operator to a bare revive, the
    // bare revive sent them back here, and at `ready` explicit
    // abandon wasn't a verb either. Normalizing the journal
    // before the revive carries the ownership and the departure
    // decision together, where widening ownership alone would
    // have left a severing rerun repreparing a departure its
    // handoff had already settled.
    for point in ["launching", "launched", "ready"] {
        let label = format!("pre-move replace {point}");
        let (fixture, record, journal) = realistic_handoff(true);
        let departure = agent::read_private_json(&journal).unwrap()["replace"]["departure"].clone();
        let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
        crash_handoff_revive(&fixture, &record, point);
        let journal = assert_journal_normalized(&fixture, &record, HANDOFF_ORIGINAL_TOKEN, &label);
        assert_eq!(
            agent::read_private_json(&journal).unwrap()["replace"]["departure"],
            departure,
            "{label}: the move changed the departure account"
        );
        assert!(!old.exists(), "{label}: the pre-move copy stands");
        finish_crashed_handoff(&fixture, &record, &label);
    }
}

#[test]
fn a_pre_move_switch_journal_finishes_the_revive_its_rerun_crashes() {
    // The switch half wedged identically, from a journal a real
    // switch wrote. Nothing severs here, so the departure half of
    // the normalization is the replace test's to prove; what this
    // one owes is that the same move earns the switch its own
    // revive back at every point the crash can land, the explicit
    // abandon an unproven `launching` candidate still needs
    // included.
    for point in ["launching", "launched", "ready"] {
        let label = format!("pre-move switch {point}");
        let (fixture, after, journal) = owed_switch();
        let original = agent::read_private_json(&journal).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(original, after.token, "{label}");
        let old = pre_move_journal(&fixture, &journal, &original);
        kill_lane(&fixture, &after);
        forget_typed(&fixture);
        super::super::revive::fail_once(point);
        let error = switch_rerun(&fixture, &after.token, true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("injected interruption"), "{label}: {error}");
        let journal = assert_journal_normalized(&fixture, &after, &original, &label);
        assert!(!old.exists(), "{label}: the pre-move copy stands");
        let error = fixture
            .manager()
            .revive("worker", false, None, TIMEOUT)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("interrupted harness switch"),
            "{label}: {error}"
        );
        let result = match switch_rerun(&fixture, &after.token, true) {
            Ok(result) => result,
            Err(error) if error.to_string().contains("refusing another launch") => {
                let error = error.to_string();
                assert!(error.contains("--abandon-candidate"), "{label}: {error}");
                let error = fixture
                    .manager()
                    .revive_with("worker", false, None, TIMEOUT, true)
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("candidate was abandoned")
                        && error.contains("interrupted harness switch"),
                    "{label}: {error}"
                );
                switch_rerun(&fixture, &after.token, true).unwrap_or_else(|error| {
                    panic!("{label}: the rerun after the abandon refused: {error}")
                })
            }
            Err(error) => panic!("{label}: the switch rerun refused: {error}"),
        };
        assert_eq!(result["notes"], json!([]), "{label}: {result}");
        assert!(!journal.exists() && !old.exists(), "{label}: {result}");
        assert_eq!(
            fs::read_dir(fixture.root.join("registry/.restarts"))
                .map(|entries| entries.count())
                .unwrap_or_default(),
            0,
            "{label}: a restart journal stands: {result}"
        );
        assert!(
            !fixture
                .root
                .join("registry/.revives")
                .join(format!("{}.json", after.token))
                .exists(),
            "{label}: the revive journal stands: {result}"
        );
        let live = fixture.manager().load("worker").unwrap();
        assert_ne!(live.token, after.token, "{label}: {result}");
        assert!(
            !live.extra.contains_key("harness_switch"),
            "{label}: {live:?}"
        );
        assert_nothing_typed(&fixture, &["/exit"]);
    }
}

#[test]
fn a_planted_departure_marker_clears_and_the_handoff_prepares_nobody() {
    // A departure account in the document isn't a marker on disk,
    // and the matrix only carried the account. This plants the
    // real thing for the original token, beside an unrelated
    // lane's: the pre-move rerun clears its own before the revive
    // it crashes in, a marker standing again after that crash
    // clears on the finishing rerun rather than sending it back
    // through the earlier phases' reprepare, and the other lane's
    // marker survives both. `finish_crashed_handoff` holds the
    // rest, no departure in either result included.
    use crate::subagents::coordination::{read_departures, write_departure};
    let other_token = "1798000000000000008-1111111";
    let (fixture, record, journal) = realistic_handoff(true);
    let registry = fixture.root.join("registry");
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    write_departure(&registry, "mu-worker", HANDOFF_ORIGINAL_TOKEN).unwrap();
    write_departure(&registry, "other-lane", other_token).unwrap();
    crash_handoff_revive(&fixture, &record, "ready");
    let journal = assert_journal_normalized(
        &fixture,
        &record,
        HANDOFF_ORIGINAL_TOKEN,
        "planted departure marker",
    );
    assert!(!old.exists());
    let markers: Vec<(String, String)> = read_departures(&registry)
        .markers
        .iter()
        .map(|marker| (marker.agent.clone(), marker.token.clone()))
        .collect();
    assert_eq!(
        markers,
        vec![("other-lane".to_owned(), other_token.to_owned())],
        "the crash left this lane's marker standing"
    );
    write_departure(&registry, "mu-worker", HANDOFF_ORIGINAL_TOKEN).unwrap();
    finish_crashed_handoff(&fixture, &record, "ready beside a planted departure marker");
    assert!(!journal.exists());
    let markers: Vec<(String, String)> = read_departures(&registry)
        .markers
        .iter()
        .map(|marker| (marker.agent.clone(), marker.token.clone()))
        .collect();
    assert_eq!(
        markers,
        vec![("other-lane".to_owned(), other_token.to_owned())],
        "the finishing rerun took another lane's marker, or left its own"
    );
}

#[test]
fn a_pre_move_journal_never_lands_over_another_journal() {
    // Normalizing earlier mustn't widen what the move may
    // destroy. The post-revive move wrote its destination blind,
    // which a freshly minted token made hard to reach; the
    // record's token is a path another journal can already hold,
    // so the move refuses there and both journals stand byte for
    // byte, with no revive started behind the refusal.
    let (fixture, record, journal) = realistic_handoff(true);
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    let mut other = agent::read_private_json(&old).unwrap();
    other["name"] = json!("other-lane");
    other["session"] = json!("22222222-2222-4222-8222-222222222222");
    other["harness_switch"]["session"] = json!("22222222-2222-4222-8222-222222222222");
    let destination = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{}.json", record.token));
    agent::atomic_json(&destination, &other).unwrap();
    let before = (fs::read(&old).unwrap(), fs::read(&destination).unwrap());
    kill_lane(&fixture, &record);
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("a different journal stands"), "{error}");
    assert!(error.contains("wasn't overwritten"), "{error}");
    assert_eq!(
        (fs::read(&old).unwrap(), fs::read(&destination).unwrap()),
        before
    );
    assert!(
        !fixture
            .root
            .join("registry/.revives")
            .join(format!("{}.json", record.token))
            .exists(),
        "a revive started behind the refusal"
    );
}

#[test]
fn a_pre_move_duplicate_and_a_nested_handoff_finish_and_strangers_refuse() {
    // The shapes around the pre-move matrix. A same-operation copy
    // under a third token is still a copy, so normalization and
    // success sweep it with the rest; a journal already in
    // `handoff` under the token a finished revive replaced — a
    // crash between that revive and its move, one handoff later —
    // normalizes the same way, because the phase alone was never
    // the proof. The no-crash controls prove the rerun really
    // treats both as its own handoff, dead or alive, and a second
    // operation beside a pre-move journal refuses at the claim
    // with every journal byte for byte and no normalization behind
    // the refusal.
    let (fixture, record, journal) = realistic_handoff(true);
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    let duplicate = crash_duplicate(&fixture, &old, "1798000000000000003-1111111");
    crash_handoff_revive(&fixture, &record, "ready");
    assert_journal_normalized(
        &fixture,
        &record,
        HANDOFF_ORIGINAL_TOKEN,
        "pre-move duplicate",
    );
    assert!(duplicate.exists() && !old.exists());
    finish_crashed_handoff(&fixture, &record, "pre-move duplicate");
    assert!(!duplicate.exists());

    let (fixture, record, journal) = realistic_handoff(true);
    let nested = fixture
        .root
        .join("registry/.restarts")
        .join(format!("{HANDOFF_ORIGINAL_TOKEN}.json"));
    fs::rename(&journal, &nested).unwrap();
    assert_eq!(
        agent::read_private_json(&nested).unwrap()["phase"],
        json!("handoff")
    );
    crash_handoff_revive(&fixture, &record, "ready");
    assert_journal_normalized(&fixture, &record, HANDOFF_ORIGINAL_TOKEN, "nested handoff");
    assert!(!nested.exists());
    finish_crashed_handoff(&fixture, &record, "nested handoff");

    // Dead with no crash, the pre-move rerun finishes straight
    // through; alive, it normalizes and does only the handoff, so
    // the token a revive minted stands.
    let (fixture, record, journal) = realistic_handoff(true);
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    kill_lane(&fixture, &record);
    forget_typed(&fixture);
    finish_crashed_handoff(&fixture, &record, "pre-move control");
    assert!(!old.exists());
    let (fixture, record, journal) = realistic_handoff(true);
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    let result = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap();
    assert!(!old.exists(), "{result}");
    assert_eq!(
        fs::read_dir(fixture.root.join("registry/.restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "a live pre-move handoff left a journal: {result}"
    );
    assert_eq!(
        fixture.manager().load("mu-worker").unwrap().token,
        record.token
    );

    let (fixture, record, journal) = realistic_handoff(true);
    let old = pre_move_journal(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    let mut other = agent::read_private_json(&old).unwrap();
    other["session"] = json!("22222222-2222-4222-8222-222222222222");
    other["harness_switch"]["session"] = json!("22222222-2222-4222-8222-222222222222");
    other["started_at"] = json!(9999.0);
    let stranger = fixture
        .root
        .join("registry/.restarts/1798000000000000009-1111111.json");
    agent::atomic_json(&stranger, &other).unwrap();
    let before = (fs::read(&old).unwrap(), fs::read(&stranger).unwrap());
    kill_lane(&fixture, &record);
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("doesn't own"), "{error}");
    assert_eq!(
        (fs::read(&old).unwrap(), fs::read(&stranger).unwrap()),
        before
    );
    assert!(
        !fixture
            .root
            .join("registry/.restarts")
            .join(format!("{}.json", record.token))
            .exists(),
        "a stranger refusal normalized the journal anyway"
    );
}

#[test]
fn a_reprepared_departure_doesnt_unprove_the_crash_copy() {
    // A resume round re-prepares and patches the new nonce into
    // the current journal alone, exactly as a later handoff
    // records `brief_owed` there alone. A copy the journal move
    // left can't follow that patch, so judging the departure as
    // part of the operation's identity turned the copy into a
    // stranger in the middle of the round that owned it, and
    // every later rerun met the same patched shape at its claim.
    let (fixture, record, journal) = realistic_handoff(true);
    let old = crash_duplicate(&fixture, &journal, HANDOFF_ORIGINAL_TOKEN);
    crash_handoff_revive(&fixture, &record, "ready");
    let mut document = agent::read_private_json(&journal).unwrap();
    document["replace"]["departure"] = json!({
        "nonce": "1798000000000000002-1111111",
        "old_token": record.token,
        "moved": [{"nonce": "1798000000000000002-1111111", "reports": []}],
        "warnings": [], "unreadable": [],
    });
    agent::atomic_json(&journal, &document).unwrap();
    assert!(old.exists());
    finish_crashed_handoff(&fixture, &record, "ready with a reprepared departure");
}

#[test]
fn a_cleared_marker_handoff_still_finishes_its_crashed_revive() {
    // Success clears the marker before unlinking the journal, so
    // a crash in that window leaves a handoff beside no marker at
    // all, and the rerun already takes its facts from the journal
    // there. If the lane then dies and the rerun's revive crashes,
    // asking for the marker again would rebuild the same wedge in
    // the one window that can't produce it: the handoff phase at
    // the revive's old token is itself the proof that a target
    // was saved and a token minted.
    let (fixture, record, journal) = realistic_handoff(false);
    assert!(!record.extra.contains_key("harness_switch"));
    crash_handoff_revive(&fixture, &record, "ready");
    assert!(journal.exists());
    finish_crashed_handoff(&fixture, &record, "ready beside a cleared marker");
}

#[test]
fn a_revive_the_handoff_didnt_start_stays_a_strangers() {
    // Ownership got wider by one proved shape, not looser. A bare
    // revive that crashed before any target was saved stands
    // beside an `exited` journal naming its token, with no marker
    // to say the replace ever saved a target over it, and a
    // handoff journal that doesn't stand at the revive's old
    // token proves nothing about that revive either. Both claims
    // refuse, and neither refusal touches a journal.
    let fixture = finished_muse("mu-worker");
    let record = fixture.manager().load("mu-worker").unwrap();
    kill_lane(&fixture, &record);
    forget_typed(&fixture);
    super::super::revive::fail_once("ready");
    let error = fixture
        .manager()
        .revive("mu-worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("injected interruption"), "{error}");
    let brief = composed_brief("mu-worker", "New work");
    let journal = standing_replace_journal(
        &fixture,
        &record,
        "exited",
        "11111111-1111-4111-8111-111111111111",
        &brief,
        "New work",
        "brief-1",
    );
    let revive = fixture
        .root
        .join("registry/.revives")
        .join(format!("{}.json", record.token));
    let before = (fs::read(&journal).unwrap(), fs::read(&revive).unwrap());
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("pending revive journal"),
        "a bare revive before the target save was adopted: {error}"
    );
    assert_eq!(
        (fs::read(&journal).unwrap(), fs::read(&revive).unwrap()),
        before
    );

    // The same crash under a real handoff, with that journal then
    // standing somewhere other than the revive's old token: the
    // phase alone isn't the proof, the path is.
    let (fixture, record, journal) = realistic_handoff(true);
    crash_handoff_revive(&fixture, &record, "ready");
    let moved = fixture
        .root
        .join("registry/.restarts/1798000000000000003-1111111.json");
    fs::rename(&journal, &moved).unwrap();
    let revive = fixture
        .root
        .join("registry/.revives")
        .join(format!("{}.json", record.token));
    let before = (fs::read(&moved).unwrap(), fs::read(&revive).unwrap());
    let error = fixture
        .manager()
        .replace("mu-worker", &replace_options("New work"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("pending revive journal"),
        "a handoff away from the revive's token was adopted: {error}"
    );
    assert_eq!(
        (fs::read(&moved).unwrap(), fs::read(&revive).unwrap()),
        before
    );
}

#[test]
fn the_recovery_ladder_refuses_a_switch_journal_before_ending_anything() {
    // An unattended watcher calls the ladder, which is when
    // nobody's looking. It used to TERM the harness tree and
    // relaunch in the same pane without asking the fence, so the
    // lane came back untaught beside a journal that still stood.
    let (fixture, after, journal) = owed_switch();
    let owed = fs::read(&journal).unwrap();
    forget_typed(&fixture);
    let environments = fixture.client.environments.lock().unwrap().len();
    let error = fixture
        .manager()
        .restart_with_resume("worker")
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(
        error.contains("instead of the recovery ladder's restart"),
        "{error}"
    );
    assert!(error.contains("--orientation-inspected"), "{error}");
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "the ladder ended the harness behind its refusal"
    );
    assert_eq!(
        fixture.client.environments.lock().unwrap().len(),
        environments
    );
    assert_eq!(fs::read(&journal).unwrap(), owed);
    assert_eq!(fixture.manager().load("worker").unwrap().token, after.token);
    assert_nothing_typed(&fixture, &["/exit"]);
}

#[test]
fn a_switch_rerun_still_abandons_its_own_dead_candidate() {
    // The fence on abandonment is for a bare revive. The switch
    // that wrote the journal may abandon its own dead candidate
    // and launch again under that journal, or the rerun every
    // refusal names couldn't finish anything either.
    let fixture = finished_muse_to_claude("worker");
    let before = fixture.manager().load("worker").unwrap();
    super::super::revive::fail_once("launched");
    assert!(fixture
        .manager()
        .harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .is_err());
    let registry = fixture.root.join("registry");
    let candidate = agent::read_private_json(
        &registry
            .join(".revives")
            .join(&before.token)
            .join("new/agent.json"),
    )
    .unwrap();
    let pane = candidate["pane_id"].as_str().unwrap().to_owned();
    fixture.client.dead_panes.lock().unwrap().insert(pane);
    fixture
        .client
        .started
        .store(false, std::sync::atomic::Ordering::Relaxed);
    // A bare revive won't abandon it, in a plan or for real.
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("abandoning the interrupted revive's candidate"),
        "{plan}"
    );
    let error = fixture
        .manager()
        .revive("worker", false, None, TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted harness switch"), "{error}");
    assert!(
        registry
            .join(".revives")
            .join(format!("{}.json", before.token))
            .exists(),
        "the bare revive destroyed the attempt behind its refusal"
    );
    assert!(!registry.join(".revives/.abandoned").exists());
    // The switch's own rerun does, and finishes the handoff.
    let result = fixture
        .manager()
        .harness_switch(
            "worker",
            "claude-fast",
            &before.token,
            false,
            Duration::from_secs(30),
            Duration::from_secs(30),
            true,
            false,
        )
        .unwrap();
    assert_eq!(result["notes"], json!([]), "{result}");
    assert!(registry.join(".revives/.abandoned").is_dir(), "{result}");
    assert_eq!(
        fs::read_dir(registry.join(".restarts"))
            .map(|entries| entries.count())
            .unwrap_or_default(),
        0,
        "{result}"
    );
    let live = fixture.manager().load("worker").unwrap();
    assert_ne!(live.token, before.token);
    assert_eq!(live.harness, "claude");
    assert!(!live.extra.contains_key("harness_switch"), "{live:?}");
}

/// One standing switch or replace journal for a promote to name.
fn promote_journal(fixture: &Fixture, record: &AgentRecord, extra: Value) -> PathBuf {
    let restarts = fixture.root.join("registry/.restarts");
    agent::create_private_directory(&restarts, "test journals", false, false).unwrap();
    let path = restarts.join(format!("{}.json", record.token));
    let mut document = json!({
        "schema": "agentctl-restart/v1", "name": record.name,
        "token": record.token, "phase": "handoff", "session": "fresh-session",
        "harness_switch": {"from": "muse", "harness": record.harness,
                           "profile": "fast", "session": "fresh-session"},
    });
    if let (Some(document), Some(extra)) = (document.as_object_mut(), extra.as_object()) {
        document.extend(extra.clone());
    }
    agent::atomic_json(&path, &document).unwrap();
    path
}

#[test]
fn an_explicit_promote_refuses_a_pinned_record_and_names_the_owed_handoff() {
    // Promote launches and resumes nothing, but it rewrites the
    // record, and the journal pins those exact bytes until its
    // rerun completes. The pin wins in both shapes, and the
    // refusal names the owed handoff and that rerun rather than
    // a generic journal, since a clean promotion used to be the
    // last anyone heard of the handoff and a bare pin would be
    // no more help.
    let fixture = Fixture::new();
    fixture
        .client
        .fail_ready_once
        .store(true, Ordering::Relaxed);
    assert!(fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .is_err());
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(record.lifecycle, "launch_failed");
    let journal = promote_journal(&fixture, &record, json!({}));
    let owed = fs::read(&journal).unwrap();
    let error = fixture
        .manager()
        .promote("worker", None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("promote refused"), "{error}");
    assert!(error.contains("handoff is still owed"), "{error}");
    assert!(error.contains("--switch-profile fast"), "{error}");
    assert!(error.contains("--orientation-inspected"), "{error}");
    assert!(error.contains("instead of promoting it"), "{error}");
    assert!(error.contains("nothing was changed"), "{error}");
    assert_eq!(fs::read(&journal).unwrap(), owed);
    assert_eq!(
        fixture.manager().load("worker").unwrap().lifecycle,
        "launch_failed",
        "the refusal promoted the lane behind its journal"
    );
    // The fence keys on the journal alone, so the lane still
    // blocks a new plan by name.
    let plan = fixture
        .manager()
        .revive("worker", true, None, TIMEOUT)
        .unwrap();
    assert_eq!(plan["action"], "blocked", "{plan}");
    assert!(
        plan["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted harness switch"),
        "{plan}"
    );

    // The relay shape, beside a replace.
    let (fixture, mut record) = relay_worker();
    record.lifecycle = "launch_failed".to_owned();
    record.error = Some("timed out".to_owned());
    record.pane_reported_by_agentctl = false;
    fixture.manager().save(&record).unwrap();
    let journal = promote_journal(
        &fixture,
        &record,
        json!({"replace": {"brief": "b", "message_id": "brief-1"}}),
    );
    let owed = fs::read(&journal).unwrap();
    let error = fixture
        .manager()
        .promote("worker", Some(&record.token))
        .unwrap_err()
        .to_string();
    assert!(error.contains("promote refused"), "{error}");
    assert!(error.contains("interrupted replace"), "{error}");
    assert!(error.contains("handoff is still owed"), "{error}");
    assert!(error.contains("agentctl replace worker"), "{error}");
    assert!(error.contains("--brief-inspected"), "{error}");
    assert_eq!(fs::read(&journal).unwrap(), owed);
    assert_eq!(
        fixture.manager().load("worker").unwrap().lifecycle,
        "launch_failed"
    );
}
