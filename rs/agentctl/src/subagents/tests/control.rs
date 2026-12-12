use super::*;
use crate::subagents::control::{harness_repo_origins, host_index_path, MANAGED_BY};
use agent_queue::identity::{Ancestor, Ancestry};

const FAKE_BOOT: &str = "22222222-3333-4444-5555-666666666666";

fn registry(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

/// Agent `agent_name`'s directory, where the registry layout puts it.
fn agent_directory(fixture: &Fixture, agent_name: &str) -> PathBuf {
    agent_queue::registry::directory(&registry(fixture), agent_name).unwrap()
}

fn record(fixture: &Fixture, agent_name: &str) -> Value {
    agent::read_private_json(&agent_directory(fixture, agent_name).join("agent.json")).unwrap()
}

/// A registered agent `agent_name` whose pinned harness is process `pid`, copied from a worker
/// started in a scratch fixture, so a test can make it an ancestor of the caller.
fn register(fixture: &Fixture, agent_name: &str, pid: u64) -> String {
    let scratch = Fixture::new();
    scratch.start(None);
    let mut document = record(&scratch, "worker");
    let token = format!("{agent_name}-generation");
    document["name"] = json!(agent_name);
    document["token"] = json!(token);
    document["pane_id"] = json!(format!("{agent_name}-pane"));
    document["tab_id"] = json!(format!("{agent_name}-tab"));
    document["terminal_id"] = Value::Null;
    document["native_session"] = Value::Null;
    document["session_value"] = Value::Null;
    document["harness_identity"] = json!(Fake::harness(pid));
    for key in [
        crate::subagents::control::CREATED_BY,
        crate::subagents::control::MANAGED_BY,
    ] {
        document.as_object_mut().unwrap().remove(key);
    }
    agent_queue::registry::prepare(&registry(fixture)).unwrap();
    let directory = agent_directory(fixture, agent_name);
    DirBuilder::new().mode(0o700).create(&directory).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &document).unwrap();
    token
}

/// A caller whose ancestors are this test process and then the harness processes `pids`.
fn called_from(pids: &[u64]) -> Option<Option<Ancestry>> {
    let mut links = vec![Ancestor {
        pid: 999_999,
        starttime_ticks: 999_999,
    }];
    links.extend(pids.iter().map(|pid| Ancestor {
        pid: *pid,
        starttime_ticks: *pid,
    }));
    Some(Some(Ancestry {
        boot_id: FAKE_BOOT.to_owned(),
        links,
    }))
}

fn canonical_registry(fixture: &Fixture) -> String {
    fs::canonicalize(registry(fixture))
        .unwrap()
        .display()
        .to_string()
}

#[test]
fn start_records_the_calling_agent_as_creator_and_manager_unless_told_not_to() {
    let fixture = Fixture::new();
    let token = register(&fixture, "lieutenant", 77);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    let started = manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let expected = json!({
        "agent": "lieutenant",
        "registry": canonical_registry(&fixture),
        "token": token,
        "proof": "harness-ancestry",
    });
    let document = record(&fixture, "worker");
    assert_eq!(document["created_by"], expected);
    assert_eq!(document["managed_by"], expected);
    assert_eq!(
        started["managed_by"], expected,
        "status shows the edge: {started}"
    );

    // No proved caller, or --no-edges, records nothing.
    let quiet = Fixture::new();
    register(&quiet, "lieutenant", 77);
    let mut manager = quiet.manager();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .start(
            "worker",
            &quiet.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                record_edges: false,
                ..StartOptions::default()
            },
        )
        .unwrap();
    let document = record(&quiet, "worker");
    assert!(document.get("created_by").is_none() && document.get("managed_by").is_none());
    let human = Fixture::new();
    register(&human, "lieutenant", 77);
    human.start(None);
    assert!(record(&human, "worker").get("managed_by").is_none());
}

#[test]
fn adopt_records_only_the_adopting_agent_as_manager() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("owned"));
    fixture.client.started.store(true, Ordering::Relaxed);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[88]);
    manager.adopt("foreign", fixture.adopt_options()).unwrap();
    let document = record(&fixture, "foreign");
    assert_eq!(document["managed_by"]["agent"], "coordinator");
    assert_eq!(document["managed_by"]["token"], json!(token));
    assert!(document.get("created_by").is_none());
}

#[test]
fn coordinator_set_refuses_a_launch_failed_target() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    register(&fixture, "coordinator", 88);
    let mut record = manager.load("coordinator").unwrap();
    record.lifecycle = "launch_failed".to_owned();
    manager.save(&record).unwrap();
    let error = manager.coordinator_set("coordinator").unwrap_err();
    assert!(error.to_string().contains("not alive"), "{error}");
    assert_eq!(manager.coordinator_show().unwrap()["designated"], false);
}

#[test]
fn handover_designates_the_new_coordinator_before_stopping_the_old() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 99);
    manager.coordinator_set("coord-old").unwrap();
    let report = manager.handover("coord-old", "coord-new").unwrap();
    assert_eq!(report["new"], "coord-new");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coord-new")
    );
}

#[test]
fn the_designation_names_one_generation_and_reports_what_became_of_it() {
    let fixture = Fixture::new();
    let manager = fixture.manager();
    assert_eq!(manager.coordinator_show().unwrap()["designated"], false);
    assert!(manager.coordinator_set("nobody").is_err());
    let token = register(&fixture, "coordinator", 88);
    let shown = manager.coordinator_set("coordinator").unwrap();
    assert_eq!(shown["designated"], true);
    assert_eq!(shown["name"], "coordinator");
    assert_eq!(shown["token"], json!(token));
    assert_eq!(shown["state"], "running");
    // The fixture's harness belongs to another boot, so no process ID is offered for it.
    assert_eq!(shown["harness_pid"], Value::Null);
    let file = agent::read_private_json(&registry(&fixture).join("coordinator.json")).unwrap();
    assert_eq!(file["schema"], "agentctl-coordinator/v1");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coordinator")
    );

    // The same name with another token is another agent.
    let mut document = record(&fixture, "coordinator");
    document["token"] = json!("someone-else");
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    assert_eq!(manager.coordinator_show().unwrap()["state"], "replaced");
    assert_eq!(manager.designated_coordinator().unwrap(), None);

    // Stopped: its record is archived under NAME-TOKEN.
    fs::rename(
        registry(&fixture).join("agents/coordinator"),
        registry(&fixture).join("agents/stale-copy"),
    )
    .unwrap();
    assert_eq!(manager.coordinator_show().unwrap()["state"], "missing");
    let archive = registry(&fixture).join("archive");
    agent::create_private_directory(&archive, "archive", false, false).unwrap();
    DirBuilder::new()
        .mode(0o700)
        .create(archive.join(format!("coordinator-{token}")))
        .unwrap();
    assert_eq!(
        manager.coordinator_show().unwrap()["state"],
        "coordinator-stopped"
    );

    let cleared = manager.coordinator_clear().unwrap();
    assert_eq!(cleared["cleared"], true);
    assert_eq!(cleared["previous"]["name"], "coordinator");
    assert_eq!(manager.coordinator_clear().unwrap()["cleared"], false);
    assert!(!registry(&fixture).join("coordinator.json").exists());
}

/// #721: `coordinator set NEW` fixes agent-teams declarations pinned to
/// the old coordinator (pin dropped) and flags any pinned elsewhere.
#[test]
fn coordinator_set_fixes_declarations_pinned_to_the_old_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager.coordinator_set("coord-old").unwrap();
    // Declarations under a scratch agent-teams state dir naming this registry.
    let state = fixture.root.join("teams-state");
    let registry_text = canonical_registry(&fixture);
    let write_declaration = |team: &str, pinned: Option<&str>| {
        let dir = state.join("teams.d").join(team);
        fs::create_dir_all(&dir).unwrap();
        let mut deliverer = json!({"kind": "agentctl-queue", "registry": registry_text});
        if let Some(agent) = pinned {
            deliverer["agent"] = json!(agent);
        }
        let document = json!({
            "schema": "agent-teams-declaration/v1", "team": team,
            "deliverer": deliverer, "coordinator": {"designation": "registry"},
            "accepts_from": [], "limits": {},
        });
        agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
        dir.join("declaration.json")
    };
    let pinned_old = write_declaration("tools", Some("coord-old"));
    let pinned_other = write_declaration("sim", Some("someone-else"));
    let _unpinned = write_declaration("plain", None);
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 3, "{report}");
    assert_eq!(handover["fixed"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(handover["fixed"][0]["team"], "tools");
    assert_eq!(handover["flagged"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(handover["flagged"][0]["team"], "sim");
    let fixed_doc = agent::read_private_json(&pinned_old).unwrap();
    assert!(fixed_doc["deliverer"].get("agent").is_none(), "{fixed_doc}");
    assert_eq!(fixed_doc["deliverer"]["registry"], json!(registry_text));
    let flagged_doc = agent::read_private_json(&pinned_other).unwrap();
    assert_eq!(flagged_doc["deliverer"]["agent"], "someone-else");
}

#[test]
fn the_designation_follows_a_revived_generation_through_its_former_tokens() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    let mut document = record(&fixture, "coordinator");
    document["token"] = json!("coordinator-revived");
    document["former_tokens"] = json!([token]);
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    let shown = manager.coordinator_show().unwrap();
    assert_eq!(shown["state"], "running");
    assert_eq!(shown["token"], "coordinator-revived");
    assert_eq!(shown["designated_token"], json!(token));
}

/// One flat record in the canonical nested v2 shape, as the nested
/// tests encode it, carrying `extensions`.
fn nested_v2_record(flat: &Value, extensions: Value) -> Value {
    let mut argv = vec![flat["harness"].clone()];
    argv.extend(flat["arguments"].as_array().unwrap().iter().cloned());
    json!({
        "schema": "agentctl-session/v2",
        "name": flat["name"],
        "token": flat["token"],
        "created_at": flat["created_at"],
        "lifecycle": flat["lifecycle"],
        "launch": {
            "schema": "agentctl-launch/v1",
            "harness": flat["harness"],
            "cwd": flat["cwd"],
            "adapter": flat["adapter"],
            "mode": flat["mode"],
            "backend": flat["backend"],
            "model": flat["model"],
            "resume": flat["resume"],
            "profile": null,
            "argv": argv,
            "environment_names": [],
            "runtime_home": flat["runtime_home"],
            "runtime_ownership": "owned",
            "executable": null,
        },
        "workspace_id": flat["workspace_id"],
        "tab_id": flat["tab_id"],
        "pane_id": flat["pane_id"],
        "session_agent": flat["session_agent"],
        "session_value": flat["session_value"],
        "startup_warning": flat["startup_warning"],
        "effective_reasoning_effort": flat["effective_reasoning_effort"],
        "error": flat["error"],
        "goal": flat["goal"],
        "goal_delivery": flat["goal_delivery"],
        "goal_session_id": flat["goal_session_id"],
        "goal_command": flat["goal_command"],
        "goal_messages": flat["goal_messages"],
        "goal_message_id": flat["goal_message_id"],
        "paused": flat["paused"],
        "pane_reported_by_agentctl": flat["pane_reported_by_agentctl"],
        "custom_process_identity": flat["custom_process_identity"],
        "foreign_shell_identity": flat["foreign_shell_identity"],
        "runner_identity": null,
        "extensions": extensions,
    })
}

#[test]
fn a_nested_parents_former_tokens_resolve_its_children_and_designation() {
    // #2950 round 3: a nested row keeps its former tokens in its
    // extensions, and they resolve exactly as a flat record's do —
    // a child's edge naming the parent's earlier token counts the
    // child as its report, and a designation naming that token
    // still designates the parent.
    let fixture = Fixture::new();
    register(&fixture, "nested-parent", 88);
    register(&fixture, "child", 66);
    let manager = fixture.manager();
    let nested = nested_v2_record(
        &record(&fixture, "nested-parent"),
        json!({"former_tokens": ["nested-parent-old"]}),
    );
    agent::atomic_json(
        &registry(&fixture).join("agents/nested-parent/agent.json"),
        &nested,
    )
    .unwrap();
    let mut child = record(&fixture, "child");
    child["managed_by"] = json!({
        "agent": "nested-parent",
        "registry": canonical_registry(&fixture),
        "token": "nested-parent-old",
        "proof": "assigned",
    });
    agent::atomic_json(&registry(&fixture).join("agents/child/agent.json"), &child).unwrap();

    let facts = manager.ordering_facts();
    assert_eq!(
        facts.parents.get("child").map(String::as_str),
        Some("nested-parent")
    );
    assert_eq!(facts.counts()["nested-parent"].direct, 1);
    let tree = manager.tree().unwrap();
    let roots = tree["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{tree}");
    assert_eq!(roots[0]["name"], "nested-parent");
    assert_eq!(roots[0]["children"][0]["name"], "child");

    agent::atomic_json(
        &registry(&fixture).join("coordinator.json"),
        &json!({
            "schema": "agentctl-coordinator/v1", "name": "nested-parent",
            "token": "nested-parent-old", "set_at": 0,
        }),
    )
    .unwrap();
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("nested-parent")
    );
}

#[test]
fn an_empty_token_or_nonfinite_set_at_designation_designates_nobody() {
    // #2950 round 3: an empty designation token must not match a
    // record whose former tokens carry an empty string, a reserved
    // name designates nobody, and a `set_at` of `1e999` is no
    // designation — the strict read refuses each, and the
    // best-effort ordering read answers nobody designated.
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let token = register(&fixture, "coordinator", 88);
    let manager = fixture.manager();
    let mut document = record(&fixture, "coordinator");
    document["former_tokens"] = json!([""]);
    agent::atomic_json(
        &registry(&fixture).join("agents/coordinator/agent.json"),
        &document,
    )
    .unwrap();
    let designation_path = registry(&fixture).join("coordinator.json");
    let write_designation = |text: String| {
        fs::write(&designation_path, text).unwrap();
        fs::set_permissions(&designation_path, fs::Permissions::from_mode(0o600)).unwrap();
    };

    write_designation(
        json!({
            "schema": "agentctl-coordinator/v1", "name": "coordinator",
            "token": "", "set_at": 0,
        })
        .to_string(),
    );
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);
    assert_eq!(
        crate::subagents::registry_tree_view(&registry(&fixture)).designated,
        None
    );

    write_designation(
        json!({
            "schema": "agentctl-coordinator/v1", "name": "agents",
            "token": token, "set_at": 0,
        })
        .to_string(),
    );
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);

    write_designation(format!(
        "{{\"schema\": \"agentctl-coordinator/v1\", \"name\": \"coordinator\", \
         \"token\": \"{token}\", \"set_at\": 1e999}}"
    ));
    assert!(manager.designated_coordinator().is_err());
    assert_eq!(manager.ordering_facts().designated, None);

    manager.coordinator_set("coordinator").unwrap();
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("coordinator")
    );
}

#[test]
fn manage_moves_control_and_refuses_itself_cycles_and_an_unproved_caller() {
    let fixture = Fixture::new();
    let coordinator = register(&fixture, "coordinator", 88);
    let lieutenant = register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    let mut manager = fixture.manager();

    let error = manager.manage("worker", ManageAction::Caller).unwrap_err();
    assert!(error.to_string().contains("--by NAME"), "{error}");
    manager.caller_ancestry = called_from(&[77, 88]);
    let changed = manager.manage("worker", ManageAction::Caller).unwrap();
    assert_eq!(
        changed["managed_by"]["agent"], "lieutenant",
        "the nearest ancestor wins"
    );
    assert_eq!(changed["managed_by"]["token"], json!(lieutenant));
    assert_eq!(changed["previous"], Value::Null);

    let changed = manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    assert_eq!(changed["managed_by"]["proof"], "assigned");
    assert_eq!(changed["managed_by"]["token"], json!(coordinator));

    let error = manager
        .manage("coordinator", ManageAction::By("worker".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("cycle"), "{error}");
    let error = manager
        .manage("worker", ManageAction::By("worker".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("itself"), "{error}");
    assert!(manager
        .manage("worker", ManageAction::By("nobody".to_owned()))
        .is_err());

    let cleared = manager.manage("worker", ManageAction::Clear).unwrap();
    assert_eq!(cleared["managed_by"], Value::Null);
    assert_eq!(cleared["previous"]["agent"], "lieutenant");
    assert!(record(&fixture, "worker").get("managed_by").is_none());
}

#[test]
fn the_tree_hangs_every_agent_under_its_manager_and_the_rest_under_the_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    register(&fixture, "loner", 55);
    let manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("worker", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    let tree = manager.tree().unwrap();
    assert_eq!(tree["coordinator"], "coordinator");
    assert_eq!(tree["agents"], 4);
    let roots = tree["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["name"], "coordinator");
    assert_eq!(roots[0]["control"], "designated-coordinator");
    let children: Vec<&str> = roots[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["name"].as_str().unwrap())
        .collect();
    assert_eq!(children, ["lieutenant", "loner"]);
    let lieutenant = &roots[0]["children"][0];
    assert_eq!(lieutenant["children"][0]["name"], "worker");
    assert_eq!(lieutenant["children"][0]["harness_pid"], Value::Null);
    assert_eq!(roots[0]["children"][1]["control"], "unmanaged");
    assert_eq!(roots[0]["pinned"], true);
    assert_eq!(roots[0]["pinned_source"], "coordinator");
    assert_eq!(lieutenant["pinned"], true);
    assert_eq!(lieutenant["pinned_source"], "manager");
    let text = render_tree(&tree);
    assert_eq!(
        text,
        "coordinator (designated coordinator; running; pinned)\n\
         ├── lieutenant (running; pinned)\n\
         │   └── worker (running)\n\
         └── loner (running; no manager recorded)\n"
    );

    // A manager that is gone leaves its worker under the coordinator, said as such.
    fs::rename(
        registry(&fixture).join("agents/lieutenant"),
        registry(&fixture).join("agents/gone"),
    )
    .unwrap();
    let mut gone = record(&fixture, "gone");
    gone["name"] = json!("gone");
    gone["token"] = json!("gone-generation");
    agent::atomic_json(&registry(&fixture).join("agents/gone/agent.json"), &gone).unwrap();
    let text = render_tree(&manager.tree().unwrap());
    assert!(
        text.contains("worker (running; managed by lieutenant outside this registry or stopped)"),
        "{text}"
    );
    manager.coordinator_clear().unwrap();
    assert!(render_tree(&manager.tree().unwrap()).starts_with("(no coordinator designated"));
}

#[test]
fn relationship_sends_resolve_manager_children_and_skip_level() {
    // #1904: a three-level scratch tree coordinator -> lieutenant -> lane,
    // plus a second lane and an unmanaged agent.
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "lane", 66);
    register(&fixture, "lane-b", 65);
    register(&fixture, "loner", 55);
    let mut manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("lane", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    manager
        .manage("lane-b", ManageAction::By("lieutenant".to_owned()))
        .unwrap();

    // The proved caller is the nearest registered harness ancestor.
    manager.caller_ancestry = called_from(&[66]);
    assert_eq!(manager.proved_caller().unwrap(), "lane");
    // --to-manager from the lane reaches the lieutenant, not the coordinator.
    assert_eq!(
        manager.manager_target("lane").unwrap(),
        ("lieutenant".to_owned(), false)
    );
    // --to-manager with no manager falls back to the designated coordinator.
    assert_eq!(
        manager.manager_target("loner").unwrap(),
        ("coordinator".to_owned(), true)
    );
    assert_eq!(
        manager.manager_target("lieutenant").unwrap(),
        ("coordinator".to_owned(), false)
    );

    // --to-children from the lieutenant reaches its lanes only.
    assert_eq!(
        manager.live_children("lieutenant").unwrap(),
        ["lane", "lane-b"]
    );
    assert_eq!(
        manager.live_children("coordinator").unwrap(),
        ["lieutenant"]
    );
    assert!(manager.live_children("lane").unwrap().is_empty());

    // list/status scan facts: managed_by rides on each row already.
    assert_eq!(manager.children_count("coordinator"), 1);
    assert_eq!(manager.children_count("lieutenant"), 2);
    assert_eq!(manager.children_count("lane"), 0);
    let status = manager.status("lieutenant").unwrap();
    assert_eq!(status["managed_by"]["agent"], "coordinator");
    assert_eq!(status["children_count"], 2);

    // Skip-level is computed at send time: grandparent and grandchild sends
    // are marked with the chain, direct and peer sends stay plain.
    assert_eq!(
        manager.skip_level_for("coordinator", "lane").as_deref(),
        Some("coordinator -> lane via lieutenant")
    );
    assert_eq!(
        manager.skip_level_for("lane", "coordinator").as_deref(),
        Some("lane -> coordinator via lieutenant")
    );
    assert_eq!(manager.skip_level_for("lane", "lieutenant"), None);
    assert_eq!(manager.skip_level_for("lieutenant", "lane"), None);
    assert_eq!(manager.skip_level_for("lane", "lane-b"), None);
    assert_eq!(manager.skip_level_for("coordinator", "loner"), None);
    assert_eq!(manager.skip_level_for("lane", "lane"), None);

    // A durable copy queued for the lane carries the skip-level header and
    // parses back with the field intact.
    let mark = manager.skip_level_for("coordinator", "lane").unwrap();
    let stamped = crate::sender_header::stamp_with_fields(
        "report when the gate lands",
        &crate::sender_header::Sender::Agent("coordinator".to_owned()),
        crate::sender_header::ROUTE,
        &[("skip-level".to_owned(), mark)],
    );
    manager
        .queue_identified("lane", &stamped, None, None, Some("skip-1"))
        .unwrap();
    let pending = manager.pending_prompts("lane").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, "skip-1");
    let header = crate::sender_header::parse(stamped.lines().next().unwrap()).unwrap();
    assert_eq!(header.sender, "coordinator");
    assert_eq!(
        header.field("skip-level"),
        Some("coordinator -> lane via lieutenant")
    );

    // An unproved caller is refused, as with manage.
    let human = fixture.manager();
    assert!(human.proved_caller().is_err());
}

#[test]
fn restore_accepts_a_coordinator_named_by_a_live_alias() {
    use crate::restore::RestoreConfig;
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    manager.coordinator_set("worker").unwrap();
    manager
        .rename_keep_alias("worker", "reviewer", Some("14d"))
        .unwrap();
    // The designation followed the rename by token; restore.json still
    // names the old name, kept as an alias of the same agent.
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("reviewer")
    );
    let mut config = RestoreConfig::load(&registry(&fixture)).unwrap();
    config.coordinator = Some("worker".to_owned());
    config.resolve_coordinator_alias(&manager, Some("reviewer"));
    assert_eq!(config.coordinator.as_deref(), Some("reviewer"));
    config
        .follow_designation(Some("reviewer".to_owned()))
        .unwrap();
}

#[test]
fn restore_follows_the_designation_and_keeps_its_own_coordinator_on_a_conflict() {
    use crate::restore::RestoreConfig;
    let fixture = Fixture::new();
    agent::create_private_directory(&registry(&fixture), "agent registry", true, true).unwrap();
    let mut config = RestoreConfig::load(&registry(&fixture)).unwrap();
    config
        .follow_designation(Some("coordinator".to_owned()))
        .unwrap();
    assert_eq!(config.coordinator.as_deref(), Some("coordinator"));
    config.follow_designation(None).unwrap();
    assert_eq!(config.coordinator.as_deref(), Some("coordinator"));
    let error = config
        .follow_designation(Some("other".to_owned()))
        .unwrap_err();
    assert!(error.to_string().contains("disagree") || error.to_string().contains("designates"));
    assert_eq!(
        config.coordinator.as_deref(),
        Some("coordinator"),
        "restore.json wins"
    );
    let mut excluding = RestoreConfig::load(&registry(&fixture)).unwrap();
    excluding.exclude = vec!["stale".to_owned()];
    assert!(excluding
        .follow_designation(Some("stale".to_owned()))
        .is_err());
    assert_eq!(
        excluding.coordinator, None,
        "an excluded designation is not taken"
    );
}

#[test]
fn host_index_names_one_file_per_registry() {
    let dir = PathBuf::from("/tmp/index");
    let a = host_index_path(&dir, "/home/u/work/one/.agentctl");
    let b = host_index_path(&dir, "/home/u/work/two/.agentctl");
    assert_ne!(a, b);
    assert_eq!(
        a,
        host_index_path(&dir, "/home/u/work/one/.agentctl"),
        "same registry, same file"
    );
    assert!(a.extension().is_some_and(|ext| ext == "json"));
}

#[test]
fn harness_repo_origins_reads_dotgit_configs() {
    let root = std::env::temp_dir().join(format!(
        "agentctl-origins-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    let checkout = root.join("agent-utils");
    fs::create_dir_all(checkout.join(".git")).unwrap();
    fs::write(
        checkout.join(".git/config"),
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.invalid/org/repo\n[remote \"upstream\"]\n\turl = https://example.invalid/other/repo\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("plain")).unwrap();
    assert_eq!(
        harness_repo_origins(&root),
        vec!["https://example.invalid/org/repo".to_string()]
    );
    let _ = fs::remove_dir_all(&root);
}

/// #721: watch-agents' declaration flags name the pinned, retired target
/// and the fix, in `agent-teams check` vocabulary.
#[test]
fn team_declaration_flags_name_the_pinned_retired_target() {
    use crate::subagents::team_declaration_flags;
    let fixture = Fixture::new();
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager.coordinator_set("coord-new").unwrap();
    let state = fixture.root.join("teams-state-flags");
    let dir = state.join("teams.d").join("tools");
    fs::create_dir_all(&dir).unwrap();
    let document = json!({
        "schema": "agent-teams-declaration/v1", "team": "tools",
        "deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coord-old"},
        "coordinator": {"designation": "registry"},
        "accepts_from": [], "limits": {},
    });
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    let flags = team_declaration_flags(&registry(&fixture), &state);
    let kinds: Vec<&str> = flags
        .iter()
        .map(|flag| flag["kind"].as_str().unwrap_or("?"))
        .collect();
    assert!(kinds.contains(&"pinned-agent"), "{flags:?}");
    assert!(kinds.contains(&"target-not-designated"), "{flags:?}");
    assert!(kinds.contains(&"target-missing"), "{flags:?}");
    assert!(
        flags
            .iter()
            .all(|flag| flag["fix"].as_str().is_some_and(|fix| !fix.is_empty())),
        "every flag names its fix: {flags:?}"
    );
}

/// A declaration under `state` for `team`, delivering through `registry_text`.
fn write_team_declaration(state: &Path, team: &str, registry_text: &str, extra: Value) -> PathBuf {
    let dir = state.join("teams.d").join(team);
    fs::create_dir_all(&dir).unwrap();
    let mut document = json!({
        "schema": "agent-teams-declaration/v1", "team": team,
        "deliverer": {"kind": "agentctl-queue", "registry": registry_text},
        "coordinator": {"designation": "registry"},
        "accepts_from": [], "limits": {},
    });
    for (key, value) in extra.as_object().unwrap() {
        document[key] = value.clone();
    }
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    dir.join("declaration.json")
}

/// Review finding 3: a handover also rewrites a declaration's pinned coordinator process (the
/// old coordinator's harness) to the registry designation, so the new coordinator may send;
/// a pin to some other live process is flagged, not rewritten. A differently spelled path to
/// the registry (trailing slash, symlink) is still matched.
#[test]
fn coordinator_set_rewrites_a_pinned_designation_of_the_old_coordinator() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-pinned");
    let link = fixture.root.join("registry-link");
    std::os::unix::fs::symlink(registry(&fixture), &link).unwrap();
    let pinned_old = write_team_declaration(
        &state,
        "tools",
        &format!("{}/", canonical_registry(&fixture)),
        json!({"coordinator": {"designation": "pinned", "harness_identity": Fake::harness(88)}}),
    );
    let pinned_other = write_team_declaration(
        &state,
        "sim",
        &link.display().to_string(),
        json!({"coordinator": {"designation": "pinned", "harness_identity": Fake::harness(77)}}),
    );
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 2, "{report}");
    assert_eq!(handover["fixed"][0]["team"], "tools", "{report}");
    assert_eq!(
        handover["fixed"][0]["unpinned_designation"], true,
        "{report}"
    );
    assert_eq!(handover["flagged"][0]["team"], "sim", "{report}");
    let fixed = agent::read_private_json(&pinned_old).unwrap();
    assert_eq!(fixed["coordinator"]["designation"], "registry", "{fixed}");
    let flagged = agent::read_private_json(&pinned_other).unwrap();
    assert_eq!(flagged["coordinator"]["designation"], "pinned", "{flagged}");
}

/// Review finding 1, in watch-agents' copy of the checks: a live coordinator beside an archived
/// predecessor of the same name and an archived agent its name prefixes raises no target flag;
/// flags carry a severity, and a pinned name is only a warning.
#[test]
fn team_declaration_flags_match_the_archive_exactly_and_carry_severity() {
    use crate::subagents::team_declaration_flags;
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coordinator", &fixture.root.join("none"))
        .unwrap();
    let archive = registry(&fixture).join("archive");
    for (entry, name) in [
        ("coordinator-1792931619150276422-1347278", "coordinator"),
        (
            "coordinator-tail-1792931619150276999-1347279",
            "coordinator-tail",
        ),
    ] {
        fs::create_dir_all(archive.join(entry)).unwrap();
        fs::write(
            archive.join(entry).join("agent.json"),
            json!({"name": name}).to_string(),
        )
        .unwrap();
    }
    let state = fixture.root.join("teams-state-archive");
    write_team_declaration(&state, "tools", &canonical_registry(&fixture), json!({}));
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert!(flags.is_empty(), "{flags:?}");
    write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coordinator"}}),
    );
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert_eq!(flags.len(), 1, "{flags:?}");
    assert_eq!(flags[0]["kind"], "pinned-agent");
    assert_eq!(flags[0]["severity"], "warning");
    // A queue recreated for an archived name after its stop leaves it archived.
    fs::create_dir_all(archive.join("old-17-42")).unwrap();
    fs::write(
        archive.join("old-17-42/agent.json"),
        json!({"name": "old"}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(
        agent_queue::registry::directory(&registry(&fixture), "old")
            .unwrap()
            .join("queue"),
    )
    .unwrap();
    write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "old"}}),
    );
    let flags = team_declaration_flags(&registry(&fixture), &state);
    assert!(
        flags
            .iter()
            .any(|flag| flag["kind"] == "target-archived" && flag["severity"] == "error"),
        "{flags:?}"
    );
}

/// Review finding 2: watch-agents reads the receiving host's undeliverable notices for teams
/// delivering through its registry, and sets each aside once told.
#[test]
fn team_undeliverable_notices_are_listed_and_set_aside() {
    use crate::subagents::{acknowledge_team_notice, team_undeliverable_notices};
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 89);
    let state = fixture.root.join("teams-state-notices");
    write_team_declaration(&state, "tools", &canonical_registry(&fixture), json!({}));
    write_team_declaration(&state, "elsewhere", "/nonexistent/registry", json!({}));
    for team in ["tools", "elsewhere"] {
        let notices = state.join("teams.d").join(team).join("notices");
        fs::create_dir_all(&notices).unwrap();
        fs::write(
            notices.join("tm-a.json"),
            json!({"event": "undeliverable-notice", "team": team, "id": "tm-a"}).to_string(),
        )
        .unwrap();
    }
    let found = team_undeliverable_notices(&registry(&fixture), &state);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1["team"], "tools");
    assert_eq!(found[0].1.get("repeat"), None);
    acknowledge_team_notice(&found[0].0).unwrap();
    assert!(team_undeliverable_notices(&registry(&fixture), &state).is_empty());
    assert!(state.join("teams.d/tools/notices-told/tm-a.json").exists());
    // The sender's retry is refused again: the same message, marked as a repeat.
    fs::write(
        &found[0].0,
        json!({"event": "undeliverable-notice", "team": "tools", "id": "tm-a"}).to_string(),
    )
    .unwrap();
    let again = team_undeliverable_notices(&registry(&fixture), &state);
    assert_eq!(again[0].1["repeat"], true, "{again:?}");
}

/// An agent whose pinned harness the fake client cannot prove gone is not dead.
#[test]
fn unknown_liveness_is_not_dead() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    assert!(!fixture.manager().harness_dead("coord-old"));
}

/// Review of the fix, finding 3: `agent-teams init --coordinator-self` writes a pinned process
/// and no registry. A handover moves a pin to exactly the old coordinator's harness onto the
/// new one's, and leaves a pin to any other process alone.
#[test]
fn coordinator_set_moves_a_registryless_pin_from_the_old_harness_to_the_new() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-self");
    let pinned = |team: &str, pid: u64| {
        let dir = state.join("teams.d").join(team);
        fs::create_dir_all(&dir).unwrap();
        let document = json!({
            "schema": "agent-teams-declaration/v1", "team": team,
            "deliverer": {"kind": "hook-inbox"},
            "coordinator": {"designation": "pinned", "harness_identity": Fake::harness(pid)},
            "accepts_from": [], "limits": {},
        });
        agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
        dir.join("declaration.json")
    };
    let ours = pinned("tools", 88);
    let theirs = pinned("other", 77);
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    let handover = &report["team_declarations"];
    assert_eq!(handover["checked"], 1, "{report}");
    assert_eq!(
        handover["fixed"][0]["repinned_designation"], true,
        "{report}"
    );
    let moved = agent::read_private_json(&ours).unwrap();
    assert_eq!(
        moved["coordinator"]["harness_identity"],
        json!(Fake::harness(89))
    );
    let left = agent::read_private_json(&theirs).unwrap();
    assert_eq!(
        left["coordinator"]["harness_identity"],
        json!(Fake::harness(77))
    );
}

/// Review of the fix, finding G: when the old coordinator's record is already gone (stopped
/// first, or retired dead), a deliverer pinned to its name is still recognised and unpinned.
#[test]
fn coordinator_set_unpins_the_old_name_after_its_record_is_gone() {
    let fixture = Fixture::new();
    register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    let state = fixture.root.join("teams-state-gone");
    let path = write_team_declaration(
        &state,
        "tools",
        &canonical_registry(&fixture),
        json!({"deliverer": {"kind": "agentctl-queue", "registry": canonical_registry(&fixture), "agent": "coord-old"}}),
    );
    fs::remove_dir_all(agent_directory(&fixture, "coord-old")).unwrap();
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    assert_eq!(
        report["team_declarations"]["fixed"][0]["was_pinned"], "coord-old",
        "{report}"
    );
    let fixed = agent::read_private_json(&path).unwrap();
    assert!(fixed["deliverer"].get("agent").is_none(), "{fixed}");
}

/// Review round 2, finding G: a registry-less pin to the old coordinator's harness is moved
/// even when the old coordinator was stopped (archived) before `coordinator set`.
#[test]
fn coordinator_set_moves_a_registryless_pin_of_an_archived_coordinator() {
    let fixture = Fixture::new();
    let token = register(&fixture, "coord-old", 88);
    register(&fixture, "coord-new", 89);
    let manager = fixture.manager();
    manager
        .coordinator_set_in("coord-old", &fixture.root.join("none"))
        .unwrap();
    // Archive the old record as a stop does.
    let archive = registry(&fixture).join("archive");
    fs::create_dir_all(&archive).unwrap();
    fs::rename(
        agent_directory(&fixture, "coord-old"),
        archive.join(format!("coord-old-{token}")),
    )
    .unwrap();
    let state = fixture.root.join("teams-state-archived-self");
    let dir = state.join("teams.d").join("tools");
    fs::create_dir_all(&dir).unwrap();
    let document = json!({
        "schema": "agent-teams-declaration/v1", "team": "tools",
        "deliverer": {"kind": "hook-inbox"},
        "coordinator": {"designation": "pinned", "harness_identity": Fake::harness(88)},
        "accepts_from": [], "limits": {},
    });
    agent::atomic_json(&dir.join("declaration.json"), &document).unwrap();
    let report = manager.coordinator_set_in("coord-new", &state).unwrap();
    assert_eq!(
        report["team_declarations"]["fixed"][0]["repinned_designation"], true,
        "{report}"
    );
    let moved = agent::read_private_json(&dir.join("declaration.json")).unwrap();
    assert_eq!(
        moved["coordinator"]["harness_identity"],
        json!(Fake::harness(89))
    );
}

/// A fake Herdr socket at `path` that answers `connections` requests, `tab.list` with `tabs`
/// (tab IDs of workspace `workspace`, front first) and `tab.move` with success, and records
/// every request.
fn fake_herdr_socket(
    path: &Path,
    workspace: &str,
    tabs: &[&str],
    connections: usize,
) -> (Arc<Mutex<Vec<Value>>>, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let listed: Vec<Value> = tabs
        .iter()
        .enumerate()
        // Creation numbers that run against the shown order, as after a tab was moved.
        .map(
            |(index, tab)| json!({"tab_id": tab, "workspace_id": workspace, "number": 100 - index}),
        )
        .collect();
    let server = std::thread::spawn(move || {
        for _ in 0..connections {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str() {
                Some("tab.list") => json!({"tabs": listed}),
                _ => json!({"tabs": []}),
            };
            let mut reply =
                serde_json::to_vec(&json!({"id": request["id"], "result": result})).unwrap();
            reply.push(b'\n');
            (&stream).write_all(&reply).unwrap();
            seen.lock().unwrap().push(request);
        }
    });
    (requests, server)
}

/// Register `agent_name` in Herdr workspace `workspace`, launched with `profile`.
fn register_in(fixture: &Fixture, agent_name: &str, pid: u64, profile: Option<&str>) {
    register(fixture, agent_name, pid);
    let manager = fixture.manager();
    let mut record = manager.load(agent_name).unwrap();
    record.workspace_id = Some("w1".to_owned());
    record.profile = profile.map(str::to_owned);
    manager.save(&record).unwrap();
}

#[test]
fn a_subcoord_tab_moves_to_its_canonical_index() {
    // #2950 agentctl-tab-ordering-policy: `sub` is a coordinator because
    // `leaf` reports to it. Its tab moves just after the designated
    // lead's tab, ahead of the workers.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "sub", 83, None);
    register_in(&fixture, "leaf", 84, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(
        &socket,
        "w1",
        &["lead-tab", "worker-1-tab", "sub-tab", "leaf-tab"],
        3,
    );
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("sub", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, Some(1));
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0]["method"], "tab.list");
    assert_eq!(requests[0]["params"], json!({"workspace_id": "w1"}));
    assert_eq!(requests[1]["method"], "tab.move");
    assert_eq!(
        requests[1]["params"],
        json!({"tab_id": "sub-tab", "insert_index": 1})
    );
    // Bring-forward canonicalises the workspace, so the worker that
    // sat between the subcoord and its report also moves behind it.
    assert_eq!(
        requests[2]["params"],
        json!({"tab_id": "leaf-tab", "insert_index": 2})
    );
}

#[test]
fn a_stale_claimant_cannot_downgrade_a_tabs_key_in_bring_forward() {
    // #2950 agentctl-tab-ordering-policy: duplicate tab claims in
    // bring-forward count only as hygiene counts them — verified
    // claims only, a verified seat claim over a viewer claim, and
    // the strongest verified key of one kind — so neither a stale
    // seat duplicate nor a viewer claim on the lead's tab can
    // downgrade the lead tab to a worker's key.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "sub", 82, None);
    register_in(&fixture, "leaf", 83, None);
    register_in(&fixture, "aa-stale", 84, None);
    register_in(&fixture, "zz-stale", 85, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    // `aa-stale` seat-claims the lead's tab; `zz-stale` viewer-claims it.
    let mut stale = manager.load("aa-stale").unwrap();
    stale.tab_id = Some("lead-tab".to_owned());
    manager.save(&stale).unwrap();
    manager
        .set_viewer_tab("zz-stale", Some("lead-tab".to_owned()))
        .unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(
        &socket,
        "w1",
        &["zz-stale-tab", "lead-tab", "sub-tab", "leaf-tab"],
        4,
    );
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("sub", &socket)
        .unwrap();
    server.join().unwrap();
    // The lead tab keeps the lead key, so the subcoord's canonical
    // index is 1, behind it — not 0, ahead of a downgraded tab.
    assert_eq!(moved, Some(1));
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[1]["params"],
        json!({"tab_id": "lead-tab", "insert_index": 0})
    );
    assert_eq!(
        requests[2]["params"],
        json!({"tab_id": "sub-tab", "insert_index": 1})
    );
}

#[test]
fn the_designated_coordinator_tab_moves_to_the_front_whatever_its_profile() {
    let fixture = Fixture::new();
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "lead", 84, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("herdr.sock");
    let (requests, server) = fake_herdr_socket(&socket, "w1", &["worker-1-tab", "lead-tab"], 2);
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, Some(0));
    assert_eq!(
        requests.lock().unwrap()[1]["params"],
        json!({"tab_id": "lead-tab", "insert_index": 0})
    );
}

#[test]
fn a_coordinator_profile_with_zero_reports_no_longer_moves_its_tab() {
    // #2950: the owner definition governs — a coordinator profile with
    // no direct reports ranks as a worker, so its tab stays. The same
    // holds for a plain worker, and for a designated coordinator
    // already first (the socket is listed, nothing moves).
    let fixture = Fixture::new();
    register_in(&fixture, "worker-1", 82, None);
    register_in(&fixture, "coord-a", 81, Some("coordinator"));
    register_in(&fixture, "lead", 84, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("herdr.sock");
    for name in ["worker-1", "coord-a"] {
        assert_eq!(
            fixture
                .manager()
                .bring_coordinator_tab_forward_through(name, &socket),
            Ok(None),
            "{name} is no coordinator or liaison: Herdr is never asked"
        );
    }
    let (requests, server) = fake_herdr_socket(&socket, "w1", &["lead-tab", "worker-1-tab"], 1);
    let moved = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap();
    server.join().unwrap();
    assert_eq!(moved, None);
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[test]
fn an_unreachable_herdr_socket_is_an_error_for_the_caller_to_report() {
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    fixture.manager().coordinator_set("lead").unwrap();
    let socket = fixture.root.join("no-such-herdr.sock");
    let error = fixture
        .manager()
        .bring_coordinator_tab_forward_through("lead", &socket)
        .unwrap_err();
    assert!(error.contains("cannot connect"), "{error}");
}

#[test]
fn list_order_matches_tab_order_under_the_owner_policy() {
    // #2950 agentctl-tab-ordering-policy, end to end on one fixture:
    // the designated lead (two transitive reports through `sub`), the
    // bridge-target liaison, the subcoord, the thread-pinned worker,
    // then workers by name — and the `list` order equals the canonical
    // tab order of the same agents.
    let fixture = Fixture::new();
    register_in(&fixture, "lead", 81, None);
    register_in(&fixture, "liaison", 82, None);
    register_in(&fixture, "sub", 83, None);
    register_in(&fixture, "leaf", 84, None);
    let pinned_token = register(&fixture, "pinned-one", 85);
    let ended_token = register(&fixture, "ended-one", 86);
    register_in(&fixture, "aardvark", 87, None);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    // One discovered bridge targeting the liaison, with an active
    // binding pinning `pinned-one` and an ended one for `ended-one`.
    let state_dir = registry(&fixture).join("bridges").join("slack");
    let mut config = crate::chat_runtime::tests::config();
    config.agent_name = "liaison".to_owned();
    let state = crate::chat_runtime::BridgeState::initialize(&state_dir, config).unwrap();
    let binding = |thread: &str, name: &str, token: &str, state_name: &str| {
        crate::chat_runtime::bang::ThreadBinding {
            channel_id: "c1".to_owned(),
            thread_id: thread.to_owned(),
            agent_name: name.to_owned(),
            agent_token: token.to_owned(),
            root_message_id: format!("m-{thread}"),
            opened_at_millis: 1,
            state: state_name.to_owned(),
            ended_reason: (state_name == "ended").then(|| "agent-stopped".to_owned()),
            parent_notice_id: format!("chat-bind-{thread}"),
            parent_notified: true,
            replaced_by: None,
            replaced_notice_body: None,
        }
    };
    state
        .save_thread_bindings(&[
            binding("t1", "pinned-one", &pinned_token, "active"),
            binding("t2", "ended-one", &ended_token, "ended"),
        ])
        .unwrap();

    let listed: Vec<String> = manager
        .list_showing_no_probe(false)
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    let want = vec![
        "lead".to_owned(),
        "liaison".to_owned(),
        "sub".to_owned(),
        "pinned-one".to_owned(),
        "aardvark".to_owned(),
        "ended-one".to_owned(),
        "leaf".to_owned(),
    ];
    assert_eq!(listed, want, "list order");
    // The same fixture's canonical tab order agrees agent for agent.
    let facts = manager.ordering_facts();
    let keys = facts.key_map(&listed);
    let tab_entries: Vec<(String, crate::tab_order::OrderKey)> = listed
        .iter()
        .rev()
        .map(|name| (format!("t-{name}"), keys[name].clone()))
        .collect();
    let tab_order: Vec<String> = crate::tab_order::canonical_tabs(&tab_entries)
        .into_iter()
        .map(|tab| tab.trim_start_matches("t-").to_owned())
        .collect();
    assert_eq!(tab_order, want, "tab order matches list order");
}

#[test]
fn tree_children_order_coordinators_before_workers() {
    // #2950: siblings in the control tree order by the shared key, so
    // the subcoord precedes the worker whose name sorts earlier.
    let fixture = Fixture::new();
    register(&fixture, "lead", 81);
    register(&fixture, "sub", 82);
    register(&fixture, "leaf", 83);
    register(&fixture, "aardvark", 84);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    manager
        .manage("aardvark", ManageAction::By("lead".to_owned()))
        .unwrap();
    let tree = manager.tree().unwrap();
    let children: Vec<&str> = tree["roots"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["name"].as_str().unwrap())
        .collect();
    assert_eq!(children, ["sub", "aardvark"]);
}

#[test]
fn an_invalid_designation_designates_nobody_and_keeps_children_counts() {
    // #2950: a designation whose schema the Rust validation rejects
    // designates nobody for ordering, and children counts — which
    // read edges only — stay true instead of zeroing.
    let fixture = Fixture::new();
    register(&fixture, "lead", 81);
    register(&fixture, "sub", 82);
    register(&fixture, "leaf", 83);
    let manager = fixture.manager();
    manager.coordinator_set("lead").unwrap();
    manager
        .manage("sub", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager
        .manage("leaf", ManageAction::By("sub".to_owned()))
        .unwrap();
    let path = registry(&fixture).join("coordinator.json");
    let mut designation: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    designation["schema"] = json!("agentctl-coordinator/v2");
    agent::atomic_json(&path, &designation).unwrap();
    let manager = fixture.manager();
    assert_eq!(manager.ordering_facts().designated, None);
    assert_eq!(manager.children_count("lead"), 1);
    assert_eq!(
        manager.children_counts(),
        BTreeMap::from([
            ("lead".to_owned(), 1),
            ("leaf".to_owned(), 0),
            ("sub".to_owned(), 1),
        ])
    );
}

#[test]
fn manages_follows_managed_by_edges_at_any_depth() {
    // #2322: the coordinator-lean hook lets send and interrupt name only an
    // agent whose managed_by chain leads to the lean agent.
    let fixture = Fixture::new();
    register(&fixture, "coordinator", 88);
    register(&fixture, "lieutenant", 77);
    register(&fixture, "worker", 66);
    register(&fixture, "stranger", 55);
    let manager = fixture.manager();
    manager
        .manage("lieutenant", ManageAction::By("coordinator".to_owned()))
        .unwrap();
    manager
        .manage("worker", ManageAction::By("lieutenant".to_owned()))
        .unwrap();
    assert!(manager.manages("lieutenant", "worker"));
    assert!(manager.manages("coordinator", "worker"), "two levels down");
    assert!(manager.manages("coordinator", "lieutenant"));
    assert!(
        !manager.manages("worker", "coordinator"),
        "edges point up only"
    );
    assert!(!manager.manages("coordinator", "stranger"));
    assert!(!manager.manages("coordinator", "coordinator"));
    assert!(!manager.manages("coordinator", "nobody"));
}

#[test]
fn start_managed_by_is_explicit_and_ancestry_disagreement_warns() {
    // #2996: --managed-by records the lieutenant with proof assigned,
    // created_by keeps the ancestry-proved caller, and the mismatch
    // is said. No environment name is ever proof.
    let fixture = Fixture::new();
    register(&fixture, "caller", 77);
    let lieutenant = register(&fixture, "lieutenant", 88);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .set_start_managed_by("worker", Some("lieutenant"))
        .unwrap();
    manager
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    let document = record(&fixture, "worker");
    assert_eq!(document["created_by"]["agent"], "caller");
    assert_eq!(document["created_by"]["proof"], "harness-ancestry");
    assert_eq!(document["managed_by"]["agent"], "lieutenant");
    assert_eq!(document["managed_by"]["token"], lieutenant);
    assert_eq!(document["managed_by"]["proof"], "assigned");
    let warning = manager.take_start_edge_warning().expect("mismatch warns");
    assert!(
        warning.contains("lieutenant") && warning.contains("caller"),
        "{warning}"
    );
    assert!(manager.take_start_edge_warning().is_none());
    assert!(manager
        .set_start_managed_by("next", Some("missing"))
        .is_err());
    assert!(manager
        .set_start_managed_by("lieutenant", Some("lieutenant"))
        .is_err());

    // No proved caller and no explicit manager warns too, instead of
    // silently losing the edge; --no-edges stays quiet.
    let human = Fixture::new();
    let manager = human.manager();
    manager
        .start(
            "worker",
            &human.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                ..StartOptions::default()
            },
        )
        .unwrap();
    assert!(record(&human, "worker").get("managed_by").is_none());
    assert!(manager
        .take_start_edge_warning()
        .is_some_and(|warning| warning.contains("--managed-by")),);
}

/// The owner-console proof a raw-slash test passes in, as the CLI
/// computes it from the console's own authentication.
fn owner_console_ok() -> std::result::Result<(String, String), String> {
    Ok(("owner".to_owned(), "/dev/pts/1".to_owned()))
}

fn owner_console_err() -> std::result::Result<(String, String), String> {
    Err("console needs a terminal on standard input".to_owned())
}

#[test]
fn raw_slash_standing_is_designated_then_manager_then_coordinator_tier() {
    // #2838 agentctl-model-failure-idle: a designated coordinator
    // beside boss -> lieutenant -> lane, plus an unmanaged agent.
    let fixture = Fixture::new();
    let coordinator = register(&fixture, "coordinator", 88);
    let boss = register(&fixture, "boss", 99);
    let lieutenant = register(&fixture, "lieutenant", 77);
    register(&fixture, "lane", 66);
    register(&fixture, "loner", 55);
    let mut manager = fixture.manager();
    manager.coordinator_set("coordinator").unwrap();
    manager
        .manage("lieutenant", ManageAction::By("boss".to_owned()))
        .unwrap();
    manager
        .manage("lane", ManageAction::By("lieutenant".to_owned()))
        .unwrap();

    manager.caller_ancestry = called_from(&[88]);
    let proven = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "coordinator");
    assert_eq!(proven.proof, "designated-coordinator");
    assert_eq!(proven.sender_token.as_deref(), Some(coordinator.as_str()));

    // The boss manages the lane only indirectly, and also has a live
    // direct report: manager standing wins the precedence.
    manager.caller_ancestry = called_from(&[99]);
    let proven = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "boss");
    assert_eq!(proven.proof, "manager");
    assert_eq!(proven.sender_token.as_deref(), Some(boss.as_str()));

    // The queue reauthorizes inside the delivery lock and queues the
    // bare line in inbox.v2 under that fresh provenance, recorded.
    manager
        .queue_identified_raw_slash(
            "lane",
            "/compact",
            None,
            None,
            Some("raw-1"),
            &owner_console_err,
        )
        .unwrap();
    let queue = manager.queue("lane").unwrap();
    let item: Value =
        serde_json::from_slice(&fs::read(queue.join("inbox.v2/raw-1.json")).unwrap()).unwrap();
    assert_eq!(item["text"], "/compact", "{item}");
    assert_eq!(item["raw"], true, "{item}");
    assert_eq!(item["sender_agent"], "boss", "{item}");
    assert_eq!(
        item["raw_slash"],
        json!({"sender": "boss", "proof": "manager", "sender_token": boss}),
        "{item}"
    );
    assert!(!queue.join("inbox/raw-1.json").exists());

    // The lieutenant does not manage the loner, but its live direct
    // report puts it in the coordinator tier.
    manager.caller_ancestry = called_from(&[77]);
    let proven = manager
        .authorize_raw_slash("loner", owner_console_err())
        .unwrap();
    assert_eq!(proven.sender, "lieutenant");
    assert_eq!(proven.proof, "coordinator-tier");
    assert_eq!(proven.sender_token.as_deref(), Some(lieutenant.as_str()));

    // A proved worker with no standing refuses, even with the owner
    // console in hand: a lane never borrows the owner's terminal.
    manager.caller_ancestry = called_from(&[66]);
    let error = manager
        .authorize_raw_slash("loner", owner_console_ok())
        .unwrap_err();
    assert!(
        error.to_string().contains("no live direct report"),
        "{error}"
    );
}

#[test]
fn raw_slash_refuses_stale_stopped_and_ambiguous_callers_without_owner_fallthrough() {
    let fixture = Fixture::new();
    register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();

    // A stale token (a former generation, or the name reused since a
    // relay captured it) refuses through the shared snapshot check.
    let error = manager
        .authorize_raw_slash_with_proved_caller(
            "target",
            Some(("lead".to_owned(), "lead-earlier-generation".to_owned())),
            owner_console_ok(),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("not its current token"),
        "{error}"
    );

    // A stopped direct report is no coordinator tier.
    let mut child = manager.load("child").unwrap();
    child.lifecycle = "stopped".to_owned();
    manager.save(&child).unwrap();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(
        error.to_string().contains("no live direct report"),
        "{error}"
    );

    // A proved but stopped caller refuses as stopped, not as owner.
    let mut lead = manager.load("lead").unwrap();
    lead.lifecycle = "stopped".to_owned();
    manager.save(&lead).unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("stopped"), "{error}");

    // Two records pinning the same nearest harness prove nobody.
    let ambiguous = Fixture::new();
    register(&ambiguous, "one", 77);
    register(&ambiguous, "two", 77);
    register(&ambiguous, "target", 55);
    let mut manager = ambiguous.manager();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");
}

#[test]
fn raw_slash_without_a_registered_caller_needs_the_owner_console() {
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    // No ancestry pin at any depth. The authorization never reads the
    // environment, so an AGENTCTL_AGENT naming the lane would prove
    // nothing either; the tests do not mutate process-global env.
    manager.caller_ancestry = called_from(&[]);
    let error = manager
        .authorize_raw_slash("lane", owner_console_err())
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("proved coordinator"), "{message}");
    assert!(message.contains("owner console"), "{message}");
    assert!(message.contains("needs a terminal"), "{message}");

    let proven = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap();
    assert_eq!(proven.sender, "owner");
    assert_eq!(proven.proof, "owner-console");
    assert_eq!(proven.sender_token, None);
}

#[test]
fn raw_slash_refuses_an_unprovable_target_before_queueing() {
    // #2838: eligibility is preflight, not a not-staged refusal repeated
    // by every drain behind a pending item.
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[]);
    for (harness, adapter, wanted) in [
        ("agy", "herdr", "agy"),
        ("unknown", "herdr", "unknown"),
        ("codex", "herdr-relay", "root slot relay"),
    ] {
        let mut record = manager.load("lane").unwrap();
        record.harness = harness.to_owned();
        record.adapter = adapter.to_owned();
        record.launch_spec = None;
        manager.save(&record).unwrap();
        let error = manager
            .authorize_raw_slash("lane", owner_console_ok())
            .unwrap_err();
        assert!(error.to_string().contains(wanted), "{harness}: {error}");
        assert!(
            error.to_string().contains("nothing was queued"),
            "{harness}: {error}"
        );
    }
    // The record's own gates ride the same preflight, so a multi-target
    // send refuses a paused later target before an earlier copy is typed.
    let mut record = manager.load("lane").unwrap();
    record.adapter = "herdr".to_owned();
    record.paused = true;
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("paused"), "{error}");
    record.paused = false;
    record.lifecycle = "stopped".to_owned();
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("stopped"), "{error}");
    record.lifecycle = "running".to_owned();
    record.pane_id = None;
    manager.save(&record).unwrap();
    let error = manager
        .authorize_raw_slash("lane", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("no confirmed pane"), "{error}");
}

#[test]
fn a_raw_slash_id_is_never_urgent_and_a_failed_one_is_never_another_command() {
    // #2838: naming a pending raw slash id on an ordinary urgent send
    // must not press Escape to free its pane, and a queue-only `/clear`
    // must not requeue a failed untyped `/compact` under that id.
    let fixture = Fixture::new();
    register(&fixture, "lane", 66);
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[]);
    manager
        .queue_identified_raw_slash(
            "lane",
            "/compact",
            None,
            None,
            Some("raw-1"),
            &owner_console_ok,
        )
        .unwrap();
    let queue = manager.queue("lane").unwrap();
    let error = manager
        .send_urgent(
            "lane",
            "an ordinary urgent prompt",
            DrainOptions::default(),
            Some("raw-1"),
            Duration::ZERO,
        )
        .unwrap_err();
    assert!(error.to_string().contains("never urgent"), "{error}");
    assert!(queue.join("inbox.v2/raw-1.json").exists());
    assert!(fixture.client.runs.lock().unwrap().is_empty());

    fs::rename(
        queue.join("inbox.v2/raw-1.json"),
        queue.join("failed/raw-1.json"),
    )
    .unwrap();
    let error = manager
        .queue_identified_raw_slash(
            "lane",
            "/clear",
            None,
            None,
            Some("raw-1"),
            &owner_console_ok,
        )
        .unwrap_err();
    assert!(error.to_string().contains("different item"), "{error}");
    assert!(queue.join("failed/raw-1.json").exists());
    assert!(!queue.join("inbox.v2/raw-1.json").exists());
}

#[test]
fn raw_slash_refuses_an_edge_token_two_records_answer_to() {
    // #2838: a former token held twice makes the managed_by edge naming
    // it ambiguous, whichever record lookup order would reach first.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "other", 44);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    let mut other = manager.load("other").unwrap();
    other
        .extra
        .insert("former_tokens".to_owned(), json!([lead]));
    manager.save(&other).unwrap();
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");
}

#[test]
fn a_relay_holder_pinned_by_two_generations_proves_nobody() {
    // #2838: a worker and an agent with standing, distinct tokens,
    // pinning one harness. The local check always refused that tie;
    // the relay's holder lookup took whichever record came first, so
    // the same process could authorize through the box.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    let worker = register(&fixture, "worker", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    assert_ne!(lead, worker);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    let ancestry = called_from(&[77]).unwrap().unwrap();
    let error = manager.agent_for_holder_ancestry(&ancestry).unwrap_err();
    assert!(error.contains("ambiguous"), "{error}");
    // Ordinary ancestry attribution proves nobody either, and a proof
    // captured before the second pin appeared refuses in the snapshot.
    manager.caller_ancestry = called_from(&[77]);
    assert!(manager.caller_edge().is_none());
    let error = manager
        .authorize_raw_slash_with_proved_caller(
            "target",
            Some(("lead".to_owned(), lead)),
            owner_console_ok(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"), "{error}");

    // One pin at the nearest harness still proves that agent.
    let alone = Fixture::new();
    register(&alone, "lead", 77);
    register(&alone, "target", 55);
    assert_eq!(
        alone
            .manager()
            .agent_for_holder_ancestry(&ancestry)
            .unwrap()
            .map(|record| record.name),
        Some("lead".to_owned())
    );
}

#[test]
fn a_relay_holder_proof_keeps_the_record_its_ancestry_matched() {
    // #2838: capture took the matched name and read the record again,
    // so a same-name replacement between the two reads lent the proof
    // a token and identity that were never the holder's ancestor —
    // and the re-assertion then confirmed the replacement.
    let fixture = Fixture::new();
    let lead = register(&fixture, "lead", 77);
    register(&fixture, "target", 55);
    let manager = fixture.manager();
    let ancestry = called_from(&[77]).unwrap().unwrap();
    let matched = manager
        .agent_for_holder_ancestry(&ancestry)
        .unwrap()
        .expect("the holder's ancestor");
    assert_eq!(matched.name, "lead");
    assert_eq!(matched.token, lead);
    assert_eq!(matched.identity, Some((77, 77)));

    // The name is replaced by another generation, pinning a process
    // that is no ancestor of the holder.
    let path = agent_directory(&fixture, "lead").join("agent.json");
    let mut document = record(&fixture, "lead");
    document["token"] = json!("replacement-generation");
    document["harness_identity"] = json!(Fake::harness(88));
    agent::atomic_json(&path, &document).unwrap();

    let now = manager.relay_sender_record("lead").unwrap();
    assert_ne!(now, matched, "not vacuous: the name names another record");
    assert_eq!(matched.token, lead);
    assert_eq!(matched.identity, Some((77, 77)));
    assert_eq!(
        manager.agent_for_holder_ancestry(&ancestry).unwrap(),
        None,
        "the replacement was never the holder's ancestor"
    );
}

#[test]
fn raw_slash_refuses_a_registry_snapshot_with_an_unreadable_record() {
    // #2838: dropped, a malformed record pinning the caller's harness
    // (or answering to a resolved token) made an ambiguous registry
    // read as a clean one. Listings may skip it; authorization may not.
    let fixture = Fixture::new();
    register(&fixture, "lead", 77);
    register(&fixture, "child", 66);
    register(&fixture, "target", 55);
    let mut manager = fixture.manager();
    manager
        .manage("child", ManageAction::By("lead".to_owned()))
        .unwrap();
    manager.caller_ancestry = called_from(&[77]);
    manager
        .authorize_raw_slash("target", owner_console_err())
        .unwrap();

    register(&fixture, "broken", 77);
    let path = agent_directory(&fixture, "broken").join("agent.json");
    let mut document = record(&fixture, "broken");
    document["token"] = json!(7);
    agent::atomic_json(&path, &document).unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("broken") && message.contains("cannot be read"),
        "{message}"
    );
    assert!(message.contains("nothing was queued"), "{message}");

    fs::write(&path, "{ not json").unwrap();
    let error = manager
        .authorize_raw_slash("target", owner_console_ok())
        .unwrap_err();
    assert!(error.to_string().contains("cannot be read"), "{error}");
}

#[test]
fn raw_slash_authorizes_after_the_delivery_lock_wait_not_before_it() {
    // #2838: the send is visibly waiting for the target's lifecycle
    // lock when the registry changes under it, so only an authorization
    // inside that lock can see the change. Before, eligibility alone
    // was rechecked there and the stale provenance queued against the
    // new record.
    for (case, queue_only, wanted) in [
        ("revoked", true, "no live direct report"),
        ("stopped", false, "stopped"),
        ("replaced", true, "does not manage"),
    ] {
        let fixture = Fixture::new();
        register(&fixture, "lead", 77);
        register(&fixture, "child", 66);
        register(&fixture, "lane", 55);
        let mut manager = fixture.manager();
        let managed = if case == "revoked" { "child" } else { "lane" };
        manager
            .manage(managed, ManageAction::By("lead".to_owned()))
            .unwrap();
        manager.caller_ancestry = called_from(&[77]);
        // The preflight a caller runs first passes, every time.
        manager
            .authorize_raw_slash("lane", owner_console_err())
            .unwrap();
        let holder = manager.lock("lane").expect("first lock is free");
        let outcome = std::thread::scope(|scope| {
            let sender = scope.spawn(|| {
                let mut manager = fixture.manager();
                manager.caller_ancestry = called_from(&[77]);
                let sent = if queue_only {
                    manager.queue_identified_raw_slash(
                        "lane",
                        "/compact",
                        None,
                        None,
                        Some("raw-lock"),
                        &owner_console_err,
                    )
                } else {
                    manager.send_identified_raw_slash(
                        "lane",
                        "/compact",
                        DrainOptions::default(),
                        Some("raw-lock"),
                        None,
                        &owner_console_err,
                    )
                };
                sent.map(|_| ()).map_err(|error| error.to_string())
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while crate::lock_wait::contention(&registry(&fixture), "lane")["waiters"]
                .as_array()
                .map_or(0, Vec::len)
                < 1
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                crate::lock_wait::contention(&registry(&fixture), "lane")["waiters"]
                    .as_array()
                    .map_or(0, Vec::len),
                1,
                "{case}: the send must be waiting for the lock"
            );
            match case {
                "revoked" => {
                    let mut child = manager.load("child").unwrap();
                    child.lifecycle = "stopped".to_owned();
                    manager.save(&child).unwrap();
                }
                "stopped" => {
                    let mut lane = manager.load("lane").unwrap();
                    lane.lifecycle = "stopped".to_owned();
                    manager.save(&lane).unwrap();
                }
                _ => {
                    // A new generation under the name, managing nobody
                    // and managed by nobody.
                    let mut lane = manager.load("lane").unwrap();
                    lane.token = "lane-replacement".to_owned();
                    lane.set_edge(crate::subagents::control::MANAGED_BY, None);
                    manager.save(&lane).unwrap();
                }
            }
            drop(holder);
            sender.join().unwrap()
        });
        let error = outcome.unwrap_err();
        assert!(error.contains(wanted), "{case}: {error}");
        assert!(
            !manager
                .queue("lane")
                .unwrap()
                .join("inbox.v2/raw-lock.json")
                .exists(),
            "{case}: nothing was queued"
        );
    }
}

fn coordinator_handoff_profile(fixture: &Fixture) {
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "--quiet"])
        .current_dir(&fixture.root)
        .status()
        .unwrap()
        .success());
    fs::write(
        fixture.root.join(".git/info/exclude"),
        ".agentctl/profiles.json\n",
    )
    .unwrap();
    let profiles = fixture.root.join(".agentctl");
    agent::create_private_directory(&profiles, "test profile directory", false, false).unwrap();
    agent::atomic_json(
        &profiles.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "profiles": {
                "operator": {
                    "harness": "codex", "mode": "interactive", "argv": ["--yolo"]
                }
            }
        }),
    )
    .unwrap();
}

fn coordinator_handoff_agent(fixture: &Fixture, name: &str, pid: u64) {
    register(fixture, name, pid);
    let manager = fixture.manager();
    let mut record = manager.load(name).unwrap();
    let pane = format!("{name}-pane");
    record.cwd = fixture.root.display().to_string();
    record.workspace_id = Some("workspace".to_owned());
    record.terminal_id = Some(fixture.client.terminal(&pane));
    fixture
        .client
        .labels
        .lock()
        .unwrap()
        .insert(format!("{name}-tab"), name.to_owned());
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: pane.clone(),
        tab_id: format!("{name}-tab"),
        workspace_id: "workspace".to_owned(),
    });
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert(pane.clone(), pid);
    fixture
        .client
        .herdr_names
        .lock()
        .unwrap()
        .insert(name.to_owned(), pane.clone());
    let session = format!("{name}-conversation");
    record.session_agent = Some("codex".to_owned());
    record.session_value = Some(session.clone());
    record.native_session = Some(NativeSession::new("codex", &session, "observed"));
    fixture.client.launches.lock().unwrap().insert(
        pane,
        ("codex".to_owned(), vec!["--session-id".to_owned(), session]),
    );
    fixture.client.report_session.store(true, Ordering::Relaxed);
    fixture
        .client
        .fresh_presentations
        .store(true, Ordering::Relaxed);
    fixture.client.started.store(true, Ordering::Relaxed);
    manager.save(&record).unwrap();
}

#[test]
fn coordinator_handoff_reopens_and_verifies_the_planned_successor_and_lanes() {
    let fixture = Fixture::new();
    coordinator_handoff_profile(&fixture);
    coordinator_handoff_agent(&fixture, "old", 81);
    coordinator_handoff_agent(&fixture, "manager", 82);
    coordinator_handoff_agent(&fixture, "nested", 83);
    let manager = fixture.manager();
    manager.coordinator_set("old").unwrap();
    manager
        .manage("nested", ManageAction::By("manager".to_owned()))
        .unwrap();
    let plan = manager
        .plan_coordinator_handoff("new", "operator", &fixture.root)
        .unwrap();
    assert_eq!(plan["phase"], "planned");
    assert_eq!(plan["lanes"][0]["direct"], true);
    assert_eq!(plan["lanes"][1]["parent"], "manager");
    let id = plan["id"].as_str().unwrap();
    assert!(manager.prepare_coordinator_handoff("wrong").is_err());
    assert!(manager.prepare_coordinator_handoff(id).is_err());

    coordinator_handoff_agent(&fixture, "new", 84);
    let mut successor = manager.load("new").unwrap();
    successor.profile = Some("operator".to_owned());
    successor.set_purpose(plan["launch_purpose"].as_str());
    successor.arguments = vec!["--yolo".to_owned()];
    successor.user_args = Some(successor.arguments.clone());
    let launch = handoff_start_spec(&successor);
    let mut unsafe_launch = launch.clone();
    unsafe_launch["argv"] = json!(["--yolo", "--channels=plugin:discord"]);
    successor.launch_spec = Some(unsafe_launch);
    manager.save(&successor).unwrap();
    let error = manager.prepare_coordinator_handoff(id).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("recorded launch explicitly loads"),
        "{error}"
    );
    successor.launch_spec = Some(launch);
    successor.user_args = Some(vec!["--yolo".to_owned(), "--some-other-option".to_owned()]);
    manager.save(&successor).unwrap();
    let error = manager.prepare_coordinator_handoff(id).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("do not match the checked profile"),
        "{error}"
    );
    successor.user_args = Some(successor.arguments.clone());
    manager.save(&successor).unwrap();
    fixture
        .client
        .sessionless_panes
        .lock()
        .unwrap()
        .insert("new-pane".to_owned());
    assert!(
        manager.prepare_coordinator_handoff(id).is_err(),
        "a missing conversation blocks preparation"
    );
    fixture
        .client
        .sessionless_panes
        .lock()
        .unwrap()
        .remove("new-pane");

    let restarted = fixture.manager();
    let prepared = restarted.prepare_coordinator_handoff(id).unwrap();
    assert_eq!(prepared["phase"], "prepared");
    assert_eq!(prepared["verified"], true);
    assert_eq!(prepared["routing_ready"], false);
    assert_eq!(prepared["exit_ready"], false);
    assert!(
        !prepared.to_string().contains("new-generation"),
        "status must redact tokens"
    );
    assert_eq!(restarted.prepare_coordinator_handoff(id).unwrap(), prepared);
    assert_eq!(restarted.coordinator_handoff_status().unwrap(), prepared);
    assert_eq!(restarted.coordinator_show().unwrap()["name"], "old");
    assert_eq!(record(&fixture, "nested")["managed_by"]["agent"], "manager");
    assert_eq!(
        restarted
            .plan_coordinator_handoff("new", "operator", &fixture.root)
            .unwrap(),
        prepared
    );

    successor.token = "replacement-generation".to_owned();
    restarted.save(&successor).unwrap();
    let stale = restarted.coordinator_handoff_status().unwrap();
    assert_eq!(stale["verified"], false);
    assert_eq!(stale["blocker"], "prepared successor generation changed");
    assert!(restarted.prepare_coordinator_handoff(id).is_err());
    let successor_before_abort = record(&fixture, "new");
    assert_eq!(
        restarted.abort_coordinator_handoff(id).unwrap()["phase"],
        "aborted"
    );
    assert_eq!(record(&fixture, "new"), successor_before_abort);
    assert_eq!(restarted.coordinator_show().unwrap()["name"], "old");
    assert_eq!(record(&fixture, "nested")["managed_by"]["agent"], "manager");
}

#[test]
fn coordinator_handoff_rejects_stale_inventory_and_designation_without_mutation() {
    let fixture = Fixture::new();
    coordinator_handoff_profile(&fixture);
    coordinator_handoff_agent(&fixture, "old", 81);
    coordinator_handoff_agent(&fixture, "worker", 82);
    let manager = fixture.manager();
    manager.coordinator_set("old").unwrap();
    let plan = manager
        .plan_coordinator_handoff("new", "operator", &fixture.root)
        .unwrap();
    let journal = registry(&fixture).join("coordinator-handoffs/active.json");
    let contents = fs::read(&journal).unwrap();
    assert!(manager
        .plan_coordinator_handoff("other", "operator", &fixture.root)
        .is_err());

    let mut worker = manager.load("worker").unwrap();
    worker.token = "worker-replacement".to_owned();
    manager.save(&worker).unwrap();
    let changed = manager.coordinator_handoff_status().unwrap();
    assert_eq!(changed["verified"], false);
    assert_eq!(
        changed["blocker"],
        "lane inventory or a recorded lane generation changed"
    );
    assert!(manager
        .prepare_coordinator_handoff(plan["id"].as_str().unwrap())
        .is_err());
    assert_eq!(fs::read(&journal).unwrap(), contents);

    manager.coordinator_set("worker").unwrap();
    let changed = manager.coordinator_handoff_status().unwrap();
    assert_eq!(changed["verified"], false);
    assert_eq!(
        changed["blocker"],
        "outgoing coordinator or designation generation changed"
    );
    assert_eq!(fs::read(&journal).unwrap(), contents);

    let wrong = crate::chat_runtime::random_operation_uuid().unwrap();
    assert!(manager.abort_coordinator_handoff(&wrong).is_err());
    assert_eq!(fs::read(&journal).unwrap(), contents);
    assert!(manager.abort_coordinator_handoff("../active").is_err());

    let id = plan["id"].as_str().unwrap();
    let aborted = manager.abort_coordinator_handoff(id).unwrap();
    assert_eq!(aborted["replayed"], false);
    assert_eq!(
        fs::read(aborted["archive"].as_str().unwrap()).unwrap(),
        contents
    );
    assert!(!journal.exists());
    assert!(manager.coordinator_handoff_status().is_err());
    assert_eq!(
        manager.abort_coordinator_handoff(id).unwrap()["replayed"],
        true
    );

    let fresh = manager
        .plan_coordinator_handoff("other", "operator", &fixture.root)
        .unwrap();
    assert_ne!(fresh["id"], plan["id"]);
    assert_eq!(
        manager.abort_coordinator_handoff(id).unwrap()["replayed"],
        true
    );
    assert_eq!(manager.coordinator_handoff_status().unwrap(), fresh);
    assert_eq!(manager.coordinator_show().unwrap()["name"], "worker");
}

fn handoff_start_spec(record: &AgentRecord) -> Value {
    crate::subagents::launch_spec::build(crate::subagents::launch_spec::SpecFields {
        source: "start",
        captured_at: record.created_at,
        harness: &record.harness,
        executable: None,
        argv: &record.arguments,
        cwd: &record.cwd,
        profile: record.profile.as_deref(),
        environment_names: &[],
        slot: None,
        slot_project: None,
        slot_isolation: None,
        workspace_label: None,
        native_session: None,
    })
    .unwrap()
}

fn handoff_prepared_rehome(fixture: &Fixture) -> Value {
    coordinator_handoff_profile(fixture);
    for (name, pid) in [("old", 81), ("direct", 82), ("manager", 83), ("nested", 84)] {
        coordinator_handoff_agent(fixture, name, pid);
    }
    let manager = fixture.manager();
    manager.coordinator_set("old").unwrap();
    manager
        .manage("nested", ManageAction::By("manager".to_owned()))
        .unwrap();
    let plan = manager
        .plan_coordinator_handoff("new", "operator", &fixture.root)
        .unwrap();
    coordinator_handoff_agent(fixture, "new", 85);
    let mut record = manager.load("new").unwrap();
    record.profile = Some("operator".to_owned());
    record.arguments = vec!["--yolo".to_owned()];
    record.user_args = Some(record.arguments.clone());
    record.set_purpose(plan["launch_purpose"].as_str());
    record.launch_spec = Some(handoff_start_spec(&record));
    manager.save(&record).unwrap();
    manager
        .prepare_coordinator_handoff(plan["id"].as_str().unwrap())
        .unwrap()
}

fn write_handoff_brief(fixture: &Fixture, journal_id: &str, token: &str, verified: bool) {
    let queue = fixture.manager().queue("new").unwrap();
    let processed = queue.join("processed");
    agent::create_private_directory(&processed, "test receipt directory", true, false).unwrap();
    agent::atomic_json(&processed.join("brief-1.json"), &json!({
        "id": "brief-1", "text": format!("Handoff brief {journal_id}\nRestore operator context"),
        "recipient_agent": "new", "recipient_token": agent::token_marker(token),
        "verified_submission": verified,
    })).unwrap();
}

#[test]
fn coordinator_handoff_rehome_reconciles_each_interruption_without_changing_nested_edges() {
    let fixture = Fixture::new();
    let plan = handoff_prepared_rehome(&fixture);
    let id = plan["id"].as_str().unwrap();
    let manager = fixture.manager();
    let nested = record(&fixture, "nested");
    let successor = manager.load("new").unwrap();
    assert!(manager.rehome_coordinator_handoff(id).is_err());
    assert!(manager.load("direct").unwrap().edge(MANAGED_BY).is_none());

    write_handoff_brief(&fixture, id, "wrong-generation", true);
    let mut caller = fixture.manager();
    caller.caller_ancestry = called_from(&[85]);
    assert!(caller
        .acknowledge_coordinator_handoff(id, "brief-1")
        .is_err());
    write_handoff_brief(&fixture, id, &successor.token, false);
    assert!(caller
        .acknowledge_coordinator_handoff(id, "brief-1")
        .is_err());
    write_handoff_brief(&fixture, "different-plan", &successor.token, true);
    assert!(caller
        .acknowledge_coordinator_handoff(id, "brief-1")
        .is_err());
    write_handoff_brief(&fixture, id, &successor.token, true);
    assert!(manager
        .acknowledge_coordinator_handoff(id, "brief-1")
        .is_err());
    caller
        .acknowledge_coordinator_handoff(id, "brief-1")
        .unwrap();

    // Interrupt after the first intent, then after the second edge write.
    // The absence of journal completion for either case is intentional.
    let journal_path = registry(&fixture).join("coordinator-handoffs/active.json");
    let mut journal = agent::read_private_json(&journal_path).unwrap();
    let destination = json!({
        "agent": "new", "token": successor.token,
        "registry": canonical_registry(&fixture), "proof": "assigned",
    });
    journal["moves"] = json!([
        {"lane": "direct", "destination": destination, "applied": false},
        {"lane": "manager", "destination": destination, "applied": false},
    ]);
    agent::atomic_json(&journal_path, &journal).unwrap();
    assert!(manager.abort_coordinator_handoff(id).is_err());
    manager
        .manage("manager", ManageAction::By("new".to_owned()))
        .unwrap();
    let already_moved = record(&fixture, "manager");

    let restarted = fixture.manager();
    restarted
        .manage("direct", ManageAction::By("manager".to_owned()))
        .unwrap();
    let unrelated = record(&fixture, "direct");
    assert!(restarted.rehome_coordinator_handoff(id).is_err());
    assert_eq!(record(&fixture, "direct"), unrelated);
    assert_eq!(record(&fixture, "manager"), already_moved);
    restarted.manage("direct", ManageAction::Clear).unwrap();

    let report = restarted.rehome_coordinator_handoff(id).unwrap();
    assert_eq!(report["lane_routes_verified"], true);
    assert_eq!(report["routing_ready"], false);
    assert_eq!(report["exit_ready"], false);
    assert_eq!(report["lane_moves"][0]["applied"], true);
    assert_eq!(report["lane_moves"][1]["applied"], true);
    assert_eq!(
        restarted.manager_target("direct").unwrap(),
        ("new".to_owned(), false)
    );
    assert_eq!(
        restarted.manager_target("nested").unwrap(),
        ("manager".to_owned(), false)
    );
    assert_eq!(record(&fixture, "nested"), nested);
    assert_eq!(record(&fixture, "manager"), already_moved);
    assert_eq!(restarted.coordinator_show().unwrap()["name"], "old");
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(restarted.rehome_coordinator_handoff(id).unwrap(), report);
    assert!(restarted.abort_coordinator_handoff(id).is_err());
}

#[test]
fn coordinator_handoff_rehome_refuses_replaced_lane_and_changed_designation() {
    let fixture = Fixture::new();
    let plan = handoff_prepared_rehome(&fixture);
    let id = plan["id"].as_str().unwrap();
    let mut manager = fixture.manager();
    let successor = manager.load("new").unwrap();
    write_handoff_brief(&fixture, id, &successor.token, true);
    manager.caller_ancestry = called_from(&[85]);
    manager
        .acknowledge_coordinator_handoff(id, "brief-1")
        .unwrap();
    let mut direct = manager.load("direct").unwrap();
    direct.token = "direct-replacement".to_owned();
    manager.save(&direct).unwrap();
    let failure = manager.rehome_coordinator_handoff(id).unwrap_err();
    assert!(
        failure.to_string().contains("generation changed"),
        "{failure}"
    );
    assert!(manager.load("manager").unwrap().edge(MANAGED_BY).is_none());

    manager.coordinator_set("manager").unwrap();
    let failure = manager.rehome_coordinator_handoff(id).unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("designation generation changed"),
        "{failure}"
    );
    assert!(manager.load("direct").unwrap().edge(MANAGED_BY).is_none());
    assert_eq!(
        manager.abort_coordinator_handoff(id).unwrap()["phase"],
        "aborted"
    );
}

fn claim_team_route(
    fixture: &Fixture,
    target: &str,
    id: &str,
) -> (PathBuf, Value, agent_teams::ledger::AcceptAnswer) {
    use agent_teams::{deliver, envelope, ledger, model, timeutil};
    let state = fixture.root.join("fixture-team-state");
    let ledger_path = ledger::entry_path(&state, "fixture", id);
    let declaration = model::parse_declaration(json!({
        "team": "fixture",
        "deliverer": {
            "kind": "agentctl-queue", "registry": canonical_registry(fixture),
            "agent": target, "auto_drain": false
        },
        "accepts_from": [{"sender": "peer", "kinds": ["reply"]}],
    }))
    .unwrap();
    let context = ledger::AcceptContext {
        state: &state,
        this_host: "receiver",
        declaration: &declaration,
        via: "fixture-transport",
        proof_note: "fixture peer",
        relayed_by: None,
        peer_host: "sender",
        via_chat_relay: true,
    };
    let now = timeutil::now_unix_ms();
    let envelope = envelope::build_envelope(
        id,
        id,
        "peer",
        "sender",
        10,
        "fixture-peer",
        "fixture",
        "receiver",
        "reply",
        None,
        &[],
        false,
        now,
        now + 20_000,
        Some("tm-fixture-original"),
        "Fixture inter-team message",
    );
    let deliverer = deliver::deliverer_for(
        &declaration,
        &state.join("teams.d").join("fixture"),
        &ledger_path,
    )
    .unwrap();
    let accepted = ledger::accept(&context, &envelope, deliverer.as_ref()).unwrap();
    (ledger_path, envelope, accepted)
}

#[test]
fn coordinator_handoff_acknowledges_real_notice_and_addressed_team_receipts_without_cutover() {
    let fixture = Fixture::new();
    let plan = handoff_prepared_rehome(&fixture);
    let id = plan["id"].as_str().unwrap();
    let mut manager = fixture.manager();
    let successor = manager.load("new").unwrap();
    write_handoff_brief(&fixture, id, &successor.token, true);
    manager.caller_ancestry = called_from(&[85]);
    manager
        .acknowledge_coordinator_handoff(id, "brief-1")
        .unwrap();
    assert!(manager
        .acknowledge_coordinator_route(id, "brief-1")
        .is_err());

    let chat_state = fixture.root.join("fixture-chat-state.json");
    let chat = json!({"agent": "old", "cursor": "123", "lease": "fixture"});
    agent::atomic_json(&chat_state, &chat).unwrap();
    *fixture.client.receipt.lock().unwrap() = Some(crate::submission::SubmissionReceipt {
        key: "Enter",
        key_presses: 1,
        elapsed: Duration::ZERO,
        evidence: "fake composer confirmed the exact prompt".to_owned(),
        printed: true,
        settled: true,
        queued: false,
    });
    let old_notice = crate::agent_watch::emit_handoff_fixture_notice(
        &fixture.client,
        &registry(&fixture),
        "direct",
        unix_seconds() - 10.0,
    );
    manager.rehome_coordinator_handoff(id).unwrap();
    let failure = manager
        .acknowledge_coordinator_route(id, &old_notice)
        .unwrap_err();
    assert!(
        failure.to_string().contains("outgoing queue delivered"),
        "{failure}"
    );

    let notice = crate::agent_watch::emit_handoff_fixture_notice(
        &fixture.client,
        &registry(&fixture),
        "direct",
        unix_seconds(),
    );
    let queue = manager.queue("new").unwrap();
    let notice_path = queue.join("processed").join(format!("{notice}.json"));
    let notice_record = agent::read_private_json(&notice_path).unwrap();
    assert_eq!(notice_record["delivery_pane"], successor.pane_id.unwrap());
    assert_eq!(
        notice_record["delivery_recipient"]["token"],
        agent::token_marker(&successor.token)
    );
    assert!(fixture
        .manager()
        .acknowledge_coordinator_route(id, &notice)
        .is_err());

    let report = manager.acknowledge_coordinator_route(id, &notice).unwrap();
    assert_eq!(report["route_receipts"][0]["route"]["lane"], "direct");
    assert_eq!(
        manager.acknowledge_coordinator_route(id, &notice).unwrap(),
        report
    );

    let team_id = "tm-peer-0123456789abcdef";
    let (ledger, envelope, accepted) = claim_team_route(&fixture, "new", team_id);
    assert_eq!(accepted.outcome, "accepted", "{accepted:?}");
    let pending = manager
        .acknowledge_coordinator_route(id, team_id)
        .unwrap_err();
    assert!(
        pending.to_string().contains("successor queue pending"),
        "{pending}"
    );
    manager
        .drain_one("new", team_id, DrainOptions::default())
        .unwrap();
    let team_path = queue.join("processed").join(format!("{team_id}.json"));
    let mut team_receipt = agent::read_private_json(&team_path).unwrap();
    assert_eq!(team_receipt["envelope"], envelope);
    let team_prompt = team_receipt["text"].as_str().unwrap();
    assert!(
        team_prompt.contains(&format!("agent-teams reply {team_id}")),
        "{team_prompt:?}"
    );
    assert!(
        team_receipt["recipient_token"].is_null(),
        "team enqueue does not stamp a token"
    );
    assert_eq!(
        team_receipt["delivery_recipient"]["token"],
        agent::token_marker(&successor.token)
    );
    assert_eq!(
        agent_queue::fsio::read_json(&ledger).unwrap()["envelope"]["reply_to"],
        envelope["reply_to"]
    );
    let verified = team_receipt["verified_submission"].take();
    team_receipt["possibly_submitted"] = json!(true);
    agent::atomic_json(&team_path, &team_receipt).unwrap();
    assert!(manager.acknowledge_coordinator_route(id, team_id).is_err());
    assert_eq!(manager.coordinator_handoff_status().unwrap(), report);
    team_receipt["verified_submission"] = verified;
    team_receipt
        .as_object_mut()
        .unwrap()
        .remove("possibly_submitted");
    agent::atomic_json(&team_path, &team_receipt).unwrap();
    let mut restarted = fixture.manager();
    restarted.caller_ancestry = called_from(&[85]);
    let result = restarted
        .acknowledge_coordinator_route(id, team_id)
        .unwrap();
    assert_eq!(result["route_receipts"][1]["route"]["reply_team"], "peer");
    assert_eq!(result["route_receipts"][1]["route"]["reply_host"], "sender");
    assert_eq!(result["routing_ready"], false);
    assert_eq!(result["exit_ready"], false);
    assert_eq!(restarted.coordinator_show().unwrap()["name"], "old");
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert_eq!(agent::read_private_json(&chat_state).unwrap(), chat);
    assert_eq!(restarted.coordinator_handoff_status().unwrap(), result);
    assert_eq!(
        restarted
            .acknowledge_coordinator_route(id, team_id)
            .unwrap(),
        result
    );
    assert_eq!(
        claim_team_route(&fixture, "new", team_id).2.outcome,
        "known"
    );
    assert!(restarted.abort_coordinator_handoff(id).is_err());

    let mut replacement = restarted.load("new").unwrap();
    replacement.token = "unrelated-generation".to_owned();
    restarted.save(&replacement).unwrap();
    assert!(restarted
        .acknowledge_coordinator_route(id, team_id)
        .is_err());
}
