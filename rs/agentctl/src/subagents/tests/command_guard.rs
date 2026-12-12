//! `#2994 fleet-command-guard-hook`: an opt-in Claude profile renders the
//! command-guard PreToolUse hook, both hooks share one file when the
//! profile is also coordinator-lean, other harnesses refuse at load, and
//! a profile without the key launches as before. The hook's decisions are
//! unit-tested in `crate::command_guard::tests`.

use super::*;

fn write_profiles(fixture: &Fixture, profiles: &Value) -> PathBuf {
    if !fixture.root.join(".git").exists() {
        assert!(std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .arg(&fixture.root)
            .status()
            .unwrap()
            .success());
        fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    }
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    let path = directory.join("profiles.json");
    agent::atomic_json(
        &path,
        &json!({"schema": "agentctl-profiles/v1", "profiles": profiles}),
    )
    .unwrap();
    path
}

fn start(fixture: &Fixture, profile: &str, argv: &[&str]) {
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                profile: Some(profile.to_owned()),
                harness: "claude".to_owned(),
                harness_args: argv.iter().map(|item| (*item).to_owned()).collect(),
                ..StartOptions::default()
            },
        )
        .unwrap();
}

fn hooks(path: &Path) -> Vec<String> {
    let rendered: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    rendered["hooks"]["PreToolUse"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["hooks"][0]["command"].as_str().unwrap().to_owned())
        .collect()
}

fn settings_arguments(arguments: &[String]) -> Vec<&String> {
    arguments
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| &pair[1])
        .collect()
}

#[test]
fn a_guarded_profile_renders_its_hook_and_status_names_it() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"],
            "command_guard": true,
        }}),
    );
    start(&fixture, "guarded", &["--dangerously-skip-permissions"]);
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    assert_eq!(
        settings_arguments(&record.arguments),
        vec![&settings.display().to_string()]
    );
    assert!(
        !record.arguments.contains(&"--strict-mcp-config".to_owned()),
        "the guard implies no MCP rendering: {:?}",
        record.arguments
    );
    let rendered = hooks(&settings);
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].contains("'command-guard-hook' '--agent' 'worker'"));
    assert_eq!(manager.status("worker").unwrap()["command_guard"], true);
    // The one relaunch renderer (revive, restart and the headless wrapper
    // launch) re-renders in place, never merging the file into itself.
    let again = manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    assert_eq!(settings_arguments(&again).len(), 1);
    assert_eq!(hooks(&settings).len(), 1);
}

#[test]
fn lean_and_guard_share_one_settings_file() {
    let fixture = Fixture::new();
    let profiles = |lean: bool| {
        let mut profile = json!({
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", "--settings", "{\"env\":{\"KEEP\":\"1\"}}"],
            "command_guard": true,
        });
        if lean {
            profile["coordinator_lean"] = json!({"lanes": ["worker-hands"]});
        }
        json!({"both": profile})
    };
    write_profiles(&fixture, &profiles(true));
    let manager = fixture.manager();
    // no_mcp_servers as the loaded lean profile declares it.
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                profile: Some("both".to_owned()),
                harness: "claude".to_owned(),
                harness_args: vec![
                    "--dangerously-skip-permissions".to_owned(),
                    "--settings".to_owned(),
                    "{\"env\":{\"KEEP\":\"1\"}}".to_owned(),
                ],
                no_mcp_servers: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    let record = manager.load("worker").unwrap();
    let lean = crate::lean::settings_path(&manager.registry, "worker");
    assert_eq!(
        settings_arguments(&record.arguments),
        vec![&lean.display().to_string()],
        "one settings file: {:?}",
        record.arguments
    );
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&lean).unwrap()).unwrap();
    assert_eq!(
        rendered["env"]["KEEP"], "1",
        "the operator's settings merge"
    );
    let rendered = hooks(&lean);
    assert_eq!(rendered.len(), 2, "{rendered:?}");
    assert!(rendered[0].contains("'lean-hook'"));
    assert!(rendered[1].contains("'command-guard-hook'"));
    // Losing lean on a relaunch moves to the guard file with only its hook:
    // the rendered lean file is recognised, never merged into itself.
    write_profiles(&fixture, &profiles(false));
    let again = manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    let guard = crate::command_guard::settings_path(&manager.registry, "worker");
    assert_eq!(
        settings_arguments(&again),
        vec![&guard.display().to_string()]
    );
    let rendered = hooks(&guard);
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].contains("'command-guard-hook'"));
}

#[test]
fn the_guard_is_opt_in_and_claude_only() {
    let fixture = Fixture::new();
    write_profiles(
        &fixture,
        &json!({"plain": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"], "command_guard": false,
        }}),
    );
    start(&fixture, "plain", &["--dangerously-skip-permissions"]);
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    assert!(settings_arguments(&record.arguments).is_empty());
    assert!(!crate::command_guard::settings_path(&manager.registry, "worker").exists());
    assert!(manager
        .status("worker")
        .unwrap()
        .get("command_guard")
        .is_none());

    for (harness, argv, guard, why) in [
        ("codex", "--yolo", json!(true), "only to harness claude"),
        ("muse", "--yolo", json!(true), "only to harness claude"),
        (
            "claude",
            "--dangerously-skip-permissions",
            json!("on"),
            "true, false, or an object",
        ),
    ] {
        let fixture = Fixture::new();
        write_profiles(
            &fixture,
            &json!({"bad": {
                "harness": harness, "mode": "interactive", "reasoning_effort": "high",
                "argv": [argv], "command_guard": guard,
            }}),
        );
        let root =
            crate::profiles::configuration_root(&fixture.root, &fixture.manager().registry, false)
                .unwrap();
        let error = crate::profiles::load_profiles(&root, false).unwrap_err();
        assert!(error.to_string().contains(why), "{harness}: {error}");
    }
}

#[test]
fn guard_only_comparison_keeps_the_strict_mcp_pin() {
    let fixture = Fixture::new();
    let registry = &fixture.manager().registry;
    let guard = crate::command_guard::settings_path(registry, "worker");
    let arguments = vec![
        "--settings".to_owned(),
        guard.display().to_string(),
        "--strict-mcp-config".to_owned(),
        "--mcp-config".to_owned(),
        "/pins/servers.json".to_owned(),
    ];
    assert_eq!(
        crate::lean::without_settings(&arguments, registry, false),
        arguments[2..]
    );
}

#[test]
fn operator_settings_survive_relaunch_restart_and_losing_the_policy() {
    // #2994: the recorded vector names the rendered file, so a relaunch
    // reads the operator's --settings from the current profile -- never
    // from empty (the same-pane restart lost them) and never stale.
    let fixture = Fixture::new();
    let profiles = |keep: &str, guard: bool| {
        json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", "--settings",
                     format!("{{\"env\":{{\"KEEP\":\"{keep}\"}}}}")],
            "command_guard": guard,
        }})
    };
    write_profiles(&fixture, &profiles("1", true));
    start(
        &fixture,
        "guarded",
        &[
            "--dangerously-skip-permissions",
            "--settings",
            "{\"env\":{\"KEEP\":\"1\"}}",
        ],
    );
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    let rendered = |path: &Path| -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    };
    assert_eq!(rendered(&settings)["env"]["KEEP"], "1");
    // The profile's operator settings move on; a relaunch of the recorded
    // (rendered) vector merges the current ones, with the hook.
    write_profiles(&fixture, &profiles("2", true));
    let again = manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    assert_eq!(
        settings_arguments(&again),
        vec![&settings.display().to_string()]
    );
    assert_eq!(rendered(&settings)["env"]["KEEP"], "2");
    assert_eq!(hooks(&settings).len(), 1);
    // The same-pane restart renders through that path before ending
    // anything; the file it leaves carries the operator's settings.
    *fixture.client.session_override.lock().unwrap() = Some((
        Some("claude".to_owned()),
        record
            .native_session
            .as_ref()
            .map(|native| native.value.clone()),
    ));
    manager.anchor("worker", false, None).unwrap();
    // The fake harness process's command line, for the re-anchor's spec.
    let pid = manager
        .load("worker")
        .unwrap()
        .harness_identity
        .unwrap()
        .pid;
    let mut line = vec!["/usr/local/bin/claude".to_owned()];
    line.extend(record.arguments.iter().cloned());
    fixture
        .client
        .command_lines
        .lock()
        .unwrap()
        .insert(pid, line);
    fs::write(&settings, "{}\n").unwrap();
    manager.restart_with_resume("worker").unwrap();
    assert_eq!(rendered(&settings)["env"]["KEEP"], "2");
    let pane = record.pane_id.clone().unwrap();
    let launches = fixture.client.launches.lock().unwrap();
    assert!(
        launches[&pane]
            .1
            .windows(2)
            .any(|pair| pair[0] == "--settings" && pair[1] == settings.display().to_string()),
        "the restart launched with the rendered settings: {:?}",
        launches[&pane].1
    );
    drop(launches);
    assert_eq!(hooks(&settings).len(), 1);
    // A profile that breaks or goes away refuses the same-pane restart
    // before anything is ended (#2994 round 2), never replaying the
    // recorded rendered vector stale.
    let launched = fixture.client.launches.lock().unwrap().clone();
    write_profiles(
        &fixture,
        &json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"], "command_guard": "on",
        }}),
    );
    let error = manager
        .restart_with_resume("worker")
        .unwrap_err()
        .to_string();
    assert!(error.contains("true, false, or an object"), "{error}");
    write_profiles(
        &fixture,
        &json!({"other": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"],
        }}),
    );
    let error = manager
        .restart_with_resume("worker")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("\"guarded\" is no longer defined"),
        "{error}"
    );
    assert_eq!(*fixture.client.launches.lock().unwrap(), launched);
    assert_eq!(rendered(&settings)["env"]["KEEP"], "2");
    // Losing the guard drops the stale rendered hooks and restores the
    // operator's current --settings.
    write_profiles(&fixture, &profiles("3", false));
    let plain = manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    assert_eq!(
        settings_arguments(&plain),
        vec![&"{\"env\":{\"KEEP\":\"3\"}}".to_owned()],
        "{plain:?}"
    );
}

#[test]
fn a_headless_profile_that_cannot_be_read_refuses_the_launch() {
    // #2994: the wrapper record carries the operator's arguments, so a
    // missing profile must not quietly drop the guard. The profile is
    // interactive, as a --mode headless start switches one (#1879).
    let fixture = Fixture::new();
    let path = write_profiles(
        &fixture,
        &json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", "--settings", "{\"env\":{\"KEEP\":\"1\"}}"],
            "command_guard": true,
        }}),
    );
    let manager = fixture.manager();
    manager
        .start_headless(
            "worker",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                arguments: vec![
                    "--dangerously-skip-permissions".to_owned(),
                    "--settings".to_owned(),
                    "{\"env\":{\"KEEP\":\"1\"}}".to_owned(),
                ],
                launch: false,
                profile: Some("guarded".to_owned()),
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    // The wrapper launch rendering keeps the operator's settings.
    let record = manager.load("worker").unwrap();
    manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(rendered["env"]["KEEP"], "1");
    assert_eq!(hooks(&settings).len(), 1);
    fs::remove_file(&path).unwrap();
    let error = manager.relaunch_headless("worker").unwrap_err().to_string();
    assert!(
        error.contains("guarded") || error.contains("profiles"),
        "{error}"
    );
}

#[test]
fn a_set_override_carries_the_operator_settings_beside_the_hook() {
    // #2994 round 2: the override replacing the profile argv is the
    // settings source, not the recorded rendered vector, and `set`'s
    // allow-list still owns what may differ -- a changed `--settings`,
    // hand-edited or left behind by a moved profile, refuses instead of
    // quietly winning or losing.
    let fixture = Fixture::new();
    let profiles = |keep: &str| {
        json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", "--settings",
                     format!("{{\"env\":{{\"KEEP\":\"{keep}\"}}}}")],
            "command_guard": true,
        }})
    };
    write_profiles(&fixture, &profiles("1"));
    start(
        &fixture,
        "guarded",
        &[
            "--dangerously-skip-permissions",
            "--settings",
            "{\"env\":{\"KEEP\":\"1\"}}",
        ],
    );
    let manager = fixture.manager();
    let mut record = manager.load("worker").unwrap();
    record.args_override = Some(vec![
        "--dangerously-skip-permissions".to_owned(),
        "--settings".to_owned(),
        "{\"env\":{\"KEEP\":\"1\"}}".to_owned(),
        "--strict-mcp-config".to_owned(),
    ]);
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    fs::write(&settings, "{}\n").unwrap();
    let mut arguments = record.arguments.clone();
    arguments.push("--strict-mcp-config".to_owned());
    let again = manager
        .render_relaunch_arguments(&record, arguments, true)
        .unwrap();
    assert_eq!(
        settings_arguments(&again),
        vec![&settings.display().to_string()]
    );
    assert!(
        again.contains(&"--strict-mcp-config".to_owned()),
        "{again:?}"
    );
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(rendered["env"]["KEEP"], "1");
    assert_eq!(hooks(&settings).len(), 1);
    // The profile's settings move on under the override: the differing
    // --settings unit is outside the allow-list, so the launch refuses.
    write_profiles(&fixture, &profiles("2"));
    let error = manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not allowed with set"), "{error}");
}

#[test]
fn configured_roots_render_into_the_hook_with_the_registered_own_folder() {
    // #2999: the profile spells absolute roots itself; the own folder
    // is the registered working directory at render time, on a
    // relaunch as at start, never an ambient cwd.
    let fixture = Fixture::new();
    let protected = fixture.root.parent().unwrap().display().to_string();
    let allowed = format!("{protected}/elsewhere");
    write_profiles(
        &fixture,
        &json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"],
            "command_guard": {"protected_roots": [protected],
                              "allowed_roots": [allowed]},
        }}),
    );
    start(&fixture, "guarded", &["--dangerously-skip-permissions"]);
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    let rendered = hooks(&settings);
    assert!(
        rendered[0].contains(&format!(
            "'--protected-root' '{protected}' '--allowed-root' '{allowed}' \
             '--own-folder' '{}'",
            record.cwd
        )),
        "{}",
        rendered[0]
    );
    assert_eq!(
        manager.status("worker").unwrap()["command_guard"],
        json!({"protected_roots": [protected], "allowed_roots": [allowed]})
    );
    manager
        .render_relaunch_arguments(&record, record.arguments.clone(), true)
        .unwrap();
    assert_eq!(hooks(&settings), rendered);
}

#[test]
fn a_slot_start_renders_the_slot_as_the_guards_own_folder() {
    // #3011: a --slot start without --cwd renders settings before the
    // slot is resolved, but the registered working directory (and so
    // the guard's own folder, #2999) is the slot, not the caller's
    // folder. The fake Herdr reports every pane at the fixture root,
    // so the slot is there and the caller is a subfolder of it.
    let fixture = Fixture::new().with_registry_name(".agentctl");
    let caller = fixture.root.join("caller");
    let project = fixture.root.join("project");
    fs::create_dir_all(&caller).unwrap();
    fs::create_dir_all(&project).unwrap();
    let protected = fixture.root.parent().unwrap().display().to_string();
    write_profiles(
        &fixture,
        &json!({"guarded": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", "--settings",
                     "{\"env\":{\"KEEP\":\"1\"}}"],
            "command_guard": {"protected_roots": [protected]},
        }}),
    );
    let executable = fake_wrkslots(&fixture.root, &fixture.root, "ok");
    fixture
        .manager()
        .start(
            "worker",
            &caller,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                profile: Some("guarded".to_owned()),
                harness: "claude".to_owned(),
                harness_args: vec![
                    "--dangerously-skip-permissions".to_owned(),
                    "--settings".to_owned(),
                    "{\"env\":{\"KEEP\":\"1\"}}".to_owned(),
                ],
                slot: Some(SlotLaunch {
                    slot: "s1".to_owned(),
                    isolation: Some("cgroup".to_owned()),
                    project: Some(project),
                    executable: Some(executable),
                    ..SlotLaunch::default()
                }),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let manager = fixture.manager();
    let record = manager.load("worker").unwrap();
    assert_eq!(
        record.cwd,
        fs::canonicalize(&fixture.root)
            .unwrap()
            .display()
            .to_string()
    );
    let settings = crate::command_guard::settings_path(&manager.registry, "worker");
    assert_eq!(
        settings_arguments(&record.arguments),
        vec![&settings.display().to_string()]
    );
    let rendered: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        rendered["env"]["KEEP"], "1",
        "the operator's settings merge"
    );
    let rendered = hooks(&settings);
    assert_eq!(rendered.len(), 1);
    assert!(
        rendered[0].contains(&format!("'--own-folder' '{}'", record.cwd)),
        "{}",
        rendered[0]
    );
}
