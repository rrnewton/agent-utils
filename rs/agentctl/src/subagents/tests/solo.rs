//! A solo login: every operation that brings an agent up refuses any other
//! agent, before it stops, creates or writes anything.

use super::*;
use crate::solo::{Solo, PRETEND};

/// Set what this thread's managers read; dropped back to off.
struct Setting;

impl Setting {
    fn agent(fixture: &Fixture, agent: &str) -> Self {
        Self::raw(Ok(Some(Solo {
            agent: agent.to_owned(),
            registry: fixture.manager().registry.clone(),
        })))
    }
    fn raw(value: std::result::Result<Option<Solo>, String>) -> Self {
        PRETEND.with(|cell| *cell.borrow_mut() = value);
        Self
    }
}

impl Drop for Setting {
    fn drop(&mut self) {
        PRETEND.with(|cell| *cell.borrow_mut() = Ok(None));
    }
}

fn files(root: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.insert(path.clone(), fs::read(&path).unwrap_or_default());
        }
    }
}

fn everything(fixture: &Fixture) -> (BTreeMap<PathBuf, Vec<u8>>, usize) {
    let mut found = BTreeMap::new();
    files(&fixture.root, &mut found);
    (found, fixture.client.runs.lock().unwrap().len())
}

fn refused_by_solo(what: &str, result: Result<Value>) {
    match result {
        Err(AgentError::Refused(text)) => {
            assert!(text.contains("this login is solo"), "{what}: {text}");
            assert!(
                text.contains("subagents inside its own session"),
                "{what}: {text}"
            );
        }
        other => panic!("{what}: {other:?}"),
    }
}

fn start(fixture: &Fixture, name: &str) -> Result<Value> {
    fixture.manager().start(
        name,
        &fixture.root,
        StartOptions {
            workspace_id: Some("workspace".to_owned()),
            harness_args: vec!["--yolo".to_owned()],
            ..StartOptions::default()
        },
    )
}

#[test]
fn no_other_agent_comes_up_and_none_is_stopped_by_the_refusal() {
    let fixture = Fixture::new();
    fixture.start(None);
    let before = everything(&fixture);
    let _solo = Setting::agent(&fixture, "only");
    let manager = fixture.manager();
    let second = Duration::from_secs(1);
    refused_by_solo("start", start(&fixture, "other"));
    refused_by_solo(
        "headless start",
        manager.start_headless(
            "other",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                launch: true,
                ..HeadlessStart::default()
            },
        ),
    );
    refused_by_solo(
        "adopt",
        manager.adopt(
            "other",
            AdoptOptions {
                pane_id: "owned".to_owned(),
                expected_workspace: "workspace".to_owned(),
                cwd: fixture.root.clone(),
                harness: "codex".to_owned(),
                session: None,
                record_edges: false,
                profile: None,
            },
        ),
    );
    refused_by_solo("revive", manager.revive("worker", false, None, second));
    refused_by_solo("restart", manager.restart("worker", false, second, second));
    assert_eq!(everything(&fixture), before, "a refusal changes nothing");
}

#[test]
fn a_headless_agent_beside_the_one_is_not_moved_into_a_new_session() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    let headless = HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        launch: false,
        ..HeadlessStart::default()
    };
    manager
        .start_headless("lead", &fixture.root, headless)
        .unwrap();
    let second = Duration::from_secs(1);
    let takeover = TakeoverOptions {
        workspace: Some("w9".to_owned()),
        interrupt: false,
        wait: second,
        claude_bin: None,
    };
    let turnover = |abort| TurnoverOptions {
        handoff_timeout: second,
        wait: second,
        interrupt: false,
        handoff_file: None,
        no_ask: true,
        abort,
    };
    let _solo = Setting::agent(&fixture, "only");
    let before = everything(&fixture);
    refused_by_solo("takeover", manager.takeover_headless("lead", &takeover));
    refused_by_solo(
        "turnover",
        manager.turnover_headless("lead", &turnover(false)),
    );
    refused_by_solo("handback", manager.handback_headless("lead", second));
    assert_eq!(everything(&fixture), before, "a refusal changes nothing");
    let aborted = format!("{:?}", manager.turnover_headless("lead", &turnover(true)));
    assert!(!aborted.contains("solo"), "an abort is allowed: {aborted}");
    // The setting came between the takeover and its tab: the mark says why no session opened.
    let mut record = manager.load("lead").unwrap();
    record.extra.get_mut("headless").unwrap()["takeover"] = json!({
        "schema": "agentctl-headless-takeover/v1", "token": "t-1", "state": "starting",
        "tab": "w9:t9", "pane": "w9:p9",
    });
    manager.save(&record).unwrap();
    let error = manager
        .run_takeover_hold("lead", "t-1", Some(Path::new("/nonexistent/claude")))
        .unwrap_err()
        .to_string();
    assert!(error.contains("this login is solo"), "{error}");
    let mark = manager.load("lead").unwrap().extra["headless"]["takeover"].clone();
    assert_eq!(mark["state"], "failed", "{mark}");
    let cause = mark["cause"].as_str().unwrap();
    assert!(cause.contains("this login is solo"), "{cause}");
}

#[test]
fn the_one_agent_starts_and_only_in_its_own_registry() {
    let fixture = Fixture::new();
    let _solo = Setting::agent(&fixture, "worker");
    start(&fixture, "worker").expect("the one agent starts");
    let elsewhere = ManagedAgents::new(&fixture.client, &fixture.root.join("second")).unwrap();
    refused_by_solo(
        "the same name elsewhere",
        elsewhere.start("worker", &fixture.root, StartOptions::default()),
    );
    let report = fixture.manager().solo_report().unwrap();
    assert_eq!(report["other_running_agents"], json!([]));
    drop(_solo);
    let _solo = Setting::agent(&fixture, "only");
    let report = fixture.manager().solo_report().unwrap();
    assert_eq!(report["other_running_agents"], json!(["worker"]));
}

#[test]
fn a_setting_nobody_can_read_refuses_every_start() {
    let fixture = Fixture::new();
    let _solo = Setting::raw(Err("machine.json is not JSON".to_owned()));
    match start(&fixture, "worker") {
        Err(AgentError::Refused(text)) => assert!(text.contains("is not JSON"), "{text}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_one_claude_agent_gets_the_hook_and_ultracode_and_loses_them_with_the_setting() {
    let fixture = Fixture::new();
    let setting = Setting::agent(&fixture, "only");
    fixture
        .manager()
        .start(
            "only",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "claude".to_owned(),
                harness_args: vec![
                    "--dangerously-skip-permissions".to_owned(),
                    "--settings".to_owned(),
                    "{\"env\":{\"KEEP\":\"1\"}}".to_owned(),
                ],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let manager = fixture.manager();
    let record = manager.load("only").unwrap();
    let ours = crate::command_guard::settings_path(&manager.registry, "only");
    let named = |arguments: &[String]| {
        arguments
            .windows(2)
            .filter(|pair| pair[0] == "--settings")
            .map(|pair| pair[1].clone())
            .collect::<Vec<_>>()
    };
    let rendered = || -> Value { serde_json::from_slice(&fs::read(&ours).unwrap()).unwrap() };
    let check = |arguments: &[String]| {
        assert_eq!(named(arguments), [ours.display().to_string()]);
        let settings = rendered();
        assert_eq!(settings["ultracode"], true);
        assert_eq!(settings["env"]["KEEP"], "1");
        let hooks = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        let command = hooks[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains("'--solo=only'"), "{command}");
    };
    check(&record.arguments);
    let relaunch = || {
        manager
            .render_relaunch_arguments(&record, record.arguments.clone(), true)
            .unwrap()
    };
    check(&relaunch());
    // Cleared: the next launch has the operator's own settings again.
    drop(setting);
    assert_eq!(named(&relaunch()), ["{\"env\":{\"KEEP\":\"1\"}}"]);
}
