use super::*;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A profiled interactive start, as the CLI produces it: the profile
/// names the harness, its bypass argv and its effort, and the record
/// starts at that effort as a CLI start records it (#2558 matrix).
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
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: harness.to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec![bypass.to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .reasoning_effort
            .as_deref(),
        Some("high"),
        "the fixture record starts at the profile's effort"
    );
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

fn effort_of(fixture: &Fixture) -> Option<String> {
    fixture.manager().load("worker").unwrap().reasoning_effort
}

fn set(fixture: &Fixture, change: LaunchArgsChange) {
    fixture
        .manager()
        .set_launch_args("worker", &change)
        .unwrap();
}

fn add(fixture: &Fixture, argument: &str) {
    set(fixture, LaunchArgsChange::Add(argument.to_owned()));
}

#[test]
fn clear_reverts_the_whole_effort_chain_only_from_a_set() {
    // Round 11 MUST, cases (a)-(c), from a record that starts at the
    // profile's effort (high): a clear reverts to the effort before the
    // override's first set, a second clear changes nothing, and a
    // set-effort after the clear survives the next clear.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    // (c) two sets, then clear: back to before the first set.
    add(&fixture, "--effort=low");
    add(&fixture, "--strict-mcp-config");
    assert_eq!(effort_of(&fixture).as_deref(), Some("low"));
    set(&fixture, LaunchArgsChange::Clear);
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"), "(c)");
    // (a) a second clear changes nothing.
    set(&fixture, LaunchArgsChange::Clear);
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"), "(a)");
    // (b) a set-effort after the clear survives the next clear.
    fixture
        .manager()
        .set_effort("worker", "medium", false)
        .unwrap();
    set(&fixture, LaunchArgsChange::Clear);
    assert_eq!(effort_of(&fixture).as_deref(), Some("medium"), "(b)");
}

#[test]
fn clear_set_clear_never_lands_on_an_effort_a_clear_logged() {
    // Round 12 MUST: set --effort=low; clear (back to high, logging low
    // as the effort before the clear); a set that does not touch effort;
    // clear. The last clear must leave the lane at high: low was never
    // asked for after the first clear.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    add(&fixture, "--effort=low");
    set(&fixture, LaunchArgsChange::Clear);
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"));
    add(&fixture, "--strict-mcp-config");
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"));
    set(&fixture, LaunchArgsChange::Clear);
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort.as_deref(),
        Some("high"),
        "{:?}",
        record.args_change
    );
}

#[test]
fn a_set_effort_during_an_override_survives_the_clear() {
    // Round 12 SHOULD 4: set --effort=low; set-effort medium while the
    // override stands; a set that does not touch effort; clear. The
    // set-effort is the operator's, so the clear keeps medium.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    add(&fixture, "--effort=low");
    fixture
        .manager()
        .set_effort("worker", "medium", false)
        .unwrap();
    add(&fixture, "--strict-mcp-config");
    set(&fixture, LaunchArgsChange::Clear);
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort.as_deref(),
        Some("medium"),
        "{:?}",
        record.args_change
    );
}

#[test]
fn a_clear_without_an_override_changes_and_logs_nothing() {
    // Round 12 MUST: a clear with no override must not leave a log entry
    // that a later clear could revert to. set-effort medium; clear (no
    // override: the record stays byte-identical); set-effort low; a set
    // that does not touch effort; clear -> low, the operator's last level.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    fixture
        .manager()
        .set_effort("worker", "medium", false)
        .unwrap();
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let before = fs::read(&path).unwrap();
    let cleared = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    assert_eq!(cleared["cleared"], false);
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "a no-op clear rewrote the record"
    );
    fixture
        .manager()
        .set_effort("worker", "low", false)
        .unwrap();
    add(&fixture, "--strict-mcp-config");
    set(&fixture, LaunchArgsChange::Clear);
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort.as_deref(),
        Some("low"),
        "{:?}",
        record.args_change
    );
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

#[test]
fn set_and_clear_leave_a_lean_lanes_live_settings_file_alone() {
    // Round 12 MUST: set computes the stored vector without lean, so it
    // never rewrites the running lane's settings file (nor rebuilds its
    // hook from the setter's executable); the next real launch renders
    // lean (lean_set_then_revive_renders_lean_and_no_mcp).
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
        .start_with_reasoning_effort(
            "lead",
            &fixture.root,
            "high",
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("lean".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned()],
                no_mcp_servers: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    // The live lane's settings file, with content no render produces.
    let settings = crate::lean::settings_path(&manager.registry, "lead");
    agent::create_private_directory(
        settings.parent().unwrap(),
        "test lean settings",
        false,
        true,
    )
    .unwrap();
    agent::atomic_json(&settings, &json!({"written-by": "the running lane"})).unwrap();
    let before = fs::read(&settings).unwrap();
    let inode = fs::metadata(&settings).unwrap().ino();
    manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap();
    assert_eq!(
        fs::read(&settings).unwrap(),
        before,
        "set rewrote the live settings file"
    );
    assert_eq!(fs::metadata(&settings).unwrap().ino(), inode);
    let ours = settings.display().to_string();
    let record = manager.load("lead").unwrap();
    assert!(
        !record.arguments.contains(&ours),
        "set stored a lean rendering: {:?}",
        record.arguments
    );
    manager
        .set_launch_args("lead", &LaunchArgsChange::Clear)
        .unwrap();
    assert_eq!(
        fs::read(&settings).unwrap(),
        before,
        "clear rewrote the live settings file"
    );
    assert_eq!(fs::metadata(&settings).unwrap().ino(), inode);
}

#[test]
fn status_and_list_redact_the_last_change_log() {
    // Round 12 MUST (#1937): args_change carries the old and new base
    // (profile argv, MCP config paths); human-facing rows redact it as
    // they redact the top-level vectors.
    // A launch value in the profile argv (secret-looking options are
    // refused at profile load, so a plain value stands in for one).
    let token = "private-prompt-2558";
    let fixture = Fixture::new();
    let cfg = fixture.root.join("private-servers-2558.json");
    write_launch_profiles(
        &fixture,
        &json!({"p": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", format!("--append-system-prompt={token}")],
        }}),
    );
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec![
                    "--dangerously-skip-permissions".to_owned(),
                    format!("--append-system-prompt={token}"),
                ],
                ..StartOptions::default()
            },
        )
        .unwrap();
    add(&fixture, "--strict-mcp-config");
    add(&fixture, &format!("--mcp-config={}", cfg.display()));
    // The stored log really carries both values (the test is not vacuous).
    let stored = manager
        .load("worker")
        .unwrap()
        .args_change
        .unwrap()
        .to_string();
    assert!(stored.contains(token), "{stored}");
    assert!(stored.contains("private-servers-2558"), "{stored}");
    let shown = manager.status("worker").unwrap();
    let listed = json!(manager.list().unwrap()).to_string();
    for text in [shown.to_string(), listed] {
        assert!(!text.contains(token), "{text}");
        assert!(!text.contains("private-servers-2558"), "{text}");
    }
    assert_eq!(
        shown["args_change"]["previous"],
        json!([
            "--dangerously-skip-permissions",
            "--append-system-prompt=<set>",
            "--strict-mcp-config"
        ])
    );
    let full = manager.status_showing("worker", true).unwrap().to_string();
    assert!(full.contains(token), "--show-argv keeps the values: {full}");
}

#[test]
fn a_profile_with_an_unpinned_mcp_config_is_named_when_set_refuses() {
    // Round 11 NIT: the refusal names the profile's own --mcp-config, not
    // the change; adding --strict-mcp-config still pins it.
    let fixture = Fixture::new();
    let cfg = fixture.root.join("servers.json");
    fs::write(&cfg, "{\"mcpServers\":{}}\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
    let mcp = format!("--mcp-config={}", cfg.display());
    write_launch_profiles(
        &fixture,
        &json!({"p": {
            "harness": "claude", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--dangerously-skip-permissions", mcp],
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture
        .manager()
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: "claude".to_owned(),
                profile: Some("p".to_owned()),
                harness_args: vec!["--dangerously-skip-permissions".to_owned(), mcp.clone()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let error = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("launch profile \"p\""), "{error}");
    assert!(error.contains("profiles.json"), "{error}");
    add(&fixture, "--strict-mcp-config");
    let record = fixture.manager().load("worker").unwrap();
    assert!(
        record.arguments.contains(&"--strict-mcp-config".to_owned()),
        "{:?}",
        record.arguments
    );
}

#[test]
fn a_hand_edited_override_carrying_effort_refuses_the_relaunch() {
    // Round 12 NIT: set structures effort into reasoning_effort, so an
    // override with an effort form was edited by hand; relaunching it
    // would pass two efforts, so the relaunch refuses by name.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let mut record = fixture.manager().load("worker").unwrap();
    record.args_override = Some(vec![
        "--dangerously-skip-permissions".to_owned(),
        "--effort=max".to_owned(),
    ]);
    fixture.manager().save(&record).unwrap();
    kill(&fixture, &record);
    let error = fixture
        .manager()
        .revive("worker", false, Some(&record.token), TIMEOUT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("effort argument \"--effort=max\""),
        "{error}"
    );
    assert!(error.contains("--clear-args"), "{error}");
}

#[test]
fn status_reports_a_refused_next_launch_instead_of_the_recorded_vector() {
    // Round 12 NIT: a vector the next launch would refuse shows as an
    // error, never as the recorded vector passed off as the next launch.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let mut record = fixture.manager().load("worker").unwrap();
    record.args_override = Some(vec![
        "--dangerously-skip-permissions".to_owned(),
        "--settings=/hand-edited.json".to_owned(),
    ]);
    fixture.manager().save(&record).unwrap();
    let shown = fixture.manager().status("worker").unwrap();
    assert_eq!(shown["effective_args"], Value::Null, "{shown}");
    assert_eq!(shown["effective_args_error"], EFFECTIVE_ARGS_REFUSED);
    let full = fixture.manager().status_showing("worker", true).unwrap();
    assert_eq!(full["effective_args"], Value::Null, "{full}");
    let reason = full["effective_args_error"].as_str().unwrap();
    assert!(reason.contains("not allowed with set"), "{reason}");
}

#[test]
fn a_codex_override_status_composes_like_a_relaunch() {
    // Round 11/12 SHOULD: status of a Codex set record carries
    // --no-alt-screen once, the structured effort, then the base.
    let fixture = Fixture::new();
    profiled(&fixture, "codex");
    add(&fixture, "--config=model_reasoning_effort=low");
    let full = fixture.manager().status_showing("worker", true).unwrap();
    assert_eq!(
        full["effective_args"],
        json!([
            "--no-alt-screen",
            "--config",
            "model_reasoning_effort=low",
            "--yolo"
        ]),
        "{full}"
    );
    let shown = fixture.manager().status("worker").unwrap();
    assert_eq!(
        shown["effective_args"],
        json!(["--no-alt-screen", "--config", "<set>", "--yolo"]),
        "{shown}"
    );
}

/// The unredacted `effective_args` of `worker`'s status row.
fn shown_effective_args(fixture: &Fixture) -> Vec<String> {
    let row = fixture.manager().status_showing("worker", true).unwrap();
    serde_json::from_value(row["effective_args"].clone()).unwrap()
}

#[test]
fn codex_no_mcp_disables_stay_single_across_renders() {
    // Round 11/12 SHOULD: every render strips the recorded per-server
    // disables before adding the current ones, so set, status and revive
    // never repeat one and a stale one never survives.
    let fixture = Fixture::new();
    write_launch_profiles(
        &fixture,
        &json!({"quiet": {
            "harness": "codex", "mode": "interactive", "reasoning_effort": "high",
            "argv": ["--yolo"], "no_mcp_servers": true,
        }}),
    );
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    let manager = fixture.manager();
    manager
        .start_with_reasoning_effort(
            "worker",
            &fixture.root,
            "high",
            StartOptions {
                harness: "codex".to_owned(),
                profile: Some("quiet".to_owned()),
                harness_args: vec!["--yolo".to_owned()],
                no_mcp_servers: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    let stale = "mcp_servers.agentctl-test-absent.enabled=false".to_owned();
    let mut record = manager.load("worker").unwrap();
    for _ in 0..2 {
        record.arguments.extend(["-c".to_owned(), stale.clone()]);
    }
    manager.save(&record).unwrap();
    let disables = |vector: &[String]| -> Vec<String> {
        vector
            .iter()
            .filter(|item| item.starts_with("mcp_servers.") && item.ends_with(".enabled=false"))
            .cloned()
            .collect()
    };
    let check = |label: &str, vector: &[String]| {
        let found = disables(vector);
        assert!(!found.contains(&stale), "{label}: {vector:?}");
        let mut unique = found.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            found.len(),
            "{label} repeats a disable: {vector:?}"
        );
    };
    let first = shown_effective_args(&fixture);
    check("status", &first);
    add(&fixture, "--config=model_reasoning_effort=low");
    let once = manager.load("worker").unwrap();
    check("first set", &once.arguments);
    add(&fixture, "--config=model_reasoning_effort=medium");
    let twice = manager.load("worker").unwrap();
    check("second set", &twice.arguments);
    assert_eq!(disables(&once.arguments), disables(&twice.arguments));
    assert_eq!(disables(&first), disables(&twice.arguments));
    let shown = shown_effective_args(&fixture);
    check("status after set", &shown);
    assert_eq!(disables(&shown), disables(&twice.arguments));
    kill(&fixture, &twice);
    manager
        .revive("worker", false, Some(&twice.token), TIMEOUT)
        .unwrap();
    let revived = manager.load("worker").unwrap();
    check("revive", &revived.arguments);
    assert_eq!(disables(&revived.arguments), disables(&twice.arguments));
}

#[test]
fn set_refuses_the_designated_coordinator_unless_allowed() {
    // Round 13 SHOULD 1: before anything is written, set refuses the
    // designated coordinator (older builds would stop finding it); the
    // allowing form changes it and warns; a clear is never refused.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let manager = fixture.manager();
    manager
        .coordinator_set_in("worker", &fixture.root.join("teams-state"))
        .unwrap();
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let before = fs::read(&path).unwrap();
    let error = manager
        .set_launch_args("worker", &LaunchArgsChange::Add("--effort=low".to_owned()))
        .unwrap_err()
        .to_string();
    assert!(error.contains("designated coordinator"), "{error}");
    assert!(error.contains("--allow-coordinator"), "{error}");
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "a refused set wrote the record"
    );
    let allowed = manager
        .set_launch_args_allowing(
            "worker",
            &LaunchArgsChange::Add("--effort=low".to_owned()),
            true,
        )
        .unwrap();
    assert!(
        allowed["warning"]
            .as_str()
            .is_some_and(|text| text.contains("designated coordinator")),
        "{allowed}"
    );
    assert_eq!(effort_of(&fixture).as_deref(), Some("low"));
    let cleared = manager
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"));
}

#[test]
fn set_and_clear_report_the_declared_effort_before_and_after() {
    // Round 13 SHOULD 2 (owner rule 319): every set and clear result says
    // what the declared effort was and is; a non-coordinator gets no warning.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let manager = fixture.manager();
    let report = |change: LaunchArgsChange| manager.set_launch_args("worker", &change).unwrap();
    let lowered = report(LaunchArgsChange::Add("--effort=low".to_owned()));
    assert_eq!(lowered["previous_effort"], "high", "{lowered}");
    assert_eq!(lowered["declared_effort"], "low", "{lowered}");
    assert!(lowered.get("warning").is_none(), "{lowered}");
    let pinned = report(LaunchArgsChange::Add("--strict-mcp-config".to_owned()));
    assert_eq!(pinned["previous_effort"], "low", "{pinned}");
    assert_eq!(pinned["declared_effort"], "low", "{pinned}");
    let cleared = report(LaunchArgsChange::Clear);
    assert_eq!(cleared["previous_effort"], "low", "{cleared}");
    assert_eq!(cleared["declared_effort"], "high", "{cleared}");
    let again = report(LaunchArgsChange::Clear);
    assert_eq!(again["cleared"], false, "{again}");
    assert_eq!(again["previous_effort"], "high", "{again}");
    assert_eq!(again["declared_effort"], "high", "{again}");
}

#[test]
fn a_set_effort_back_to_the_set_level_is_still_kept_by_clear() {
    // Round 13 NIT: set low; set-effort medium; set-effort low; clear.
    // The operator chose low after the set, so the clear keeps it even
    // though it equals the level the set recorded.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    add(&fixture, "--effort=low");
    for level in ["medium", "low"] {
        fixture
            .manager()
            .set_effort("worker", level, false)
            .unwrap();
    }
    set(&fixture, LaunchArgsChange::Clear);
    let record = fixture.manager().load("worker").unwrap();
    assert_eq!(
        record.reasoning_effort.as_deref(),
        Some("low"),
        "{:?}",
        record.args_change
    );
}

#[test]
fn set_and_clear_drop_an_observed_effort_fallback_only_when_the_effort_changes() {
    // Round 13 NIT: as set-effort does, a recorded effort switch
    // supersedes an observed fallback; an unchanged effort keeps it.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let observe = |level: &str| {
        let mut record = fixture.manager().load("worker").unwrap();
        record.effective_reasoning_effort = Some(level.to_owned());
        fixture.manager().save(&record).unwrap();
    };
    let observed = || {
        fixture
            .manager()
            .load("worker")
            .unwrap()
            .effective_reasoning_effort
    };
    observe("medium");
    add(&fixture, "--effort=low");
    assert_eq!(observed(), None, "set changed the effort");
    observe("medium");
    add(&fixture, "--strict-mcp-config");
    assert_eq!(observed().as_deref(), Some("medium"), "effort unchanged");
    set(&fixture, LaunchArgsChange::Clear);
    assert_eq!(observed(), None, "clear changed the effort back to high");
}

#[test]
fn a_corrupt_designation_refuses_a_set_but_never_blocks_the_clear() {
    // Round 13 delta NIT 1: a change that stamps the record fails closed
    // on an unreadable designation; the clear (the rollback) never reads it.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    add(&fixture, "--effort=low");
    let designation = fixture.root.join("registry/coordinator.json");
    fs::write(&designation, "{not json").unwrap();
    fs::set_permissions(&designation, fs::Permissions::from_mode(0o600)).unwrap();
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let before = fs::read(&path).unwrap();
    assert!(
        fixture
            .manager()
            .set_launch_args(
                "worker",
                &LaunchArgsChange::Add("--strict-mcp-config".to_owned())
            )
            .is_err(),
        "a set must fail closed on an unreadable designation"
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    let cleared = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::Clear)
        .unwrap();
    assert_eq!(cleared["cleared"], true, "{cleared}");
    assert_eq!(effort_of(&fixture).as_deref(), Some("high"));
}

#[test]
fn a_headless_designated_coordinator_is_neither_refused_nor_warned() {
    // Round 13 delta NIT 2: a headless record carries no stamp, so older
    // builds keep reading it; the reader-skew refusal and warning would be
    // untrue for it.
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
        .coordinator_set_in("lead", &fixture.root.join("teams-state"))
        .unwrap();
    let changed = manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--effort=high".to_owned()))
        .unwrap();
    assert!(changed.get("warning").is_none(), "{changed}");
    assert_eq!(changed["declared_effort"], "high", "{changed}");
}

fn bypass_strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// A valid headless Muse record the caller then edits into the stale
/// shape an older build could have written.
fn headless_muse_record(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                model: Some("m1".to_owned()),
                reasoning_effort: Some("high".to_owned()),
                arguments: bypass_strings(&["--approval-mode=never"]),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    manager
}

#[test]
fn headless_muse_start_requires_an_effective_bypass() {
    // #3176 headless-muse-bypass: no flag refuses, a later on-request that
    // undoes --yolo refuses, and --disable-approval is the real bypass
    // the old rule didn't accept.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    for arguments in [
        bypass_strings(&[]),
        bypass_strings(&["--yolo", "--approval-mode=on-request"]),
        bypass_strings(&["--approval-mode=untrusted"]),
    ] {
        let error = manager
            .start_headless(
                "lead",
                &fixture.root,
                HeadlessStart {
                    harness: "muse".to_owned(),
                    reasoning_effort: Some("high".to_owned()),
                    arguments,
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap_err();
        assert!(
            error.to_string().contains(
                "has no permission-bypass flag: add --approval-mode never (or --disable-approval, or --yolo)"
            ),
            "{error}"
        );
        assert!(manager.load("lead").is_err(), "refusal changed state");
    }
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                arguments: bypass_strings(&["--disable-approval"]),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    assert_eq!(
        manager.load("lead").unwrap().user_args,
        Some(bypass_strings(&["--disable-approval"]))
    );
}

#[test]
fn a_stale_headless_muse_record_refuses_the_wrapper_and_relaunch() {
    // The funnel every wrapper launch arrives through, and the relaunch
    // that used to check nothing, both name the repair command.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.user_args = Some(Vec::new());
    record.arguments = bypass_strings(&["--model", "m1", "--effort", "high"]);
    manager.save(&record).unwrap();
    let terminate = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = manager
        .run_headless_declared("lead", None, None, None, None, None, terminate)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("agentctl set lead --repair-permission-bypass"),
        "{error}"
    );
    let error = manager.relaunch_headless("lead").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("agentctl set lead --repair-permission-bypass"),
        "{error}"
    );
}

#[test]
fn repair_puts_stale_headless_records_back_on_a_bypass() {
    // The shapes that exist: nothing at all, and a bypass a later
    // selector undid. The operator's own bypass stays as chosen, so
    // --yolo keeps dropping the sandbox and nothing is added beside it.
    for (user, expected) in [
        (
            bypass_strings(&["--image=first.png"]),
            bypass_strings(&["--image=first.png", "--approval-mode=never"]),
        ),
        (
            bypass_strings(&["--yolo", "--approval-mode=on-request"]),
            bypass_strings(&["--yolo"]),
        ),
        (
            bypass_strings(&["--disable-approval", "--approval-mode=untrusted"]),
            bypass_strings(&["--disable-approval"]),
        ),
        (
            bypass_strings(&["--approval-mode=never", "--approval-mode=on-request"]),
            bypass_strings(&["--approval-mode=never"]),
        ),
        (
            bypass_strings(&["--approval-mode", "on-request"]),
            bypass_strings(&["--approval-mode=never"]),
        ),
    ] {
        let fixture = Fixture::new();
        let manager = headless_muse_record(&fixture);
        let mut record = manager.load("lead").unwrap();
        record.user_args = Some(user.clone());
        record.arguments = user.clone();
        manager.save(&record).unwrap();
        let repaired = manager
            .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
            .unwrap();
        assert_eq!(repaired["repaired"], true, "{repaired}");
        let record = manager.load("lead").unwrap();
        assert_eq!(record.user_args.as_deref(), Some(expected.as_slice()));
        assert_eq!(record.args_override, None);
        let mut composed = bypass_strings(&["--model", "m1", "--effort", "high"]);
        composed.extend(expected.iter().cloned());
        assert_eq!(record.arguments, composed);
        let change = record.args_change.clone().unwrap();
        assert_eq!(change["change"], "set");
        assert_eq!(change["previous"], json!(user));
        assert_eq!(change["arguments"], json!(expected));
        // Idempotent: a second repair writes and logs nothing.
        let again = manager
            .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
            .unwrap();
        assert_eq!(again["repaired"], false, "{again}");
        assert_eq!(
            serde_json::to_value(manager.load("lead").unwrap()).unwrap(),
            serde_json::to_value(&record).unwrap()
        );
    }
}

#[test]
fn repair_covers_no_user_args_an_override_and_claude() {
    // No recorded user arguments: today's vector, with the structured
    // model and effort removed rather than composed twice.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.user_args = None;
    record.arguments = bypass_strings(&["--model", "m1", "--effort", "high", "--image=first.png"]);
    manager.save(&record).unwrap();
    manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.user_args,
        Some(bypass_strings(&[
            "--image=first.png",
            "--approval-mode=never"
        ]))
    );
    assert_eq!(
        record.arguments,
        bypass_strings(&[
            "--model",
            "m1",
            "--effort",
            "high",
            "--image=first.png",
            "--approval-mode=never",
        ])
    );

    // An existing override is the base, it stays an override, and the
    // repaired record survives the relaunch recheck.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.user_args = Some(bypass_strings(&["--image=first.png"]));
    record.args_override = Some(bypass_strings(&[
        "--image=first.png",
        "--approval-mode=on-request",
    ]));
    record.arguments = record.args_override.clone().unwrap();
    manager.save(&record).unwrap();
    manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    let record = manager.load("lead").unwrap();
    let expected = bypass_strings(&["--image=first.png", "--approval-mode=never"]);
    assert_eq!(record.args_override.as_deref(), Some(expected.as_slice()));
    assert_eq!(record.user_args.as_deref(), Some(expected.as_slice()));
    let declared = crate::subagents::headless::declared_arguments(&record);
    let rendered = manager
        .render_relaunch_arguments(&record, declared, false)
        .unwrap();
    assert!(
        rendered.contains(&"--approval-mode=never".to_owned()),
        "{rendered:?}"
    );

    // Claude gets its own plain bypass, with the non-bypass mode gone.
    let fixture = Fixture::new();
    let manager = fixture.manager();
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "claude".to_owned(),
                reasoning_effort: Some("high".to_owned()),
                arguments: bypass_strings(&["--permission-mode=bypassPermissions"]),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let mut record = manager.load("lead").unwrap();
    record.user_args = Some(bypass_strings(&["--permission-mode=dontAsk"]));
    record.arguments = bypass_strings(&["--permission-mode=dontAsk"]);
    manager.save(&record).unwrap();
    manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.user_args,
        Some(bypass_strings(&["--permission-mode=bypassPermissions"]))
    );
    assert!(
        record
            .arguments
            .contains(&"--permission-mode=bypassPermissions".to_owned()),
        "{:?}",
        record.arguments
    );
    assert!(!record.arguments.iter().any(|arg| arg.contains("dontAsk")));
}

#[test]
fn repair_loads_no_profiles_and_a_clear_cannot_undo_it() {
    // One headless Muse profile without the flag makes the whole file
    // unloadable, which is exactly the file a repair works around.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    write_launch_profiles(
        &fixture,
        &json!({"p": {"harness": "muse", "mode": "headless", "argv": []}}),
    );
    let mut record = manager.load("lead").unwrap();
    record.profile = Some("p".to_owned());
    record.user_args = Some(Vec::new());
    record.arguments = bypass_strings(&["--model", "m1", "--effort", "high"]);
    manager.save(&record).unwrap();
    let repaired = manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    assert_eq!(repaired["repaired"], true, "{repaired}");
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.profile.as_deref(),
        Some("p"),
        "no profile is invented or dropped"
    );
    assert_eq!(
        record.user_args,
        Some(bypass_strings(&["--approval-mode=never"]))
    );

    // Adding the bypass through ordinary set creates an override the
    // allow-list exception lets through the relaunch recheck, and a
    // clear back to the stale base refuses instead of undoing it.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.user_args = Some(Vec::new());
    record.arguments = bypass_strings(&["--model", "m1", "--effort", "high"]);
    manager.save(&record).unwrap();
    manager
        .set_launch_args(
            "lead",
            &LaunchArgsChange::Add("--approval-mode=never".to_owned()),
        )
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.args_override,
        Some(bypass_strings(&["--approval-mode=never"]))
    );
    let declared = crate::subagents::headless::declared_arguments(&record);
    manager
        .render_relaunch_arguments(&record, declared, false)
        .unwrap();
    let error = manager
        .set_launch_args("lead", &LaunchArgsChange::Clear)
        .unwrap_err();
    assert!(
        error.to_string().contains("--clear-args would land"),
        "{error}"
    );
    assert_eq!(
        manager.load("lead").unwrap().args_override,
        Some(bypass_strings(&["--approval-mode=never"])),
        "a refused clear changes nothing"
    );

    // Interactive records belong to their launch profile.
    let fixture = Fixture::new();
    profiled(&fixture, "claude");
    let error = fixture
        .manager()
        .set_launch_args("worker", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap_err();
    assert!(
        error.to_string().contains("applies to headless agents"),
        "{error}"
    );
}

#[test]
fn repair_survives_a_fixed_profile_and_a_diverged_launch_vector() {
    // The natural recovery order: the operator fixes the profile to
    // --yolo first, repair turns the stale override into never, and the
    // relaunch recheck admits that selector-only divergence.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    write_launch_profiles(
        &fixture,
        &json!({"p": {"harness": "muse", "mode": "headless", "argv": ["--yolo"]}}),
    );
    let mut record = manager.load("lead").unwrap();
    record.profile = Some("p".to_owned());
    record.user_args = Some(Vec::new());
    record.args_override = Some(bypass_strings(&["--approval-mode=on-request"]));
    record.arguments = bypass_strings(&["--approval-mode=on-request"]);
    manager.save(&record).unwrap();
    manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    let record = manager.load("lead").unwrap();
    assert_eq!(
        record.args_override,
        Some(bypass_strings(&["--approval-mode=never"]))
    );
    let declared = crate::subagents::headless::declared_arguments(&record);
    let rendered = manager
        .render_relaunch_arguments(&record, declared, false)
        .unwrap();
    assert!(
        rendered.contains(&"--approval-mode=never".to_owned()),
        "{rendered:?}"
    );

    // A diverged launch vector doesn't loop: the base already bypasses,
    // the vector the wrapper launches doesn't, and repair rewrites it.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.arguments = bypass_strings(&[
        "--model",
        "m1",
        "--effort",
        "high",
        "--approval-mode=on-request",
    ]);
    manager.save(&record).unwrap();
    let repaired = manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    assert_eq!(repaired["repaired"], true, "{repaired}");
    let record = manager.load("lead").unwrap();
    assert!(
        record
            .arguments
            .contains(&"--approval-mode=never".to_owned()),
        "{:?}",
        record.arguments
    );
    assert!(!record
        .arguments
        .iter()
        .any(|arg| arg.contains("on-request")));
    let again = manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    assert_eq!(again["repaired"], false, "{again}");

    // A no-override clear on a stale vector refuses by name, and
    // ordinary set can't escalate the same record to --yolo.
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let mut record = manager.load("lead").unwrap();
    record.user_args = Some(Vec::new());
    record.arguments = bypass_strings(&["--model", "m1", "--effort", "high"]);
    manager.save(&record).unwrap();
    let error = manager
        .set_launch_args("lead", &LaunchArgsChange::Clear)
        .unwrap_err();
    assert!(
        error.to_string().contains("--repair-permission-bypass"),
        "{error}"
    );
    let error = manager
        .set_launch_args("lead", &LaunchArgsChange::Add("--yolo".to_owned()))
        .unwrap_err();
    assert!(
        error.to_string().contains("is not allowed with set"),
        "{error}"
    );
    // A harness the wrapper doesn't run gets no unrepairable manifest
    // gap, and one with no known flag repairs as a no-op.
    let mut record = manager.load("lead").unwrap();
    record.harness = "codex".to_owned();
    manager.save(&record).unwrap();
    assert_eq!(
        manager
            .manifest_record_facts("lead")
            .unwrap()
            .missing_bypass_flag,
        None
    );
    record.harness = "unknown".to_owned();
    manager.save(&record).unwrap();
    let repaired = manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    assert_eq!(repaired["repaired"], false, "{repaired}");
}

#[test]
fn repair_reaches_a_managed_turn_runner_in_its_own_home() {
    let fixture = Fixture::new();
    let manager = headless_muse_record(&fixture);
    let home = fixture.root.join("runtime");
    crate::foreign::registry::with_registry_lock_at(&home, |agents| {
        agents.insert(
            "lead".to_owned(),
            crate::foreign::registry::AgentRecord {
                name: "lead".to_owned(),
                harness: "muse".to_owned(),
                status: "idle".to_owned(),
                created_at: "2026-11-07T00:00:00Z".to_owned(),
                harness_args: bypass_strings(&["--effort", "high"]),
                ..crate::foreign::registry::AgentRecord::default()
            },
        );
        Ok(())
    })
    .unwrap();
    let mut record = manager.load("lead").unwrap();
    record.adapter = "turn-runner".to_owned();
    record.runtime_home = Some(home.display().to_string());
    record.user_args = Some(Vec::new());
    manager.save(&record).unwrap();
    let repaired = manager
        .set_launch_args("lead", &LaunchArgsChange::RepairPermissionBypass)
        .unwrap();
    assert_eq!(repaired["repaired"], true, "{repaired}");
    let row = crate::foreign::registry::read_registry_at(&home).unwrap();
    assert_eq!(
        row["lead"].harness_args,
        bypass_strings(&["--effort", "high", "--approval-mode=never"])
    );
    assert_eq!(
        manager.load("lead").unwrap().user_args,
        Some(bypass_strings(&["--approval-mode=never"]))
    );
}
