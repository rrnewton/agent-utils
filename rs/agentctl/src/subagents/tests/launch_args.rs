use super::*;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A profiled interactive start, as the CLI produces it: the profile
/// names the harness, its bypass argv and its effort (#2558 matrix).
fn profiled(fixture: &Fixture, harness: &str) -> &'static str {
    let bypass = match harness {
        "claude" => "--dangerously-skip-permissions",
        "codex" => "--yolo",
        _ => "--approval-mode=never",
    };
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": {"p": {
                "harness": harness,
                "mode": "interactive",
                "argv": [bypass],
                "reasoning_effort": "high",
            }},
        }),
    )
    .unwrap();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: harness.to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec![bypass.to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    bypass
}

fn kill(fixture: &Fixture, record: &AgentRecord) {
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert(record.pane_id.clone().unwrap());
    fixture.client.started.store(false, Ordering::Relaxed);
    fixture.client.custom_alive.store(false, Ordering::Relaxed);
}

#[test]
fn matrix_profiled_set_survives_revive_per_harness() {
    // #2558 matrix: harness x profiled-interactive: start -> set -> revive,
    // asserting the launched vector (own effort form, harness prefixes).
    for harness in ["claude", "codex", "muse"] {
        let fixture = Fixture::new();
        let bypass = profiled(&fixture, harness);
        let old = fixture.manager().load("worker").unwrap();
        let added = match harness {
            "claude" => "--effort=low",
            "codex" => "--config=model_reasoning_effort=low",
            _ => "--reasoning-effort=low",
        };
        fixture
            .manager()
            .set_launch_args("worker", &LaunchArgsChange::Add(added.to_owned()))
            .unwrap();
        kill(&fixture, &old);
        fixture
            .manager()
            .revive("worker", false, Some(&old.token), TIMEOUT)
            .unwrap();
        let new = fixture.manager().load("worker").unwrap();
        assert!(
            new.arguments.iter().any(|a| a.contains("low")),
            "{harness}: {:?}",
            new.arguments
        );
        assert!(
            new.arguments.contains(&bypass.to_owned()),
            "{harness}: {:?}",
            new.arguments
        );
        match harness {
            "claude" => assert!(
                new.arguments
                    .iter()
                    .any(|a| a == "--effort" || a.starts_with("--effort=")),
                "{harness}: {:?}",
                new.arguments
            ),
            "codex" => {
                assert!(
                    !new.arguments
                        .iter()
                        .any(|a| a.contains("allow_login_shell")),
                    "{harness} without a launch env must not gain login-shell config: {:?}",
                    new.arguments
                );
                assert!(
                    new.arguments.contains(&"--no-alt-screen".to_owned()),
                    "{harness}: {:?}",
                    new.arguments
                );
                assert!(
                    new.arguments
                        .iter()
                        .any(|a| a.contains("model_reasoning_effort")),
                    "{harness}: {:?}",
                    new.arguments
                );
            }
            _ => assert!(
                new.arguments
                    .iter()
                    .any(|a| a == "--reasoning-effort" || a.starts_with("--reasoning-effort=")),
                "{harness}: {:?}",
                new.arguments
            ),
        }
        assert_eq!(new.reasoning_effort.as_deref(), Some("low"), "{harness}");
        assert_eq!(
            new.arguments
                .iter()
                .filter(|a| {
                    a.contains("model_reasoning_effort")
                        || *a == "--effort"
                        || *a == "--reasoning-effort"
                        || a.starts_with("--effort=")
                        || a.starts_with("--reasoning-effort=")
                })
                .count(),
            1,
            "{harness} effort exactly once: {:?}",
            new.arguments
        );
    }
}

#[test]
fn set_replace_and_clear_on_a_profiled_record() {
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let cfg = fixture.root.join("empty.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Replace(vec![
                "--dangerously-skip-permissions".to_owned(),
                "--strict-mcp-config".to_owned(),
                "--mcp-config".to_owned(),
                cfg.display().to_string(),
            ]),
        )
        .unwrap();
    let saved = fixture.manager().load("worker").unwrap();
    assert!(saved.arguments.contains(&"--strict-mcp-config".to_owned()));
    let cleared = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    assert_eq!(cleared["cleared"], true);
    let saved = fixture.manager().load("worker").unwrap();
    assert!(saved.args_override.is_none());
    assert!(!saved.arguments.contains(&"--strict-mcp-config".to_owned()));
}

#[test]
fn add_and_remove_arg_round_trip() {
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let cfg = fixture.root.join("a.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add("--strict-mcp-config".to_owned()),
        )
        .unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add(format!("--mcp-config={}", cfg.display())),
        )
        .unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Remove("--mcp-config".to_owned()),
        )
        .unwrap();
    let args = fixture
        .manager()
        .load("worker")
        .unwrap()
        .args_override
        .unwrap();
    assert!(!args.contains(&"--mcp-config".to_owned()), "{args:?}");
    assert!(!args.iter().any(|a| a.contains("a.json")), "{args:?}");
}

#[test]
fn set_refuses_non_listed_and_safety_arguments() {
    // #2558 policy: only the strict-MCP pin and effort may change here.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    for change in [
        LaunchArgsChange::Add("--dangerously-enable-internet-mode".to_owned()),
        LaunchArgsChange::Add("--settings=/x".to_owned()),
        LaunchArgsChange::Remove("--dangerously-skip-permissions".to_owned()),
    ] {
        let error = fixture
            .manager()
            .set_launch_args("worker", &change)
            .unwrap_err();
        assert!(error.to_string().contains("profiles.json"), "{error}");
    }
}

#[test]
fn set_args_refuses_while_a_launch_is_starting() {
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let mut record = fixture.manager().load("worker").unwrap();
    record.lifecycle = "starting".to_owned();
    fixture.manager().save(&record).unwrap();
    let error = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Add("--verbose".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("starting"), "{error}");
}

#[test]
fn an_unprofiled_record_refuses_by_name() {
    // Directive 1: no profile, no supported change; the message names
    // the agent and the next step.
    let fixture = Fixture::new();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let error = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Add("--verbose".to_owned()))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("was not started from a launch profile"),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("recreate the lane with a profile"),
        "{error}"
    );
}

#[test]
fn set_on_a_headless_record_reaches_the_relaunch_arguments() {
    // Kind (b): headless records (no launch spec) are supported.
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
    manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--effort=high".to_owned()))
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert!(
        record.arguments.iter().any(|a| a.contains("high")),
        "{:?}",
        record.arguments
    );
    let declared = crate::subagents::headless::declared_arguments(&record);
    assert!(declared.iter().any(|a| a.contains("high")), "{declared:?}");
}

#[test]
fn a_headless_record_without_user_args_refuses_add_but_accepts_replace() {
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
    let mut record = manager.load("lead").unwrap();
    record.user_args = None;
    manager.save(&record).unwrap();
    let error = manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--effort=high".to_owned()))
        .unwrap_err();
    assert!(
        error.to_string().contains("no recorded user arguments"),
        "{error}"
    );
    manager
        .set_launch_args(
            "lead",
            &LaunchArgsChange::Replace(vec![
                "--permission-mode=bypassPermissions".to_owned(),
                "--effort=high".to_owned(),
            ]),
        )
        .unwrap();
}

#[test]
fn an_older_record_without_new_fields_still_loads() {
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let record = fixture.manager().load("worker").unwrap();
    let text = serde_json::to_string(&record).unwrap();
    let mut value: Value = serde_json::from_str(&text).unwrap();
    value.as_object_mut().unwrap().remove("user_args");
    value.as_object_mut().unwrap().remove("args_override");
    let older: AgentRecord = serde_json::from_value(value).unwrap();
    assert!(older.user_args.is_none());
    assert!(older.args_override.is_none());
}

#[test]
fn headless_set_refuses_removing_the_bypass_and_wrapper_reserved_flags() {
    // MUST1: exactly start's validation, up front.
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
    for change in [
        LaunchArgsChange::Replace(vec!["--verbose".to_owned()]),
        LaunchArgsChange::Add("--print".to_owned()),
    ] {
        assert!(
            manager.set_launch_args("lead", &change).is_err(),
            "{change:?} must refuse"
        );
    }
}

#[test]
fn a_set_stamps_the_spec_so_older_binaries_refuse_it() {
    // MUST2: the override marker lives in the launch spec schema.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=high".to_owned()))
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    assert!(record.args_change.is_some());
    assert_eq!(
        record.launch_spec.as_ref().unwrap()["schema"],
        "agentctl-launch-spec/v2-set"
    );
    fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(
        record.launch_spec.as_ref().unwrap()["schema"],
        "agentctl-launch-spec/v1"
    );
}

#[test]
fn a_hand_edited_override_is_revalidated_at_relaunch() {
    // SHOULD 7 + policy: a stored override outside the allow-list
    // refuses the relaunch instead of launching as written.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let mut record = fixture.manager().load("worker").unwrap();
    record.args_override = Some(vec![
        "--permission-mode".to_owned(),
        "dontAsk".to_owned(),
        "--dangerously-skip-permissions".to_owned(),
    ]);
    fixture.manager().save(&record).unwrap();
    kill(&fixture, &record);
    let error = fixture
        .manager()
        .revive("worker", false, Some(&record.token), TIMEOUT)
        .unwrap_err();
    assert!(error.to_string().contains("profiles.json"), "{error}");
}

#[test]
fn set_refuses_a_bare_token_anywhere_in_the_vector() {
    // Round 6 MUST1: an equals-form flag owns no trailing tokens; a
    // bare token is a positional prompt or subcommand at launch.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let error = fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Replace(vec![
                "--dangerously-skip-permissions".to_owned(),
                "--effort=high".to_owned(),
                "do X".to_owned(),
            ]),
        )
        .unwrap_err();
    assert!(error.to_string().contains("not allowed"), "{error}");
}

#[test]
fn a_headless_record_without_user_args_cannot_launder_a_replace() {
    // Round 6 MUST1: the comparison base is today's launch vector, so
    // a pre-user_args headless record cannot replace its whole argv.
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
    let mut record = manager.load("lead").unwrap();
    record.user_args = None;
    manager.save(&record).unwrap();
    let error = manager
        .set_launch_args(
            "lead",
            &LaunchArgsChange::Replace(vec![
                "--permission-mode=bypassPermissions".to_owned(),
                "--settings".to_owned(),
                "/x.json".to_owned(),
            ]),
        )
        .unwrap_err();
    assert!(error.to_string().contains("profiles.json"), "{error}");
}

#[test]
fn the_stamp_survives_a_revive() {
    // Round 6 MUST4: the stamp follows the override on every rebuild.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let old = fixture.manager().load("worker").unwrap();
    fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=high".to_owned()))
        .unwrap();
    kill(&fixture, &old);
    fixture
        .manager()
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let new = fixture.manager().load("worker").unwrap();
    assert_eq!(
        new.launch_spec.as_ref().unwrap()["schema"],
        "agentctl-launch-spec/v2-set"
    );
}

#[test]
fn a_no_mcp_profile_refuses_an_mcp_change_at_set() {
    // Round 6 MUST3: set cannot undo the profile's no-MCP rendering.
    let fixture = Fixture::new();
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    let cfg = fixture.root.join("servers.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": {"quiet": {
                "harness": "claude",
                "mode": "interactive",
                "argv": ["--dangerously-skip-permissions"],
                "no_mcp_servers": true,
            }},
        }),
    )
    .unwrap();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("quiet".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let error = fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add(format!("--mcp-config={}", cfg.display())),
        )
        .unwrap_err();
    assert!(error.to_string().contains("no_mcp_servers"), "{error}");
}

fn write_launch_profiles(fixture: &Fixture, profiles: &Value) {
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    agent::create_private_directory(&directory, "test launch profiles", false, false).unwrap();
    agent::atomic_json(
        &directory.join("profiles.json"),
        &json!({"schema": "agentctl-profiles/v1", "profiles": profiles}),
    )
    .unwrap();
}

#[test]
fn clear_then_revive_renders_no_mcp() {
    let fixture = Fixture::new();
    write_launch_profiles(
        &fixture,
        &json!({"quiet": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"], "no_mcp_servers": true,
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("quiet".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                no_mcp_servers: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    manager
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap();
    manager
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    let old = manager.load("worker").unwrap();
    kill(&fixture, &old);
    manager
        .revive("worker", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let record = manager.load("worker").unwrap();
    assert!(
        record.arguments.contains(&"--strict-mcp-config".to_owned()),
        "{:?}",
        record.arguments
    );
    assert!(
        record
            .arguments
            .iter()
            .any(|argument| argument.ends_with("mcp-empty.json")),
        "{:?}",
        record.arguments
    );
}

#[test]
fn restart_with_resume_validates_before_ending_anything() {
    let fixture = Fixture::new();
    let cfg = fixture.root.join("strict.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    write_launch_profiles(
        &fixture,
        &json!({"strict": {
            "harness": "claude", "mode": "interactive",
            "argv": ["--dangerously-skip-permissions"],
            "strict_mcp_config": cfg.display().to_string(),
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("strict".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    manager
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap();
    fs::remove_file(&cfg).unwrap();
    let error = manager.restart_with_resume("worker").unwrap_err();
    assert!(error.to_string().contains("strict_mcp_config"), "{error}");
    assert!(
        fixture.client.ended.lock().unwrap().is_empty(),
        "a refused restart must not end the harness"
    );
}

#[test]
fn lean_set_then_revive_renders_lean_and_no_mcp() {
    let fixture = Fixture::new();
    write_launch_profiles(
        &fixture,
        &json!({"lean": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions"],
            "coordinator_lean": {"bash_timeout_seconds": 20, "lanes": ["lead-hands"]},
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start(
            "lead",
            &fixture.root,
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("lean".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                no_mcp_servers: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap();
    let old = manager.load("lead").unwrap();
    kill(&fixture, &old);
    manager
        .revive("lead", false, Some(&old.token), TIMEOUT)
        .unwrap();
    let record = manager.load("lead").unwrap();
    let settings = crate::lean::settings_path(&manager.registry, "lead");
    assert!(
        record
            .arguments
            .windows(2)
            .any(|pair| { pair[0] == "--settings" && pair[1] == settings.display().to_string() }),
        "{:?}",
        record.arguments
    );
    assert!(
        record.arguments.contains(&"--strict-mcp-config".to_owned()),
        "{:?}",
        record.arguments
    );
}

#[test]
fn removing_the_strict_flag_keeps_no_orphan_mcp_config() {
    // Round 9 MUST1: the resulting vector is validated, not only the
    // changed units.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let cfg = fixture.root.join("servers.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add("--strict-mcp-config".to_owned()),
        )
        .unwrap();
    fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add(format!("--mcp-config={}", cfg.display())),
        )
        .unwrap();
    let error = fixture
        .manager()
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Remove("--strict-mcp-config".to_owned()),
        )
        .unwrap_err();
    assert!(error.to_string().contains("--strict-mcp-config"), "{error}");
}

#[test]
fn clear_reverts_the_whole_effort_chain_only_from_a_set() {
    // Round 11 MUST, cases (a)-(c): a clear reverts to the effort
    // before the override's first set, only while the current effort
    // still equals what that set recorded; a clear's own log entry and
    // a later set-effort are never reverted.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let manager = fixture.manager();
    // (c) two sets, then clear: back to before the first set (none).
    manager
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap();
    manager
        .set_launch_args(
            "worker",
            &LaunchArgsChange::Add("--strict-mcp-config".to_owned()),
        )
        .unwrap();
    manager
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    let record = manager.load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort, None,
        "(c) {:?}",
        record.args_change
    );
    // (a) a second clear changes nothing.
    manager
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    let record = manager.load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort, None,
        "(a) {:?}",
        record.args_change
    );
    // (b) a set-effort after the clear survives the next clear.
    manager.set_effort("worker", "medium", false).unwrap();
    manager
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    let record = manager.load("worker").unwrap();
    assert_eq!(record.reasoning_effort.as_deref(), Some("medium"), "(b)");
}

#[test]
fn a_muse_ultra_lane_refuses_a_same_pane_restart() {
    // Round 9 MUST3 (profile ultra, no record effort): the gate
    // environment cannot be re-supplied in the same pane.
    let fixture = Fixture::new();
    write_launch_profiles(
        &fixture,
        &json!({"p": {
            "harness": "muse", "mode": "interactive", "reasoning_effort": "ultra",
            "argv": ["--approval-mode=never"],
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                harness: "muse".to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec!["--approval-mode=never".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let mut record = fixture.manager().load("worker").unwrap();
    record.reasoning_effort = None;
    fixture.manager().save(&record).unwrap();
    let error = fixture.manager().restart_with_resume("worker").unwrap_err();
    assert!(error.to_string().contains("ultra effort"), "{error}");
    assert!(
        error.to_string().contains("agentctl restart worker"),
        "{error}"
    );
    assert!(fixture.client.ended.lock().unwrap().is_empty());
}
