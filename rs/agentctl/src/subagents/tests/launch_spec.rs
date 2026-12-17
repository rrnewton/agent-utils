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
    slot: bool,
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
    if slot {
        let mut record = fixture.manager().load("worker").unwrap();
        record.paused = true;
        fixture.manager().save(&record).unwrap();
    }
    let before = fixture.manager().load("worker").unwrap();
    let result = fixture.manager().harness_switch(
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

fn assert_switch_capture(target: &str) {
    for mode in ["reported", "held", "duplicate", "absent"] {
        let (fixture, before, result, after) = switch_to_capture(target, mode);
        assert_eq!(after.harness, target, "{mode}: {result}");
        assert_eq!(after.pane_id, before.pane_id, "{mode}");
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
    // The owed work goes away, and the named rerun finishes cleanly
    // without reviving the live harness again.
    let mut record = fixture.manager().load("worker").unwrap();
    record.paused = false;
    fixture.manager().save(&record).unwrap();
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
