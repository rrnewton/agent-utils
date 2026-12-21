//! `#1216 agentctl-effort-option`: per-harness effort validation, headless launch
//! recording, live set-effort, and the record field the latency stamps read.

use super::*;

#[test]
fn effort_levels_are_checked_per_harness() {
    assert!(crate::profiles::validate_effort("claude", "high").is_ok());
    assert!(crate::profiles::validate_effort("claude", "max").is_ok());
    let refused = crate::profiles::validate_effort("claude", "ultra").unwrap_err();
    assert!(refused.to_string().contains("accepted levels"), "{refused}");
    assert!(crate::profiles::validate_effort("muse", "ultra").is_ok());
    assert!(crate::profiles::validate_effort("codex", "xhigh").is_ok());
    assert!(crate::profiles::validate_effort("codex", "max").is_ok());
    assert!(crate::profiles::validate_effort("codex", "ultra").is_ok());
    assert!(crate::profiles::validate_effort("codex", "none").is_err());
    assert!(crate::profiles::validate_effort("codex", "bogus").is_err());
    assert!(crate::profiles::validate_effort("claude", "bogus").is_err());
    assert!(crate::profiles::validate_effort("unknown", "high").is_err());
}

#[test]
fn codex_max_and_ultra_start_with_their_config_argument() {
    for level in ["max", "ultra"] {
        let fixture = Fixture::new();
        let status = fixture
            .manager()
            .start_with_reasoning_effort(
                "worker",
                &fixture.root,
                level,
                StartOptions {
                    workspace_id: Some("workspace".to_owned()),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        assert_eq!(status["reasoning_effort"], level);
        let expected = format!("model_reasoning_effort={level}");
        // Status arguments are redacted (#1937); the record proves the launch.
        let record = fixture.manager().load("worker").unwrap();
        assert!(
            record
                .arguments
                .windows(2)
                .any(|pair| pair[0].as_str() == "--config" && pair[1].as_str() == expected),
            "{status}"
        );
        assert_eq!(record.reasoning_effort.as_deref(), Some(level));
        assert!(record.launch_spec.as_ref().is_some_and(|spec| {
            spec["argv"]
                .as_array()
                .unwrap()
                .windows(2)
                .any(|pair| pair[0] == "--config" && pair[1] == expected)
        }));
    }
    // A level no harness knows is still refused, before any launch.
    let fixture = Fixture::new();
    let error = fixture
        .manager()
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "bogus",
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("unsupported reasoning effort"),
        "{error}"
    );
}

#[test]
fn effort_argument_replaces_an_earlier_setting() {
    let arguments = vec![
        "--model".to_owned(),
        "m".to_owned(),
        "--effort".to_owned(),
        "xhigh".to_owned(),
    ];
    assert_eq!(
        crate::subagents::headless::with_effort_argument(&arguments, "high"),
        vec!["--model", "m", "--effort", "high"]
    );
    let inline = vec!["--effort=max".to_owned()];
    assert_eq!(
        crate::subagents::headless::with_effort_argument(&inline, "low"),
        vec!["--effort", "low"]
    );
}

#[test]
fn headless_stop_accepts_the_printed_marker_and_refuses_a_foreign_one() {
    // #2743: the headless stop dispatch accepts the marker of its own
    // generation and refuses a foreign marker as a replacement.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    let wrong = manager
        .stop_with_options(
            "lead",
            StopOptions {
                expected_token: Some("sha256:000000000000".to_owned()),
                ..StopOptions::default()
            },
        )
        .unwrap_err();
    assert!(wrong.to_string().contains("was replaced"), "{wrong}");
    // The marker passes the dispatch check: with no wrapper ever launched,
    // the stop is recorded and the record archived.
    let stopped = manager
        .stop_with_options(
            "lead",
            StopOptions {
                expected_token: Some(crate::subagents::token_marker(&record.token)),
                ..StopOptions::default()
            },
        )
        .unwrap();
    assert_eq!(stopped["stop_recorded"], true, "{stopped}");
}

#[test]
fn headless_start_records_its_effort_and_set_effort_switches_it() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                reasoning_effort: Some("xhigh".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(record.reasoning_effort.as_deref(), Some("xhigh"));
    assert!(record
        .arguments
        .windows(2)
        .any(|pair| pair == ["--effort", "xhigh"]));

    let switched = manager.set_effort("lead", "medium", false).unwrap();
    assert_eq!(switched["effort"], "medium");
    assert_eq!(switched["previous_effort"], "xhigh");
    assert_eq!(
        manager.load("lead").unwrap().reasoning_effort.as_deref(),
        Some("medium")
    );
    // An unsupported level is refused and the record is unchanged.
    assert!(manager.set_effort("lead", "ultra", false).is_err());
    assert_eq!(
        manager.load("lead").unwrap().reasoning_effort.as_deref(),
        Some("medium")
    );
}

#[test]
fn run_headless_declared_refuses_an_agent_with_no_declared_effort() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless_declared("lead", None, None, None, None, None, terminate)
        .unwrap_err();
    assert!(
        error.to_string().contains("no reasoning effort declared"),
        "{error}"
    );
    // Declaring one on the call satisfies the rule without touching the record first.
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless_declared("lead", None, Some("ultra"), None, None, None, terminate)
        .unwrap_err();
    assert!(error.to_string().contains("accepted levels"), "{error}");
}

#[test]
fn headless_claude_start_refuses_without_the_bypass() {
    // #1822 (coordb): no headless carve-out; the same message as interactive.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let error = manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("has no permission-bypass flag: add --dangerously-skip-permissions (or --permission-mode bypassPermissions)"),
        "{error}"
    );
}

#[test]
fn headless_start_refuses_an_unsupported_effort() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let error = manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                reasoning_effort: Some("ultra".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("accepted levels"), "{error}");
}

#[test]
fn headless_start_refuses_a_harness_with_no_adapter_naming_the_matrix() {
    // #1879 E: a future harness has no headless adapter; the refusal names the matrix
    // row and changes nothing. Muse has one and is accepted.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let error = manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "a-future-harness".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("harness-support-matrix"),
        "{error}"
    );
    assert!(
        error.to_string().contains("Headless mode itself"),
        "{error}"
    );
    assert!(manager.load("lead").is_err(), "refusal changed state");
    manager
        .start_headless(
            "muse-lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    assert_eq!(manager.load("muse-lead").unwrap().harness, "muse");
}

#[test]
fn set_model_records_an_override_that_wins_and_refuses_bad_names() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
                model: Some("claude-first-1".to_owned()),
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let switched = manager.set_model("lead", "claude-second-2").unwrap();
    assert_eq!(switched["model"], "claude-second-2");
    assert_eq!(switched["previous_model"], "claude-first-1");
    let record = manager.load("lead").unwrap();
    assert_eq!(record.model_override.as_deref(), Some("claude-second-2"));
    assert_eq!(record.declared_model().as_deref(), Some("claude-second-2"));
    let status = manager.status("lead").unwrap();
    assert_eq!(status["declared_model"], "claude-second-2");
    assert_eq!(status["model_source"], "override");
    assert_eq!(status["declared_effort"], "high");
    // Bad names are refused and the record is unchanged.
    for bad in ["", "two words", "-leading-dash"] {
        assert!(manager.set_model("lead", bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        manager.load("lead").unwrap().model_override.as_deref(),
        Some("claude-second-2")
    );
    // An older record without the field still loads.
    let mut value = serde_json::to_value(&record).unwrap();
    value.as_object_mut().unwrap().remove("model_override");
    let older: AgentRecord = serde_json::from_value(value).unwrap();
    assert_eq!(older.model_override, None);
    assert_eq!(older.declared_model().as_deref(), Some("claude-first-1"));
}

#[test]
fn overrides_survive_a_profile_refresh_and_status_agrees() {
    // A profile-backed interactive agent, killed, then switched by
    // set-effort/set-model: a refresh must not revert either override.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, std::sync::atomic::Ordering::Relaxed);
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
        &json!({"schema":"agentctl-profiles/v1","profiles":{
            "claude-recovery": {"harness":"claude","mode":"interactive","model":"opus","reasoning_effort":"high",
                "argv":["--allowedTools","Read","--dangerously-skip-permissions"], "env":{}}
        }}),
    )
    .unwrap();
    let manager = fixture.manager();
    manager
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("claude-recovery".to_owned()),
                model: Some("opus".to_owned()),
                harness_args: vec![
                    "--allowedTools".to_owned(),
                    "Read".to_owned(),
                    "--dangerously-skip-permissions".to_owned(),
                ],
                ..StartOptions::default()
            },
        )
        .unwrap();
    manager.set_effort("worker", "low", false).unwrap();
    manager.set_model("worker", "claude-override-3").unwrap();
    // Kill the harness, then refresh: the profile must not revert either
    // override, and status shows declared = effective for both.
    let record = manager.load("worker").unwrap();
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
    manager.refresh_profile("worker").unwrap();
    let record = manager.load("worker").unwrap();
    assert_eq!(record.reasoning_effort.as_deref(), Some("low"));
    assert_eq!(record.model_override.as_deref(), Some("claude-override-3"));
    assert_eq!(
        record.declared_model().as_deref(),
        Some("claude-override-3")
    );
    let status = manager.status("worker").unwrap();
    assert_eq!(status["declared_effort"], "low");
    assert_eq!(status["effective_effort"], "low");
    assert_eq!(status["declared_model"], "claude-override-3");
    assert_eq!(status["model_override"], "claude-override-3");
}

#[test]
fn a_headless_codex_start_is_pending_and_approvals_refuse_it() {
    // #1233 headless-codex: a fresh lane's session is only a
    // placeholder until Codex names its thread, so no census counts it;
    // a launch without the bypass, or one asking for approvals or
    // trust, refuses before any record stands.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let bypass = "--dangerously-bypass-approvals-and-sandbox".to_owned();
    for (name, arguments) in [
        ("no-bypass", Vec::new()),
        ("trusting", vec![bypass.clone(), "--trust".to_owned()]),
        (
            "asking",
            vec![bypass.clone(), "-a".to_owned(), "on-request".to_owned()],
        ),
        // The rendered exec is judged, so a bypass another option
        // consumes as its value is no bypass (#1233 review), and an
        // attached short approval option refuses by name.
        ("eaten", vec!["--color".to_owned(), "--yolo".to_owned()]),
        ("attached", vec![bypass.clone(), "-aon-request".to_owned()]),
    ] {
        let error = manager
            .start_headless(
                name,
                &fixture.root,
                HeadlessStart {
                    harness: "codex".to_owned(),
                    arguments,
                    reasoning_effort: Some("high".to_owned()),
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("bypass") || error.contains("approvals") || error.contains("trust"),
            "{name}: {error}"
        );
        assert!(manager.load(name).is_err(), "{name} changed state");
    }
    manager
        .start_headless(
            "cx",
            &fixture.root,
            HeadlessStart {
                harness: "codex".to_owned(),
                arguments: vec![bypass],
                reasoning_effort: Some("high".to_owned()),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let record = manager.load("cx").unwrap();
    assert!(record.headless_session_pending());
    assert!(record.headless_session().is_ok());
    assert_eq!(record.recorded_headless_session(), None);
    let status = manager
        .headless_status_record_showing(&record, false, false)
        .unwrap();
    assert_eq!(status["session"], Value::Null, "{status}");
    assert_eq!(status["session_pending"], true, "{status}");
    // The control socket names the placeholder so identity checks can
    // agree on the lane; status and doctor don't print it anywhere.
    super::headless::serve_fake_wrapper(
        &manager.directory("cx").unwrap(),
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
               "session": record.headless_session().unwrap(),
               "session_pending": true, "session_unpersisted": false,
               "wrapper_pid": 4242, "running_turn": null}),
    );
    let status = manager
        .headless_status_record_showing(&record, false, false)
        .unwrap();
    assert_eq!(status["wrapper"]["session"], Value::Null, "{status}");
    assert_eq!(status["wrapper"]["session_pending"], true, "{status}");
    let (findings, detail) = manager.headless_doctor_findings(&record, None);
    assert_eq!(detail["session"], Value::Null, "{detail}");
    assert_eq!(detail["session_pending"], true, "{detail}");
    assert_eq!(detail["wrapper"]["session"], Value::Null, "{detail}");
    assert!(
        !findings.contains(&"headless-session-missing")
            && !findings.contains(&"wrapper-session-mismatch"),
        "{findings:?} {detail}"
    );

    // An unpersisted answer must name the sidecar's thread where a
    // sidecar stands (#1233 review), not any UUID a socket offers,
    // and the blocked message that follows names no placeholder.
    let placeholder = record.headless_session().unwrap();
    let thread = "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd2";
    let stranger = "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd3";
    let directory = fixture.root.join("blocked-lane");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join(crate::headless::wrapper::DISCOVERED_SESSION_FILE),
        json!({"schema": "agentctl-headless-discovered-session/v1",
               "pending_session": placeholder, "session": thread})
        .to_string(),
    )
    .unwrap();
    let answer = |session: &str| {
        json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
               "session": session, "session_pending": false,
               "session_unpersisted": true, "wrapper_pid": 4242,
               "running_turn": null})
    };
    assert!(super::headless::wrapper_serves_record(
        &record,
        &directory,
        &answer(thread)
    ));
    assert!(!super::headless::wrapper_serves_record(
        &record,
        &directory,
        &answer(stranger)
    ));
    // No sidecar is the wrapper's memory alone, which still counts.
    let bare = fixture.root.join("bare-lane");
    std::fs::create_dir_all(&bare).unwrap();
    assert!(super::headless::wrapper_serves_record(
        &record,
        &bare,
        &answer(thread)
    ));
    super::headless::serve_fake_wrapper(&directory, answer(stranger));
    let super::headless::WrapperState::Blocked(message) =
        super::headless::wrapper_state_at(&record, &directory)
    else {
        panic!("a stranger's thread didn't block");
    };
    assert!(message.contains("pending session"), "{message}");
    assert!(
        !message.contains(&placeholder),
        "the placeholder isn't a conversation: {message}"
    );
}
