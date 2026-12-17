//! #1932 agentctl-muse-hooks-trust-auto-decline: the watcher-side answer
//! reaches only this registry's managed Muse lanes.
use super::*;

pub(super) const DIALOG: &str = "Review plugin hooks\n\
    39 new or changed hooks need your trust.\n\
    Hooks run commands on your machine when their event matches.\n\
    Approval follows the declaration, including after script updates.\n\
    \n\n\n\
    ⟩ 1. Review hooks\n\
    \x20 2. Trust all and continue\n\
    \x20 3. Continue without trusting\n\
    Up/Down to choose, Enter to confirm. Esc continues without trusting.\n";

fn start_muse(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    let manager = fixture.manager();
    manager
        .start(
            "coord",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                ..StartOptions::default()
            },
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("idle".to_owned());
    manager
}

fn show_dialog(fixture: &Fixture) {
    *fixture.client.screen.lock().unwrap() = Some(DIALOG.to_owned());
}

#[test]
fn a_managed_muse_lane_at_the_dialog_is_answered_per_policy() {
    let fixture = Fixture::new();
    let manager = start_muse(&fixture);
    show_dialog(&fixture);
    let outcome = manager.answer_hooks_trust_if_dialog("coord").unwrap();
    let line = outcome.expect("the exact dialog is answered");
    assert!(
        line.contains("declined hook trust (39 hooks) per built-in default"),
        "{line}"
    );
    assert_eq!(fixture.client.hooks_answers.lock().unwrap().len(), 1);
    assert_eq!(fixture.client.hooks_answers.lock().unwrap()[0].1, "decline");
    // The dialog is gone afterwards.
    let screen = fixture.client.screen.lock().unwrap().clone().unwrap();
    assert!(!crate::client::muse_hooks_trust_dialog(&screen), "{screen}");
}

#[test]
fn a_missing_hooks_record_is_silent_in_either_layout() {
    // #2121: a `hooks/` directory holding only a hook script, in layout 1
    // or under `agents/` in layout 2, is no hooks to trust: no error, and
    // the name is not listed as an agent at all.
    for current in [false, true] {
        let fixture = Fixture::new();
        let registry = fixture.root.join("registry");
        let hooks = if current {
            registry.join("agents/hooks")
        } else {
            registry.join("hooks")
        };
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("permission.sh"), "#!/bin/sh\n").unwrap();
        let manager = fixture.manager();
        assert_eq!(manager.answer_hooks_trust_if_dialog("hooks").unwrap(), None);
        assert!(
            !agent_queue::registry::names(&registry)
                .unwrap()
                .iter()
                .any(|name| name == "hooks"),
            "hooks must not list as an agent (current={current})"
        );
        assert!(fixture.client.hooks_answers.lock().unwrap().is_empty());
    }
}

#[test]
fn an_archived_muse_agent_is_silent_to_the_hooks_sweep() {
    // #2222: a Muse lane answered at the dialog, then stopped so its
    // record moved to the archive. The watcher's next pass must not run
    // the sweep against the name at all: no error, no answer, and the
    // name no longer lists as registered.
    let fixture = Fixture::new();
    let manager = start_muse(&fixture);
    show_dialog(&fixture);
    assert!(manager
        .answer_hooks_trust_if_dialog("coord")
        .unwrap()
        .is_some());
    manager.stop("coord").unwrap();
    let registry = fixture.root.join("registry");
    assert!(
        !agent_queue::registry::names(&registry)
            .unwrap()
            .iter()
            .any(|name| name == "coord"),
        "the archived agent must not list"
    );
    assert_eq!(manager.answer_hooks_trust_if_dialog("coord").unwrap(), None);
    assert_eq!(fixture.client.hooks_answers.lock().unwrap().len(), 1);
}

#[test]
fn a_malformed_hooks_record_still_reports_a_problem() {
    // #2121: only a missing file is silent; an existing malformed record
    // is a problem in either layout.
    for current in [false, true] {
        let fixture = Fixture::new();
        let registry = fixture.root.join("registry");
        let hooks = if current {
            registry.join("agents/hooks")
        } else {
            registry.join("hooks")
        };
        fs::create_dir_all(&hooks).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
            if current {
                fs::set_permissions(registry.join("agents"), fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            fs::set_permissions(&hooks, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(hooks.join("agent.json"), "not json").unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(hooks.join("agent.json"), fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let manager = fixture.manager();
        let error = manager.answer_hooks_trust_if_dialog("hooks").unwrap_err();
        assert!(
            error.to_string().contains("agent.json"),
            "{error} (current={current})"
        );
    }
}

#[test]
fn a_near_miss_and_another_harness_are_never_answered() {
    let fixture = Fixture::new();
    let manager = start_muse(&fixture);
    *fixture.client.screen.lock().unwrap() =
        Some("Review plugin hooks\nContinue without trusting\n".to_owned());
    assert_eq!(manager.answer_hooks_trust_if_dialog("coord").unwrap(), None);
    assert!(fixture.client.hooks_answers.lock().unwrap().is_empty());

    let codex = Fixture::new();
    let manager = codex.manager();
    manager
        .start(
            "coord",
            &codex.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "codex".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    show_dialog(&codex);
    assert_eq!(manager.answer_hooks_trust_if_dialog("coord").unwrap(), None);
    assert!(codex.client.hooks_answers.lock().unwrap().is_empty());
}

fn write_trust_config(fixture: &Fixture) {
    let output = std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(fixture.root.join(".gitignore"), ".agentctl/\n").unwrap();
    let directory = fixture.root.join(".agentctl");
    crate::agent::create_private_directory(&directory, "test profile config", false, false)
        .unwrap();
    crate::agent::atomic_json(
        &directory.join("profiles.json"),
        &serde_json::json!({
            "schema": "agentctl-profiles/v1",
            "muse_hooks_trust": "trust",
            "profiles": {},
        }),
    )
    .unwrap();
}

#[test]
fn a_trust_launch_pretrusts_hooks_and_a_decline_launch_never_does() {
    // #1972: under an explicit trust policy the launch pre-trusts hooks
    // through Muse's approve verb before the pane spawns.
    let fixture = Fixture::new();
    write_trust_config(&fixture);
    let _manager = start_muse(&fixture);
    assert_eq!(fixture.client.pretrust_calls.lock().unwrap().len(), 1);

    // The built-in decline default never attempts a pre-trust.
    let decline = Fixture::new();
    let _manager = start_muse(&decline);
    assert!(decline.client.pretrust_calls.lock().unwrap().is_empty());
}

#[test]
fn a_failed_pretrust_never_blocks_the_launch() {
    let fixture = Fixture::new();
    write_trust_config(&fixture);
    fixture
        .client
        .pretrust_fail
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let _manager = start_muse(&fixture);
    assert_eq!(fixture.client.pretrust_calls.lock().unwrap().len(), 1);
}

#[test]
fn pretrust_candidates_are_only_untrusted_hooks() {
    let document = serde_json::json!({"runtime_capabilities": [
        {"status": "review_needed", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "plugin:ours:hook:new", "definition_hash": "sha256:new"}},
        {"status": "modified", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "plugin:ours:hook:changed", "definition_hash": "sha256:changed"}},
        {"status": "trusted_enabled", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "plugin:ours:hook:fine", "definition_hash": "sha256:fine"}},
        {"status": "trusted_disabled", "candidate": {
            "kind": "hook", "plugin_id": "ours",
            "stable_id": "plugin:ours:hook:rejected", "definition_hash": "sha256:rejected"}},
        {"status": "review_needed", "candidate": {
            "kind": "invocation_preapproval", "plugin_id": "ours",
            "stable_id": "plugin:ours:invocation_preapproval:skill:x",
            "definition_hash": "sha256:skill"}},
    ]});
    let candidates = crate::client::muse_pretrust_candidates(&document, "ours");
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.stable_id.as_str())
            .collect::<Vec<_>>(),
        ["plugin:ours:hook:new", "plugin:ours:hook:changed"]
    );
}

#[test]
fn an_adopted_foreign_muse_at_the_dialog_is_never_answered() {
    let fixture = Fixture::new();
    fixture.prepare_foreign();
    fixture
        .client
        .custom_reported
        .store(true, Ordering::Relaxed);
    let mut options = fixture.adopt_options();
    options.harness = "muse".to_owned();
    let manager = fixture.manager();
    manager.adopt("foreign", options).unwrap();
    assert_eq!(manager.load("foreign").unwrap().adapter, "herdr-foreign");
    show_dialog(&fixture);
    assert_eq!(
        manager.answer_hooks_trust_if_dialog("foreign").unwrap(),
        None
    );
    assert!(fixture.client.hooks_answers.lock().unwrap().is_empty());
    // The screen is untouched.
    assert_eq!(
        fixture.client.screen.lock().unwrap().as_deref(),
        Some(DIALOG)
    );
}

#[test]
fn a_relaunch_launch_skips_pretrust() {
    // #2163 follow-up: a relaunch (skip_pretrust, as revive/restore set)
    // never runs a muse binary as agentctl's own child before the pane
    // exists, even under an explicit trust policy.
    let fixture = Fixture::new();
    write_trust_config(&fixture);
    let manager = fixture.manager();
    manager
        .start(
            "coord",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                skip_pretrust: true,
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert!(fixture.client.pretrust_calls.lock().unwrap().is_empty());
}

/// Put a `hooks/` directory holding only a hook script into `registry`,
/// top-level (layout 1) or under `agents/` (layout 2), as an operator does.
fn hooks_directory(registry: &Path, current: bool) {
    let hooks = if current {
        registry.join("agents/hooks")
    } else {
        registry.join("hooks")
    };
    fs::create_dir_all(&hooks).unwrap();
    fs::write(hooks.join("permission-autodeny.py"), "#!/bin/sh\n").unwrap();
}

#[test]
fn a_hooks_directory_beside_a_lane_is_never_listed_as_an_agent() {
    // #2237: list, the watcher's rows and the hooks sweep's listing name
    // only the real lane, in either layout; doctor leaves a top-level
    // script directory alone (its mode included: it is the operator's,
    // not an agent directory) and still reports a recordless directory
    // under `agents/`, which only agentctl writes.
    for current in [false, true] {
        let fixture = Fixture::new();
        let manager = start_muse(&fixture);
        let registry = fixture.root.join("registry");
        hooks_directory(&registry, current);
        let names = |rows: Vec<Value>| -> Vec<String> {
            rows.iter()
                .map(|row| row["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names(manager.list().unwrap()),
            ["coord"],
            "current={current}"
        );
        assert_eq!(
            names(manager.watch_rows().unwrap()),
            ["coord"],
            "current={current}"
        );
        assert_eq!(
            agent_queue::registry::names(&registry).unwrap(),
            ["coord"],
            "current={current}"
        );
        let doctor = manager.doctor(false).unwrap();
        let hooks_rows: Vec<&Value> = doctor["records"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["name"] == "hooks")
            .collect();
        if current {
            assert_eq!(hooks_rows.len(), 1, "{doctor}");
        } else {
            assert!(hooks_rows.is_empty(), "{doctor}");
        }
    }
}

#[test]
fn a_lane_stopped_while_the_answer_waits_for_its_lock_gets_no_keypress() {
    // #2237: the sweep listed the lane and read its record, then a stop,
    // holding the lifecycle lock, removed the record. Read again under
    // the lock, the record is gone: nothing to answer, not "unknown agent".
    let fixture = Fixture::new();
    let manager = start_muse(&fixture);
    show_dialog(&fixture);
    let registry = fixture.root.join("registry");
    let directory = agent_queue::registry::directory(&registry, "coord").unwrap();
    let stop = manager.lock("coord").unwrap();
    let outcome = std::thread::scope(|scope| {
        let answer = scope.spawn(|| fixture.manager().answer_hooks_trust_if_dialog("coord"));
        // Wait on the condition (the answer visibly waits for the lock),
        // however loaded the host is; the guard only reports a hang.
        let guard = std::time::Instant::now() + Duration::from_secs(600);
        while !answer.is_finished()
            && crate::lock_wait::contention(&registry, "coord")["waiters"]
                .as_array()
                .map_or(0, Vec::len)
                == 0
        {
            assert!(
                std::time::Instant::now() < guard,
                "the answer never waited for the lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !answer.is_finished(),
            "the answer must wait for the stop's lock"
        );
        fs::rename(&directory, fixture.root.join("stopped-coord")).unwrap();
        drop(stop);
        answer.join().unwrap()
    });
    assert_eq!(outcome.unwrap(), None);
    assert!(fixture.client.hooks_answers.lock().unwrap().is_empty());
    assert_eq!(
        fixture.client.screen.lock().unwrap().as_deref(),
        Some(DIALOG),
        "no key reached the pane"
    );
}

#[test]
fn headless_and_cloud_records_are_silent_while_a_muse_pane_is_answered() {
    // #3159 hooks-trust-pane-only: `watch` runs this sweep over every
    // registered name, and a headless Muse record says harness "muse"
    // while having no pane, so the harness alone let it through to an
    // "it has no pane" error every pass. The genuine pane beside it in
    // the same registry still gets its exact dialog answered, which is
    // what keeps this from becoming a blanket Muse skip.
    let fixture = Fixture::new();
    let manager = start_muse(&fixture);
    manager
        .start_headless(
            "lead",
            &fixture.root,
            HeadlessStart {
                harness: "muse".to_owned(),
                launch: false,
                ..HeadlessStart::default()
            },
        )
        .unwrap();
    let headless = manager.load("lead").unwrap();
    assert_eq!(headless.harness, "muse");
    assert!(headless.is_headless() && headless.pane_id.is_none());
    show_dialog(&fixture);
    assert_eq!(manager.answer_hooks_trust_if_dialog("lead").unwrap(), None);
    assert!(fixture.client.hooks_answers.lock().unwrap().is_empty());
    assert_eq!(
        fixture.client.screen.lock().unwrap().as_deref(),
        Some(DIALOG),
        "no key reached any pane for the headless record"
    );
    let line = manager
        .answer_hooks_trust_if_dialog("coord")
        .unwrap()
        .expect("the genuine Muse pane at the exact dialog is answered");
    assert!(
        line.contains("declined hook trust (39 hooks) per built-in default"),
        "{line}"
    );
    assert_eq!(fixture.client.hooks_answers.lock().unwrap().len(), 1);

    // A cloud record has no pane this sweep may type into either. Its
    // harness already kept it out, and the regression pins that down
    // beside the explicit transport rule.
    let cloud = Fixture::new();
    cloud.start(None);
    cloud.make_cloud();
    let manager = cloud.manager();
    assert!(manager.load("worker").unwrap().is_cloud());
    show_dialog(&cloud);
    assert_eq!(
        manager.answer_hooks_trust_if_dialog("worker").unwrap(),
        None
    );
    assert!(cloud.client.hooks_answers.lock().unwrap().is_empty());
    assert_eq!(
        cloud.client.screen.lock().unwrap().as_deref(),
        Some(DIALOG),
        "no key reached any pane for the cloud record"
    );
}
