//! #3144 first slice: transfer admission, the journal shape, and a
//! dry run that writes nothing in either registry.
use super::*;

fn destination(fixture: &Fixture) -> PathBuf {
    let registry = fixture.root.join("other-registry");
    if !registry.exists() {
        DirBuilder::new().mode(0o700).create(&registry).unwrap();
        agent_queue::registry::prepare(&registry).unwrap();
    }
    registry
}

fn options(fixture: &Fixture) -> TransferOptions {
    TransferOptions {
        to_registry: destination(fixture),
        managed_by: None,
        clear_manager: true,
        as_coordinator: false,
        expected_token: None,
        rollback: None,
        dry_run: true,
    }
}

/// One synthetic destination record, copied from the started worker
/// with its own name, token, and pane.
fn put_destination(fixture: &Fixture, name: &str) -> Value {
    let mut value =
        agent::read_private_json(&fixture.root.join("registry/agents/worker/agent.json")).unwrap();
    value["name"] = json!(name);
    value["token"] = json!(format!("{name}-generation"));
    value["pane_id"] = json!(format!("{name}-pane"));
    value["tab_id"] = json!(format!("{name}-tab"));
    value["terminal_id"] = Value::Null;
    null_session_fields(&mut value);
    for key in ["created_by", "managed_by", "purpose", "former_tokens"] {
        value.as_object_mut().unwrap().remove(key);
    }
    value["slot"] = Value::Null;
    let directory = agent_queue::registry::directory(&destination(fixture), name).unwrap();
    DirBuilder::new().mode(0o700).create(&directory).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
    value
}

fn edit_destination(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
    let path = agent_queue::registry::directory(&destination(fixture), name)
        .unwrap()
        .join("agent.json");
    let mut value = agent::read_private_json(&path).unwrap();
    change(&mut value);
    agent::atomic_json(&path, &value).unwrap();
}

/// Every path and byte below `root`, so a dry run can prove it
/// changed nothing at all, lock files included.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, at: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(at) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let shown = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                found.insert(format!("{shown}/"), Vec::new());
                walk(root, &path, found);
            } else {
                found.insert(shown, fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

#[test]
fn transfer_dry_run_plans_the_whole_identity_and_writes_nothing() {
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "lieutenant");
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::enqueue(&queue, "still pending", Some("pending-one")).unwrap();
    let processed = queue.join("processed");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&processed)
        .unwrap();
    agent::atomic_json(
        &processed.join("done-one.json"),
        &json!({"id": "done-one", "text": "done", "delivery_state": "processed"}),
    )
    .unwrap();
    let progress = fixture.root.join("registry/.progress");
    DirBuilder::new().mode(0o700).create(&progress).unwrap();
    agent::atomic_json(
        &progress.join("worker.json"),
        &json!({
            "schema": "agentctl-progress/v1",
            "file": fixture.root.join("status.md"),
            "hours": 4.0,
            "declared_at": 1.0,
        }),
    )
    .unwrap();
    fs::write(
        destination(&fixture).join("restore.json"),
        r#"{"schema":"agentctl-restore/v1","units":["watch.service"]}"#,
    )
    .unwrap();
    fs::set_permissions(
        destination(&fixture).join("restore.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let record = fixture.manager().load("worker").unwrap();
    let before_source = tree(&fixture.root.join("registry"));
    let before_destination = tree(&destination(&fixture));

    let mut plan_options = options(&fixture);
    plan_options.clear_manager = false;
    plan_options.managed_by = Some("lieutenant".to_owned());
    plan_options.expected_token = Some(token_marker(&record.token));
    let plan = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap();

    assert_eq!(plan["dry_run"], true, "{plan}");
    assert_eq!(plan["token"], record.token);
    assert_eq!(plan["placement"]["managed_by"], "lieutenant");
    assert_eq!(plan["counts"]["manager"], "lieutenant");
    assert_eq!(plan["counts"]["after"], 1);
    let journal = &plan["journal"];
    assert_eq!(journal["schema"], "agentctl-transfer/v2");
    assert_eq!(journal["agent"], "worker");
    assert_eq!(journal["token"], record.token);
    assert_eq!(journal["managed_by"]["agent"], "lieutenant");
    assert_eq!(journal["managed_by"]["proof"], "assigned");
    let paths: Vec<&str> = journal["manifest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"agent.json"), "{paths:?}");
    assert!(
        paths.iter().any(|path| path.contains("pending-one")),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"queue/processed/done-one.json"),
        "{paths:?}"
    );
    assert_eq!(journal["carried"][0]["path"], ".progress/worker.json");
    assert!(
        plan["services"]["destination"]["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("registry-derived")),
        "{plan}"
    );
    assert!(
        plan["services"]["destination"]["unchecked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("systemd")),
        "{plan}"
    );
    assert_eq!(tree(&fixture.root.join("registry")), before_source);
    assert_eq!(tree(&destination(&fixture)), before_destination);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
}

#[test]
fn transfer_rollback_refuses_by_name() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut rollback = real_options(&fixture);
    rollback.rollback = Some("0123456789abcdef0123456789abcdef".to_owned());
    let error = fixture
        .manager()
        .transfer_registration("worker", &rollback)
        .unwrap_err()
        .to_string();
    assert!(error.contains("--rollback isn't implemented"), "{error}");
    assert!(!destination(&fixture).join("agents/worker").exists());
}

#[test]
fn transfer_coordinator_placement_needs_a_clear_manager() {
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "lieutenant");
    let mut bad = options(&fixture);
    bad.clear_manager = false;
    bad.managed_by = Some("lieutenant".to_owned());
    bad.as_coordinator = true;
    assert!(fixture
        .manager()
        .transfer_registration("worker", &bad)
        .is_err());
    let mut plan_options = options(&fixture);
    plan_options.as_coordinator = true;
    let plan = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap();
    assert_eq!(plan["journal"]["as_coordinator"], true);
    assert!(plan["journal"].get("managed_by").is_none(), "{plan}");
    assert_eq!(plan["placement"]["effective_manager"], Value::Null);
}

#[test]
fn transfer_destination_refuses_name_pane_alias_and_unreadable_neighbors() {
    // An existing name.
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "worker");
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already exists"), "{error}");

    // Another record claiming the pane.
    let fixture = Fixture::new();
    fixture.start(None);
    let pane = fixture.manager().load("worker").unwrap().pane_id.unwrap();
    put_destination(&fixture, "squatter");
    edit_destination(&fixture, "squatter", |value| value["pane_id"] = json!(pane));
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already claimed"), "{error}");

    // A live alias owning the name.
    let fixture = Fixture::new();
    fixture.start(None);
    let aliases = destination(&fixture).join("aliases");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&aliases)
        .unwrap();
    agent::atomic_json(
        &aliases.join("worker.json"),
        &json!({
            "schema": ALIAS_SCHEMA,
            "old": "worker", "new": "lieutenant", "token": "lieutenant-generation",
            "created": 1.0, "expires": unix_seconds() + 3600.0,
        }),
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("live alias"), "{error}");

    // An unreadable neighbor might claim anything.
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "broken");
    fs::write(
        destination(&fixture).join("agents/broken/agent.json"),
        b"not json",
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("unreadable records"), "{error}");
}

#[test]
fn transfer_refuses_pending_journals_holds_and_unknown_state() {
    // A transfer journal already standing in the destination.
    let fixture = Fixture::new();
    fixture.start(None);
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let journals = destination(&fixture).join(".transfers");
    DirBuilder::new().mode(0o700).create(&journals).unwrap();
    agent::atomic_json(
        &journals.join(format!(
            "{}.json",
            plan["journal"]["transfer_id"].as_str().unwrap()
        )),
        &plan["journal"],
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already stands"), "{error}");

    // An active landing hold, which is a name-keyed chain.
    let fixture = Fixture::new();
    fixture.start(None);
    crate::landing_queue::hold(
        &crate::landing_queue::path(&fixture.root.join("registry")),
        "worker",
        "other",
        "",
        0.0,
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("landing hold"), "{error}");

    // State this build doesn't know how to carry.
    let fixture = Fixture::new();
    fixture.start(None);
    fs::write(
        fixture.root.join("registry/agents/worker/mystery.json"),
        b"{}",
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("mystery.json"), "{error}");
}

#[test]
fn transfer_cap_warns_and_children_are_named() {
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "lieutenant");
    // Two counted reports of the lieutenant, under a cap of two.
    for name in ["lane-a", "lane-b"] {
        put_destination(&fixture, name);
        let registry = fs::canonicalize(destination(&fixture))
            .unwrap()
            .display()
            .to_string();
        edit_destination(&fixture, name, |value| {
            value["managed_by"] = json!({
                "agent": "lieutenant",
                "registry": registry,
                "token": "lieutenant-generation",
                "proof": "assigned",
            });
        });
    }
    fs::write(
        destination(&fixture).join("settings.json"),
        r#"{"direct_report_cap":2}"#,
    )
    .unwrap();
    // One child left behind in the source.
    let mut child =
        agent::read_private_json(&fixture.root.join("registry/agents/worker/agent.json")).unwrap();
    let worker_token = child["token"].as_str().unwrap().to_owned();
    child["name"] = json!("child");
    child["token"] = json!("child-generation");
    child["pane_id"] = json!("child-pane");
    child["tab_id"] = json!("child-tab");
    child["terminal_id"] = Value::Null;
    null_session_fields(&mut child);
    child["managed_by"] = json!({
        "agent": "worker",
        "registry": fs::canonicalize(fixture.root.join("registry")).unwrap().display().to_string(),
        "token": worker_token,
        "proof": "assigned",
    });
    let directory = fixture.root.join("registry/agents/child");
    DirBuilder::new().mode(0o700).create(&directory).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &child).unwrap();

    let mut plan_options = options(&fixture);
    plan_options.clear_manager = false;
    plan_options.managed_by = Some("lieutenant".to_owned());
    let plan = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap();
    assert_eq!(plan["counts"]["after"], 3, "{plan}");
    assert!(
        plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("over direct_report_cap 2")),
        "{plan}"
    );
    assert_eq!(plan["children_left_behind"], json!(["child"]));
}

#[test]
fn transfer_refuses_foreign_and_dead_records() {
    let fixture = Fixture::new();
    fixture.adopt();
    let error = fixture
        .manager()
        .transfer_registration("foreign", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("live owned interactive"), "{error}");

    let fixture = Fixture::new();
    fixture.start(None);
    fixture.client.panes.lock().unwrap().clear();
    assert!(fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .is_err());
}

#[test]
fn transfer_journal_validation_refuses_tampering() {
    let fixture = Fixture::new();
    fixture.start(None);
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let mut journal: super::super::transfer::TransferJournal =
        serde_json::from_value(plan["journal"].clone()).unwrap();
    journal.validate().unwrap();
    journal.record_sha256 = "0".repeat(64);
    assert!(journal.validate().is_err());
    let mut journal: super::super::transfer::TransferJournal =
        serde_json::from_value(plan["journal"].clone()).unwrap();
    journal.manifest[0].path = "../escape.json".to_owned();
    assert!(journal.validate().is_err());
    let mut journal: super::super::transfer::TransferJournal =
        serde_json::from_value(plan["journal"].clone()).unwrap();
    journal.destination = journal.source.clone();
    assert!(journal.validate().is_err());
}

#[test]
fn transfer_dry_run_covers_muse_and_claude_lanes() {
    for harness in ["muse", "claude"] {
        let fixture = Fixture::new();
        fixture
            .manager()
            .start(
                "worker",
                &fixture.root,
                StartOptions {
                    workspace_id: Some("workspace".to_owned()),
                    harness: harness.to_owned(),
                    harness_args: vec!["--yolo".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        let plan = fixture
            .manager()
            .transfer_registration("worker", &options(&fixture))
            .unwrap_or_else(|error| panic!("{harness}: {error}"));
        assert_eq!(plan["identity"]["harness"], harness, "{plan}");
        assert!(fixture.client.closed.lock().unwrap().is_empty());
        assert!(fixture.client.keys_sent.lock().unwrap().is_empty());
    }
}

#[test]
fn transfer_refuses_a_workspace_policy_naming_no_workspace() {
    let fixture = Fixture::new();
    fixture.start(None);
    let project = fixture.root.join("other-project");
    let registry = project.join(".agentctl");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&registry)
        .unwrap();
    agent_queue::registry::prepare(&registry).unwrap();
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&project)
        .status()
        .unwrap()
        .success());
    fs::write(project.join(".gitignore"), ".agentctl/\n").unwrap();
    agent::atomic_json(
        &registry.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "workspace": "elsewhere",
            "profiles": {},
        }),
    )
    .unwrap();
    let mut plan_options = options(&fixture);
    plan_options.to_registry = registry;
    let error = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("workspace policy"), "{error}");
    assert!(error.contains("elsewhere"), "{error}");
    assert!(error.contains("does not exist"), "{error}");
    assert!(fixture.client.moves.lock().unwrap().is_empty());
}

#[test]
fn transfer_profile_must_resolve_the_same_way_in_the_destination() {
    let fixture = Fixture::new();
    fixture.start(None);
    let mut record = fixture.manager().load("worker").unwrap();
    record.profile = Some("fast".to_owned());
    let cwd = fixture.root.join("empty-cwd");
    fs::create_dir(&cwd).unwrap();
    record.cwd = cwd.display().to_string();
    let write = |project: &Path, argv: &str| {
        let registry = project.join(".agentctl");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&registry)
            .unwrap();
        assert!(std::process::Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .arg(project)
            .status()
            .unwrap()
            .success());
        fs::write(project.join(".gitignore"), ".agentctl/\n").unwrap();
        agent::atomic_json(
            &registry.join("profiles.json"),
            &json!({
                "schema": "agentctl-profiles/v1",
                "profiles": {"fast": {
                    "harness": "codex", "mode": "interactive", "argv": [argv],
                }},
            }),
        )
        .unwrap();
        registry
    };
    let source = write(&fixture.root.join("source-project"), "--yolo");
    let other = write(&fixture.root.join("other-project"), "--yolo");
    let checked = super::super::transfer::profile_check(&record, &source, &other).unwrap();
    assert_eq!(checked["definition_matches"], true);
    let different = write(
        &fixture.root.join("third-project"),
        "--dangerously-bypass-approvals-and-sandbox",
    );
    let error = super::super::transfer::profile_check(&record, &source, &different)
        .unwrap_err()
        .to_string();
    assert!(error.contains("defined differently"), "{error}");
}

#[test]
fn transfer_manifest_accepts_a_queue_real_prompts_made() {
    // No synthetic queue: a real send binds the queue target and lands
    // in processed, a second real prompt queues behind a working turn,
    // and a cancelled third leaves its tombstone and set-aside item.
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let quick = DrainOptions {
        ready_timeout: Duration::ZERO,
        max_attempts: 1,
        ..DrainOptions::default()
    };
    manager
        .send_identified(
            "worker",
            "the first real prompt",
            quick,
            Some("real-one"),
            None,
        )
        .unwrap();
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    // Pending is the send's own answer while the turn runs.
    assert!(manager
        .send_identified(
            "worker",
            "queued behind the turn",
            DrainOptions {
                idle_only: true,
                ..quick
            },
            Some("real-two"),
            None,
        )
        .is_err());
    agent_queue::queue::cancel(
        &fixture.root.join("registry/agents/worker/queue"),
        "real-two",
        "test",
    )
    .unwrap();
    *fixture.client.status.lock().unwrap() = Some("working".to_owned());
    assert!(manager
        .send_identified(
            "worker",
            "still waiting",
            DrainOptions {
                idle_only: true,
                ..quick
            },
            Some("real-three"),
            None,
        )
        .is_err());

    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let paths: Vec<&str> = plan["journal"]["manifest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(paths.contains(&"queue/target.json"), "{paths:?}");
    assert!(
        paths.contains(&"queue/processed/real-one.json"),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|path| path.contains("real-three")),
        "{paths:?}"
    );
    assert_eq!(
        plan["journal"]["destination_state_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    // The digest really is of that destination: another record there
    // changes it, so a journal can't pass for a different destination.
    put_destination(&fixture, "someone-else");
    let again = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    assert_ne!(
        plan["journal"]["destination_state_sha256"],
        again["journal"]["destination_state_sha256"]
    );
}

#[test]
fn transfer_coordinator_counts_the_roots_that_would_answer_to_it() {
    let fixture = Fixture::new();
    fixture.start(None);
    // An outgoing coordinator with one managed report and one root.
    put_destination(&fixture, "old-coordinator");
    put_destination(&fixture, "root-lane");
    let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
    other
        .coordinator_set_in("old-coordinator", &fixture.root.join("teams-state"))
        .unwrap();

    let mut plan_options = options(&fixture);
    plan_options.as_coordinator = true;
    let plan = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap();
    assert_eq!(plan["previous_coordinator"], "old-coordinator", "{plan}");
    assert_eq!(plan["journal"]["previous_coordinator"], "old-coordinator");
    let reports = plan["counts"]["roots_after"].as_array().unwrap();
    assert!(
        reports.iter().any(|item| item == "old-coordinator"),
        "the old coordinator answers to the incoming one: {plan}"
    );
}

#[test]
fn transfer_carries_whole_aliases_and_lineage_and_refuses_collisions() {
    let fixture = Fixture::new();
    fixture.start(None);
    let record = fixture.manager().load("worker").unwrap();
    let aliases = fixture.root.join("registry/aliases");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&aliases)
        .unwrap();
    agent::atomic_json(
        &aliases.join("old-worker.json"),
        &json!({
            "schema": ALIAS_SCHEMA, "old": "old-worker", "new": "worker",
            "token": record.token, "created": 1.0,
            "expires": unix_seconds() + 3600.0,
            "a_newer_build_wrote_this": true,
        }),
    )
    .unwrap();
    for name in ["worker", "old-worker"] {
        let lineage = fixture.root.join(format!("registry/.lineage/{name}"));
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(lineage.join("handoffs"))
            .unwrap();
        fs::write(lineage.join("entries.jsonl"), b"{}\n").unwrap();
        fs::set_permissions(
            lineage.join("entries.jsonl"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::write(lineage.join("handoffs/1.md"), b"handoff\n").unwrap();
        fs::set_permissions(
            lineage.join("handoffs/1.md"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let carried: Vec<&str> = plan["journal"]["carried"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(carried.contains(&"aliases/old-worker.json"), "{carried:?}");
    assert!(
        carried.contains(&".lineage/worker/entries.jsonl"),
        "{carried:?}"
    );
    assert!(
        carried.contains(&".lineage/worker/handoffs/1.md"),
        "{carried:?}"
    );
    assert!(
        carried.contains(&".lineage/old-worker/entries.jsonl"),
        "{carried:?}"
    );
    assert_eq!(
        plan["journal"]["lineage_names"],
        json!(["worker", "old-worker"])
    );

    // A destination history under the same name refuses the merge.
    let collision = destination(&fixture).join(".lineage/worker");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&collision)
        .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("already holds lineage"), "{error}");
}

#[test]
fn transfer_journal_refuses_incoherent_plans() {
    let fixture = Fixture::new();
    fixture.start(None);
    put_destination(&fixture, "lieutenant");
    let mut plan_options = options(&fixture);
    plan_options.clear_manager = false;
    plan_options.managed_by = Some("lieutenant".to_owned());
    let plan = fixture
        .manager()
        .transfer_registration("worker", &plan_options)
        .unwrap();
    let journal = |plan: &Value| {
        serde_json::from_value::<super::super::transfer::TransferJournal>(plan["journal"].clone())
            .unwrap()
    };
    let mut bad = journal(&plan);
    bad.managed_by.as_mut().unwrap().registry = bad.source.path.clone();
    assert!(
        bad.validate().is_err(),
        "a source manager edge isn't a destination placement"
    );
    let mut bad = journal(&plan);
    bad.destination_state_sha256.clear();
    assert!(bad.validate().is_err(), "no destination digest, no proof");
    let mut bad = journal(&plan);
    bad.former_tokens.push(bad.token.clone());
    assert!(bad.validate().is_err());
    let mut bad = journal(&plan);
    bad.manifest.push(super::super::transfer::ManifestEntry {
        path: "queue/mystery.json".to_owned(),
        bytes: 2,
        sha256: "0".repeat(64),
    });
    assert!(bad.validate().is_err());
    let mut bad = journal(&plan);
    bad.lineage_names.clear();
    assert!(bad.validate().is_err());
}

#[test]
fn transfer_queue_keeps_tombstones_failed_digest_and_failed_items() {
    let fixture = Fixture::new();
    fixture.start(None);
    let manager = fixture.manager();
    let queue = fixture.root.join("registry/agents/worker/queue");
    let quick = DrainOptions {
        ready_timeout: Duration::ZERO,
        max_attempts: 1,
        ..DrainOptions::default()
    };
    manager
        .send_identified("worker", "real", quick, Some("real-one"), None)
        .unwrap();
    // A failed item with its sidecar, then the real digest state.
    agent::enqueue(&queue, "doomed", Some("doomed-one")).unwrap();
    let failed = queue.join("failed/doomed-one.json");
    fs::rename(queue.join("inbox/doomed-one.json"), &failed).unwrap();
    agent_queue::queue::failed_metadata(&failed, "possibly_submitted", "cancelled").unwrap();
    crate::failed_digest::queue_digest(&queue).unwrap();
    assert!(queue.join("failed-digest-shown.json").exists());
    // A tombstone that survives: a drain holds the delivery lock, so
    // cancel can't set the item aside and the tombstone stands.
    agent::enqueue(&queue, "behind a drain", Some("held-one")).unwrap();
    {
        let lock = agent::open_private_lock(&queue.join(".delivery.lock"), "held").unwrap();
        use fs2::FileExt as _;
        lock.lock_exclusive().unwrap();
        agent_queue::queue::cancel(&queue, "held-one", "test").unwrap();
    }
    assert!(queue.join("cancel/held-one.json").exists());

    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let paths: Vec<&str> = plan["journal"]["manifest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    for wanted in [
        "queue/target.json",
        "queue/failed-digest-shown.json",
        "queue/failed/doomed-one.json",
        "queue/failed/doomed-one.json.error",
        "queue/cancel/held-one.json",
    ] {
        assert!(paths.contains(&wanted), "{wanted} in {paths:?}");
    }
    // One identifier in two states refuses.
    fs::copy(
        queue.join("inbox/held-one.json"),
        queue.join("inflight/held-one.json"),
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("both"), "{error}");
}

#[test]
fn transfer_sessions_walk_every_selector_and_every_owner() {
    // A goal session bound in the destination, behind a same-seat
    // archived generation that must not mask it.
    let fixture = Fixture::new();
    fixture.start(None);
    let record_path = fixture.root.join("registry/agents/worker/agent.json");
    let mut record = agent::read_private_json(&record_path).unwrap();
    // The goal selector names the same conversation, as a coherent
    // record has it; the destination squatter binds only that field.
    let session = record["session_value"].clone();
    assert!(session.is_string(), "{record}");
    record["goal_session_id"] = session.clone();
    record["session_agent"] = json!("codex");
    agent::atomic_json(&record_path, &record).unwrap();
    // Same-seat archive first in path order.
    let archive = destination(&fixture).join("archive/worker-old");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&archive)
        .unwrap();
    agent::atomic_json(&archive.join("agent.json"), &record).unwrap();
    put_destination(&fixture, "squatter");
    edit_destination(&fixture, "squatter", |value| {
        value["goal_session_id"] = session.clone();
        value["session_agent"] = json!("codex");
    });
    let error = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("session"), "{error}"); // the squatter binds it only as a goal session
    assert!(error.contains("squatter"), "{error}");
}

#[test]
fn transfer_lineage_follows_a_real_rename_and_stale_state_refuses() {
    let fixture = Fixture::new();
    fixture.start(None);
    fixture.manager().rename("worker", "reviewer").unwrap();
    let lineage = fixture.root.join("registry/.lineage/worker");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&lineage)
        .unwrap();
    fs::write(lineage.join("entries.jsonl"), b"{}\n").unwrap();
    fs::set_permissions(
        lineage.join("entries.jsonl"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let plan = fixture
        .manager()
        .transfer_registration("reviewer", &options(&fixture))
        .unwrap();
    assert_eq!(
        plan["journal"]["lineage_names"],
        json!(["reviewer", "worker"]),
        "{plan}"
    );
    assert!(plan["journal"]["carried"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"] == ".lineage/worker/entries.jsonl"));
    // Stale destination progress refuses even with no source progress.
    let progress = destination(&fixture).join(".progress");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&progress)
        .unwrap();
    agent::atomic_json(
        &progress.join("reviewer.json"),
        &json!({
            "schema": "agentctl-progress/v1", "file": "/x", "hours": 1.0, "declared_at": 1.0,
        }),
    )
    .unwrap();
    let error = fixture
        .manager()
        .transfer_registration("reviewer", &options(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("stale state"), "{error}");
}

#[test]
fn transfer_dry_run_never_prunes_an_expired_alias() {
    let fixture = Fixture::new();
    fixture.start(None);
    let record = fixture.manager().load("worker").unwrap();
    let aliases = fixture.root.join("registry/aliases");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&aliases)
        .unwrap();
    // An expired alias bearing the agent's own name: resolving the
    // queue through aliases used to prune exactly this file.
    agent::atomic_json(
        &aliases.join("worker.json"),
        &json!({
            "schema": ALIAS_SCHEMA, "old": "worker", "new": "reviewer",
            "token": record.token, "created": 1.0, "expires": 2.0,
        }),
    )
    .unwrap();
    let before = tree(&fixture.root.join("registry"));
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture));
    assert!(plan.is_ok(), "{plan:?}");
    assert_eq!(tree(&fixture.root.join("registry")), before);
}

#[test]
fn transfer_journal_names_a_bound_bridge_thread() {
    let fixture = Fixture::new();
    fixture.start(None);
    let bridges = fixture.root.join("registry/bridges");
    fs::create_dir_all(&bridges).unwrap();
    let state_dir = bridges.join("bridge-1");
    let state = crate::chat_runtime::BridgeState::initialize(
        &state_dir,
        crate::chat_runtime::tests::config(),
    )
    .unwrap();
    let token = fixture.manager().load("worker").unwrap().token;
    state
        .save_thread_bindings(&[crate::chat_runtime::bang::ThreadBinding {
            channel_id: "spaces/example".to_owned(),
            thread_id: "spaces/example/threads/t1".to_owned(),
            agent_name: "worker".to_owned(),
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
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    assert_eq!(
        plan["journal"]["bindings"][0]["thread_id"], "spaces/example/threads/t1",
        "{plan}"
    );
    assert!(!plan["journal"]["bridges_checked"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn transfer_closing_recheck_refuses_a_replaced_generation() {
    let fixture = Fixture::new();
    fixture.start(None);
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let journal: super::super::transfer::TransferJournal =
        serde_json::from_value(plan["journal"].clone()).unwrap();
    let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
    fixture.manager().closing_recheck(&journal, &other).unwrap();
    // A destination record created after the snapshot is visible now.
    put_destination(&fixture, "late-arrival");
    let error = fixture
        .manager()
        .closing_recheck(&journal, &other)
        .unwrap_err()
        .to_string();
    assert!(error.contains("destination registry changed"), "{error}");
    // And a replaced generation refuses by name.
    let path = fixture.root.join("registry/agents/worker/agent.json");
    let mut record = agent::read_private_json(&path).unwrap();
    record["token"] = json!("replacement-generation");
    agent::atomic_json(&path, &record).unwrap();
    let error = fixture
        .manager()
        .closing_recheck(&journal, &other)
        .unwrap_err()
        .to_string();
    assert!(error.contains("generation changed"), "{error}");
}

#[test]
fn transfer_queue_keeps_failed_archives_and_cancelled_sidecars() {
    let fixture = Fixture::new();
    fixture.start(None);
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::enqueue(&queue, "doomed", Some("doomed-one")).unwrap();
    let failed = queue.join("failed/doomed-one.json");
    fs::rename(queue.join("inbox/doomed-one.json"), &failed).unwrap();
    agent_queue::queue::failed_metadata(&failed, "possibly_submitted", "cancelled").unwrap();
    // The real acknowledgement archives it under a dated directory.
    crate::failed_digest::ack_failed(&queue, &["doomed-one".to_owned()], false).unwrap();
    agent::enqueue(&queue, "set aside", Some("aside-one")).unwrap();
    let cancelled = queue.join("cancelled/aside-one.json");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(queue.join("cancelled"))
        .unwrap();
    fs::rename(queue.join("inbox/aside-one.json"), &cancelled).unwrap();
    agent_queue::queue::failed_metadata(&cancelled, "possibly_submitted", "cancelled").unwrap();

    let plan = fixture
        .manager()
        .transfer_registration("worker", &options(&fixture))
        .unwrap();
    let paths: Vec<&str> = plan["journal"]["manifest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert!(
        paths
            .iter()
            .any(|path| path.contains("failed-archive-") && path.ends_with("doomed-one.json")),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"queue/cancelled/aside-one.json.error"),
        "{paths:?}"
    );
}

fn real_options(fixture: &Fixture) -> TransferOptions {
    let mut options = options(fixture);
    options.dry_run = false;
    options
}

fn assert_transferred(fixture: &Fixture, token: &str) {
    let other = ManagedAgents::new(&fixture.client, &destination(fixture)).unwrap();
    let record = other.load("worker").unwrap();
    assert_eq!(record.token, token);
    assert!(!fixture.root.join("registry/agents/worker").exists());
    assert!(destination(fixture)
        .join("agents/worker/queue/processed/real-one.json")
        .exists());
    let archive = fs::read_dir(fixture.root.join("registry/.transfer-proof"))
        .unwrap()
        .flatten()
        .next()
        .expect("source archive proof");
    assert!(archive.path().join("transfer.json").exists());
    assert!(
        !archive.path().join("queue").exists(),
        "proof, not a second queue"
    );
    assert!(fs::read_dir(destination(fixture).join(".transfers"))
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true));
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

fn live_queue(fixture: &Fixture) {
    fixture.start(None);
    fixture
        .manager()
        .send_identified(
            "worker",
            "real prompt",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                max_attempts: 1,
                ..DrainOptions::default()
            },
            Some("real-one"),
            None,
        )
        .unwrap();
}

#[test]
fn transfer_flip_moves_the_whole_identity_and_archives_proof() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    put_destination(&fixture, "lieutenant");
    let token = fixture.manager().load("worker").unwrap().token;
    let mut options = real_options(&fixture);
    options.clear_manager = false;
    options.managed_by = Some("lieutenant".to_owned());
    let result = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_eq!(result["transferred"], "worker", "{result}");
    assert_transferred(&fixture, &token);
    let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
    let record = other.load("worker").unwrap();
    assert_eq!(
        record
            .edge(crate::subagents::control::MANAGED_BY)
            .unwrap()
            .agent,
        "lieutenant"
    );
    // The destination queue drains the same processed history.
    assert!(destination(&fixture)
        .join("agents/worker/queue/target.json")
        .exists());
}

#[test]
fn transfer_crash_at_each_step_reruns_to_one_end_state() {
    for step in [
        "between-journals",
        "after-journals",
        "inside-copies",
        "after-staging",
        "after-proof",
        "after-carried",
        "after-publish",
        "after-designation",
        "after-archive-proof",
        "after-source-retired",
        "during-cleanup",
    ] {
        let fixture = Fixture::new();
        live_queue(&fixture);
        // The shape that matters: a changed manager edge, carried
        // progress, and an inflight item, not an unmanaged worker.
        put_destination(&fixture, "lieutenant");
        let progress = fixture.root.join("registry/.progress");
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&progress)
            .unwrap();
        agent::atomic_json(
            &progress.join("worker.json"),
            &json!({
                "schema": "agentctl-progress/v1", "file": fixture.root.join("s.md"),
                "hours": 1.0, "declared_at": 1.0,
            }),
        )
        .unwrap();
        let queue = fixture.root.join("registry/agents/worker/queue");
        agent::enqueue(&queue, "in flight", Some("flight-one")).unwrap();
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("inflight"))
            .unwrap();
        fs::rename(
            queue.join("inbox/flight-one.json"),
            queue.join("inflight/flight-one.json"),
        )
        .unwrap();
        let token = fixture.manager().load("worker").unwrap().token;
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = Some(step));
        let mut options = real_options(&fixture);
        options.clear_manager = false;
        options.managed_by = Some("lieutenant".to_owned());
        let crashed = fixture.manager().transfer_registration("worker", &options);
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
        assert!(crashed.is_err(), "{step} must crash");
        // While the journal stands, neither side drains or sends.
        let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
        assert!(
            fixture.manager().load("worker").is_err(),
            "{step}: source quiesced"
        );
        if step != "between-journals" {
            assert!(
                other.load("worker").is_err(),
                "{step}: destination quiesced"
            );
        }
        // Quiesce through the real seams, not load alone.
        assert!(fixture
            .manager()
            .revive("worker", true, None, Duration::from_secs(1))
            .is_err());
        fixture
            .manager()
            .transfer_registration("worker", &options)
            .unwrap_or_else(|error| panic!("{step} rerun: {error}"));
        assert_transferred(&fixture, &token);
    }
}

#[test]
fn transfer_coordinator_flip_designates_the_incoming_agent() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    put_destination(&fixture, "old-coordinator");
    let token = fixture.manager().load("worker").unwrap().token;
    unsafe {
        std::env::set_var("AGENT_TEAMS_STATE_DIR", fixture.root.join("teams-state"));
        std::env::set_var("XDG_STATE_HOME", fixture.root.join("state"));
    }
    ManagedAgents::new(&fixture.client, &destination(&fixture))
        .unwrap()
        .coordinator_set_in("old-coordinator", &fixture.root.join("teams-state"))
        .unwrap();
    let mut options = real_options(&fixture);
    options.as_coordinator = true;
    // Designation writes team declarations and the host index; keep
    // both inside the fixture.
    unsafe {
        std::env::set_var("AGENT_TEAMS_STATE_DIR", fixture.root.join("teams-state"));
        std::env::set_var("XDG_STATE_HOME", fixture.root.join("state"));
    }
    let result = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_eq!(result["placement"]["as_coordinator"], true, "{result}");
    assert_transferred(&fixture, &token);
    let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
    assert_eq!(
        other.designated_coordinator().unwrap().as_deref(),
        Some("worker")
    );
}

#[test]
fn transfer_destination_sends_without_retyping_processed_history() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let token = fixture.manager().load("worker").unwrap().token;
    fixture
        .manager()
        .transfer_registration("worker", &real_options(&fixture))
        .unwrap();
    assert_transferred(&fixture, &token);
    let other = ManagedAgents::new(&fixture.client, &destination(&fixture)).unwrap();
    // The processed identifier still suppresses its duplicate, and a
    // fresh prompt goes through the destination queue.
    let typed_before = fixture.client.keys_sent.lock().unwrap().len();
    let duplicate = other.send_identified(
        "worker",
        "real prompt",
        DrainOptions {
            ready_timeout: Duration::ZERO,
            max_attempts: 1,
            ..DrainOptions::default()
        },
        Some("real-one"),
        None,
    );
    assert!(
        duplicate.is_err() || fixture.client.keys_sent.lock().unwrap().len() == typed_before,
        "a processed duplicate typed nothing: {duplicate:?}"
    );
    other
        .send_identified(
            "worker",
            "after the flip",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                max_attempts: 1,
                ..DrainOptions::default()
            },
            Some("real-two"),
            None,
        )
        .unwrap();
    let processed = destination(&fixture).join("agents/worker/queue/processed");
    assert!(processed.join("real-one.json").exists());
    assert!(processed.join("real-two.json").exists());
}

/// A destination project whose profiles name `label` as its workspace,
/// in the shape the policy loader actually reads. The fake Herdr maps
/// `project-agents` to `project-workspace` and reports the started
/// worker under `subagents`, so that pair is the promotion's gap.
fn workspace_destination(fixture: &Fixture, label: &str) -> PathBuf {
    let project = fixture.root.join("other-project");
    let registry = project.join(".agentctl");
    if registry.exists() {
        return registry;
    }
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&registry)
        .unwrap();
    agent_queue::registry::prepare(&registry).unwrap();
    assert!(std::process::Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .arg(&project)
        .status()
        .unwrap()
        .success());
    fs::write(project.join(".gitignore"), ".agentctl/\n").unwrap();
    agent::atomic_json(
        &registry.join("profiles.json"),
        &json!({
            "schema": "agentctl-profiles/v1",
            "workspace": label,
            "profiles": {},
        }),
    )
    .unwrap();
    registry
}

fn moving_options(fixture: &Fixture) -> TransferOptions {
    TransferOptions {
        to_registry: workspace_destination(fixture, "project-agents"),
        managed_by: None,
        clear_manager: true,
        as_coordinator: false,
        expected_token: None,
        rollback: None,
        dry_run: false,
    }
}

fn assert_moved_and_transferred(fixture: &Fixture, registry: &Path, token: &str) {
    let other = ManagedAgents::new(&fixture.client, registry).unwrap();
    let record = other.load("worker").unwrap();
    assert_eq!(record.token, token);
    assert_eq!(record.pane_id.as_deref(), Some("project-pane"));
    assert_eq!(record.tab_id.as_deref(), Some("project-tab"));
    assert_eq!(record.workspace_id.as_deref(), Some("project-workspace"));
    assert!(!fixture.root.join("registry/agents/worker").exists());
    assert!(registry
        .join("agents/worker/queue/processed/real-one.json")
        .exists());
    assert_eq!(fixture.client.moves.lock().unwrap().len(), 1);
    assert!(fixture.client.closed.lock().unwrap().is_empty());
    for root in [fixture.root.join("registry"), registry.to_path_buf()] {
        assert!(
            fs::read_dir(root.join(".transfers"))
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(true),
            "a journal stands in {}",
            root.display()
        );
    }
}

#[test]
fn transfer_dry_run_plans_the_workspace_move_and_writes_nothing() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    fs::write(
        registry.join("restore.json"),
        r#"{"schema":"agentctl-restore/v1","units":["watch.service"],"early_units":["bridge.service"]}"#,
    )
    .unwrap();
    fs::set_permissions(
        registry.join("restore.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let before_source = tree(&fixture.root.join("registry"));
    let before_destination = tree(&registry);
    let mut options = moving_options(&fixture);
    options.dry_run = true;
    options.as_coordinator = true;
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();

    assert_eq!(plan["dry_run"], true, "{plan}");
    assert_eq!(plan["workspace_move"]["source_label"], "subagents");
    assert_eq!(plan["workspace_move"]["destination_label"], "project-agents");
    assert_eq!(
        plan["workspace_move"]["destination_workspace_id"],
        "project-workspace"
    );
    assert_eq!(
        plan["workspace_move"]["presentation_reassigned_by_herdr"],
        true
    );
    assert_eq!(plan["journal"]["schema"], "agentctl-transfer/v2");
    assert_eq!(plan["journal"]["workspace_move"]["source_pane_id"], "owned");
    assert_eq!(
        plan["journal"]["workspace_move"]["destination_workspace_id"],
        "project-workspace"
    );
    // Services stay out of the command, and the report names them.
    let references = plan["services"]["destination"]["references"].to_string();
    assert!(references.contains("watch.service"), "{references}");
    assert!(references.contains("bridge.service"), "{references}");
    let unchecked = plan["services"]["destination"]["unchecked"].to_string();
    assert!(unchecked.contains("systemd"), "{unchecked}");
    assert_eq!(tree(&fixture.root.join("registry")), before_source);
    assert_eq!(tree(&registry), before_destination);
    assert!(fixture.client.moves.lock().unwrap().is_empty());
    assert!(fixture.client.closed.lock().unwrap().is_empty());
}

#[test]
fn transfer_moves_the_pane_and_promotes_under_one_journal() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    // A slot, an inflight item, and carried progress, so the flip has
    // the shape a promotion actually has.
    let mut record = fixture.manager().load("worker").unwrap();
    record.slot = Some("lane-slot".to_owned());
    record.slot_project = Some(fixture.root.display().to_string());
    fixture.manager().save(&record).unwrap();
    let queue = fixture.root.join("registry/agents/worker/queue");
    agent::enqueue(&queue, "in flight", Some("flight-one")).unwrap();
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(queue.join("inflight"))
        .unwrap();
    fs::rename(
        queue.join("inbox/flight-one.json"),
        queue.join("inflight/flight-one.json"),
    )
    .unwrap();
    let progress = fixture.root.join("registry/.progress");
    DirBuilder::new().mode(0o700).create(&progress).unwrap();
    agent::atomic_json(
        &progress.join("worker.json"),
        &json!({
            "schema": "agentctl-progress/v1", "file": fixture.root.join("s.md"),
            "hours": 1.0, "declared_at": 1.0,
        }),
    )
    .unwrap();
    let before = fixture.manager().load("worker").unwrap();
    let before_document =
        agent::read_private_json(&fixture.root.join("registry/agents/worker/agent.json"))
            .unwrap();
    let runs_before = fixture.client.runs.lock().unwrap().len();
    let keys_before = fixture.client.keys_sent.lock().unwrap().len();
    unsafe {
        std::env::set_var("AGENT_TEAMS_STATE_DIR", fixture.root.join("teams-state"));
        std::env::set_var("XDG_STATE_HOME", fixture.root.join("state"));
    }
    let mut options = moving_options(&fixture);
    options.as_coordinator = true;
    let result = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();

    assert_eq!(result["transferred"], "worker", "{result}");
    assert_eq!(result["moved_presentation"]["pane_id"], "project-pane");
    assert_eq!(result["workspace_move"]["destination_label"], "project-agents");
    assert_moved_and_transferred(&fixture, &registry, &before.token);
    let other = ManagedAgents::new(&fixture.client, &registry).unwrap();
    assert_eq!(
        other.designated_coordinator().unwrap().as_deref(),
        Some("worker")
    );
    let after = other.load("worker").unwrap();
    // The process and the generation didn't change; the presentation did.
    assert_eq!(after.harness_identity, before.harness_identity);
    assert_eq!(after.terminal_id, before.terminal_id);
    assert_eq!(after.session_value, before.session_value);
    assert_eq!(after.slot.as_deref(), Some("lane-slot"));
    assert_eq!(after.launch_spec, before.launch_spec);
    assert_eq!(after.former_tokens(), before.former_tokens());
    let mut expected = before_document;
    let mut actual =
        agent::read_private_json(&registry.join("agents/worker/agent.json")).unwrap();
    for document in [&mut expected, &mut actual] {
        for key in ["pane_id", "tab_id", "workspace_id", "managed_by"] {
            document.as_object_mut().unwrap().remove(key);
        }
    }
    assert_eq!(actual, expected, "only the presentation and edge may differ");
    assert!(registry
        .join("agents/worker/queue/inflight/flight-one.json")
        .exists());
    assert!(registry.join(".progress/worker.json").exists());
    // No typing, no close, and no standalone move journal anywhere.
    assert_eq!(fixture.client.runs.lock().unwrap().len(), runs_before);
    assert_eq!(fixture.client.keys_sent.lock().unwrap().len(), keys_before);
    assert!(!registry.join("agents/worker/move.json").exists());
    let archive = fs::read_dir(fixture.root.join("registry/.transfer-proof"))
        .unwrap()
        .flatten()
        .next()
        .expect("source archive proof");
    let moved = agent::read_private_json(&archive.path().join("workspace-move.json")).unwrap();
    assert_eq!(moved["pane_id"], "project-pane");
    assert_eq!(moved["plan"]["source_pane_id"], "owned");
    assert!(!archive.path().join("queue").exists());
}

#[test]
fn transfer_rebinds_a_pane_queue_and_never_retypes_processed_history() {
    let fixture = Fixture::new();
    // No reported session, so the real send binds the queue to the pane
    // itself: the binding a workspace move has to rebind.
    fixture
        .client
        .report_session
        .store(false, Ordering::Relaxed);
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    let before = agent::read_private_json(
        &fixture.root.join("registry/agents/worker/queue/target.json"),
    )
    .unwrap();
    assert_eq!(before["kind"], "pane", "{before}");
    assert_eq!(before["pane_id"], "owned");
    let token = fixture.manager().load("worker").unwrap().token;
    fixture
        .manager()
        .transfer_registration("worker", &moving_options(&fixture))
        .unwrap();
    assert_moved_and_transferred(&fixture, &registry, &token);
    let target =
        agent::read_private_json(&registry.join("agents/worker/queue/target.json")).unwrap();
    assert_eq!(target["pane_id"], "project-pane", "{target}");

    let other = ManagedAgents::new(&fixture.client, &registry).unwrap();
    let typed_before = fixture.client.keys_sent.lock().unwrap().len();
    let duplicate = other.send_identified(
        "worker",
        "real prompt",
        DrainOptions {
            ready_timeout: Duration::ZERO,
            max_attempts: 1,
            ..DrainOptions::default()
        },
        Some("real-one"),
        None,
    );
    assert!(
        duplicate.is_err() || fixture.client.keys_sent.lock().unwrap().len() == typed_before,
        "a processed duplicate typed nothing: {duplicate:?}"
    );
    other
        .send_identified(
            "worker",
            "after the promotion",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                max_attempts: 1,
                ..DrainOptions::default()
            },
            Some("real-two"),
            None,
        )
        .unwrap();
    assert!(registry
        .join("agents/worker/queue/processed/real-two.json")
        .exists());
}

#[test]
fn transfer_crash_at_each_step_of_a_workspace_move_reruns_to_one_end_state() {
    for step in [
        "between-journals",
        "after-journals",
        "inside-copies",
        "after-staging",
        "before-workspace-move",
        "after-workspace-move",
        "after-move-transform",
        "after-proof",
        "after-carried",
        "after-publish",
        "after-designation",
        "after-archive-proof",
        "after-source-retired",
        "during-cleanup",
    ] {
        let fixture = Fixture::new();
        live_queue(&fixture);
        let registry = workspace_destination(&fixture, "project-agents");
        let progress = fixture.root.join("registry/.progress");
        DirBuilder::new().mode(0o700).create(&progress).unwrap();
        agent::atomic_json(
            &progress.join("worker.json"),
            &json!({
                "schema": "agentctl-progress/v1", "file": fixture.root.join("s.md"),
                "hours": 1.0, "declared_at": 1.0,
            }),
        )
        .unwrap();
        let queue = fixture.root.join("registry/agents/worker/queue");
        agent::enqueue(&queue, "in flight", Some("flight-one")).unwrap();
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(queue.join("inflight"))
            .unwrap();
        fs::rename(
            queue.join("inbox/flight-one.json"),
            queue.join("inflight/flight-one.json"),
        )
        .unwrap();
        let token = fixture.manager().load("worker").unwrap().token;
        let keys_before = fixture.client.keys_sent.lock().unwrap().len();
        let options = moving_options(&fixture);
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = Some(step));
        let crashed = fixture.manager().transfer_registration("worker", &options);
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
        assert!(crashed.is_err(), "{step} must crash");
        // Moved but not flipped is a real state here, and it's still
        // drainable nowhere: both loads refuse, and a standalone move
        // won't step over the journal either.
        let other = ManagedAgents::new(&fixture.client, &registry).unwrap();
        assert!(
            fixture.manager().load("worker").is_err(),
            "{step}: source quiesced"
        );
        if step != "between-journals" {
            assert!(other.load("worker").is_err(), "{step}: destination quiesced");
        }
        // Cleanup clears the source journal first, so that one step
        // asks the destination, whose journal still stands.
        let move_error = if step == "during-cleanup" {
            ManagedAgents::new(&fixture.client, &registry)
                .unwrap()
                .with_project_workspace(Some("project-agents"))
                .move_to_project_workspace("worker")
                .unwrap_err()
                .to_string()
        } else {
            fixture
                .manager()
                .with_project_workspace(Some("project-agents"))
                .move_to_project_workspace("worker")
                .unwrap_err()
                .to_string()
        };
        assert!(
            move_error.contains("transfer") && move_error.contains("owed together"),
            "{step}: {move_error}"
        );
        fixture
            .manager()
            .transfer_registration("worker", &options)
            .unwrap_or_else(|error| panic!("{step} rerun: {error}"));
        assert_moved_and_transferred(&fixture, &registry, &token);
        assert!(registry
            .join("agents/worker/queue/inflight/flight-one.json")
            .exists());
        assert_eq!(
            fixture.client.keys_sent.lock().unwrap().len(),
            keys_before,
            "{step}: the transfer typed nothing"
        );
    }
}

#[test]
fn transfer_journal_stands_when_herdr_disagrees_about_the_pane() {
    let crash_after = |step: &'static str| {
        let fixture = Fixture::new();
        live_queue(&fixture);
        let registry = workspace_destination(&fixture, "project-agents");
        let token = fixture.manager().load("worker").unwrap().token;
        let options = moving_options(&fixture);
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = Some(step));
        assert!(fixture
            .manager()
            .transfer_registration("worker", &options)
            .is_err());
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
        (fixture, registry, token, options)
    };
    let journals_stand = |fixture: &Fixture, registry: &Path| {
        for root in [fixture.root.join("registry"), registry.to_path_buf()] {
            assert!(
                fs::read_dir(root.join(".transfers"))
                    .unwrap()
                    .flatten()
                    .any(|entry| entry.path().extension().is_some_and(|kind| kind == "json")),
                "no journal in {}",
                root.display()
            );
        }
    };

    // Moved but not flipped, then a sibling joins the new tab.
    let (fixture, registry, token, options) = crash_after("after-workspace-move");
    assert!(!registry.join("agents/worker").exists());
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "sibling".to_owned(),
        tab_id: "project-tab".to_owned(),
        workspace_id: "project-workspace".to_owned(),
    });
    let error = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("stands"), "{error}");
    assert!(error.contains("another pane"), "{error}");
    journals_stand(&fixture, &registry);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .retain(|pane| pane.pane_id != "sibling");
    fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_moved_and_transferred(&fixture, &registry, &token);

    // The moved pane's harness is another process now.
    let (fixture, registry, _token, options) = crash_after("after-workspace-move");
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("project-pane".to_owned(), 999);
    let error = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("pinned harness process"), "{error}");
    journals_stand(&fixture, &registry);
    assert!(!registry.join("agents/worker").exists());

    // Both the recorded and the named pane are live.
    let (fixture, registry, _token, options) = crash_after("after-workspace-move");
    fixture.client.panes.lock().unwrap().push(Pane {
        pane_id: "owned".to_owned(),
        tab_id: "tab".to_owned(),
        workspace_id: "workspace".to_owned(),
    });
    let error = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("both the recorded pane"), "{error}");
    journals_stand(&fixture, &registry);

    // Published, then Herdr puts the pane back where it started. This
    // ordering never produces flipped but not moved, so a hand move
    // refuses instead of being read as a phase.
    let (fixture, registry, token, options) = crash_after("after-publish");
    assert!(registry.join("agents/worker").exists());
    let moved_panes = fixture.client.panes.lock().unwrap().clone();
    let pid = fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .remove("project-pane")
        .unwrap();
    *fixture.client.panes.lock().unwrap() = vec![Pane {
        pane_id: "owned".to_owned(),
        tab_id: "tab".to_owned(),
        workspace_id: "workspace".to_owned(),
    }];
    *fixture.client.named_pane.lock().unwrap() = "owned".to_owned();
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("owned".to_owned(), pid);
    let error = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap_err()
        .to_string();
    assert!(error.contains("published the destination record"), "{error}");
    journals_stand(&fixture, &registry);
    assert!(fixture.root.join("registry/agents/worker").exists());
    *fixture.client.panes.lock().unwrap() = moved_panes;
    *fixture.client.named_pane.lock().unwrap() = "project-pane".to_owned();
    fixture
        .client
        .harness_pids
        .lock()
        .unwrap()
        .insert("project-pane".to_owned(), pid);
    fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_moved_and_transferred(&fixture, &registry, &token);
}

#[test]
fn transfer_records_a_new_terminal_only_under_the_anchor_proof() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    let before = fixture.manager().load("worker").unwrap();
    let options = moving_options(&fixture);
    super::super::transfer::FAIL_TRANSFER_AT
        .with(|at| *at.borrow_mut() = Some("after-workspace-move"));
    assert!(fixture
        .manager()
        .transfer_registration("worker", &options)
        .is_err());
    super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
    // Herdr gave the moved pane a new terminal, which the fake's move
    // doesn't do on its own and the real client warns about.
    fixture
        .client
        .terminals
        .lock()
        .unwrap()
        .insert("project-pane".to_owned(), "term-reassigned".to_owned());
    fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    let after = ManagedAgents::new(&fixture.client, &registry)
        .unwrap()
        .load("worker")
        .unwrap();
    assert_eq!(after.terminal_id.as_deref(), Some("term-reassigned"));
    assert_eq!(after.harness_identity, before.harness_identity);
}

#[test]
fn transfer_policy_removed_mid_journal_finishes_and_changed_refuses() {
    let write_policy = |registry: &Path, label: Option<&str>| {
        let mut config = json!({"schema": "agentctl-profiles/v1", "profiles": {}});
        if let Some(label) = label {
            config["workspace"] = json!(label);
        }
        agent::atomic_json(&registry.join("profiles.json"), &config).unwrap();
    };
    for changed in [false, true] {
        let fixture = Fixture::new();
        live_queue(&fixture);
        let registry = workspace_destination(&fixture, "project-agents");
        let token = fixture.manager().load("worker").unwrap().token;
        let options = moving_options(&fixture);
        super::super::transfer::FAIL_TRANSFER_AT
            .with(|at| *at.borrow_mut() = Some("after-workspace-move"));
        assert!(fixture
            .manager()
            .transfer_registration("worker", &options)
            .is_err());
        super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
        if changed {
            write_policy(&registry, Some("subagents"));
            let error = fixture
                .manager()
                .transfer_registration("worker", &options)
                .unwrap_err()
                .to_string();
            assert!(error.contains("policy changed"), "{error}");
            assert!(error.contains("stands"), "{error}");
            write_policy(&registry, Some("project-agents"));
        } else {
            write_policy(&registry, None);
        }
        fixture
            .manager()
            .transfer_registration("worker", &options)
            .unwrap();
        assert_moved_and_transferred(&fixture, &registry, &token);
    }
}

#[test]
fn transfer_refuses_records_that_cant_move_natively_before_any_write() {
    // Admission is the same code in both forms, and the dry run takes
    // no locks, so whole-tree equality means what it says here.
    let refusing = |fixture: &Fixture| {
        let mut options = moving_options(fixture);
        options.dry_run = true;
        options
    };
    // A custom pane: how Muse usually launches, with no managed name
    // to recover the assigned pane by.
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    let registry = workspace_destination(&fixture, "project-agents");
    let before_source = tree(&fixture.root.join("registry"));
    let before_destination = tree(&registry);
    let error = fixture
        .manager()
        .transfer_registration("worker", &refusing(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("herdr-pane"), "{error}");
    assert!(error.contains("can't move natively"), "{error}");
    assert!(error.contains("agentctl stop worker"), "{error}");
    assert!(error.contains("--resume SESSION"), "{error}");
    assert!(error.contains("don't survive"), "{error}");
    assert_eq!(tree(&fixture.root.join("registry")), before_source);
    assert_eq!(tree(&registry), before_destination);
    assert!(fixture.client.moves.lock().unwrap().is_empty());

    // A split tab.
    let fixture = Fixture::new();
    fixture.start(None);
    fixture
        .client
        .panes
        .lock()
        .unwrap()
        .push(Fake::pane("sibling"));
    let registry = workspace_destination(&fixture, "project-agents");
    let before_destination = tree(&registry);
    let error = fixture
        .manager()
        .transfer_registration("worker", &refusing(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("contains another pane"), "{error}");
    assert_eq!(tree(&registry), before_destination);
    assert!(fixture.client.moves.lock().unwrap().is_empty());

    // No harness anchor, which a nested row also has no way to carry.
    let fixture = Fixture::new();
    fixture.start(None);
    let mut record = fixture.manager().load("worker").unwrap();
    record.harness_identity = None;
    record.anchor_rule = None;
    fixture.manager().save(&record).unwrap();
    workspace_destination(&fixture, "project-agents");
    let error = fixture
        .manager()
        .transfer_registration("worker", &refusing(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("agentctl anchor worker"), "{error}");
    assert!(fixture.client.moves.lock().unwrap().is_empty());

    // The managed name points somewhere else.
    let fixture = Fixture::new();
    fixture.start(None);
    *fixture.client.named_pane.lock().unwrap() = "elsewhere".to_owned();
    workspace_destination(&fixture, "project-agents");
    let error = fixture
        .manager()
        .transfer_registration("worker", &refusing(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("doesn't point at the recorded pane"), "{error}");
    assert!(fixture.client.moves.lock().unwrap().is_empty());

    // A pending standalone move keeps its own command.
    let fixture = Fixture::new();
    fixture.start(None);
    let record = fixture.manager().load("worker").unwrap();
    fixture
        .manager()
        .write_move_intent(&record, "project-workspace")
        .unwrap();
    workspace_destination(&fixture, "project-agents");
    let error = fixture
        .manager()
        .transfer_registration("worker", &refusing(&fixture))
        .unwrap_err()
        .to_string();
    assert!(error.contains("agentctl move worker"), "{error}");
    assert!(fixture.client.moves.lock().unwrap().is_empty());
}

#[test]
fn transfer_custom_pane_already_in_the_policy_workspace_still_flips() {
    let fixture = Fixture::new();
    fixture
        .manager()
        .start(
            "worker",
            &fixture.root,
            StartOptions {
                workspace_id: Some("workspace".to_owned()),
                harness: "muse".to_owned(),
                harness_args: vec!["--yolo".to_owned()],
                ..StartOptions::default()
            },
        )
        .unwrap();
    // The fake reports the started pane under `subagents`.
    let registry = workspace_destination(&fixture, "subagents");
    let token = fixture.manager().load("worker").unwrap().token;
    let mut options = moving_options(&fixture);
    options.to_registry = registry.clone();
    let result = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_eq!(result["workspace_move"], Value::Null, "{result}");
    assert_eq!(result["moved_presentation"], Value::Null);
    let after = ManagedAgents::new(&fixture.client, &registry)
        .unwrap()
        .load("worker")
        .unwrap();
    assert_eq!(after.token, token);
    assert_eq!(after.pane_id.as_deref(), Some("owned"));
    assert!(fixture.client.moves.lock().unwrap().is_empty());
}

#[test]
fn transfer_moved_pane_stays_reserved_while_the_journal_stands() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    let options = moving_options(&fixture);
    super::super::transfer::FAIL_TRANSFER_AT
        .with(|at| *at.borrow_mut() = Some("after-workspace-move"));
    assert!(fixture
        .manager()
        .transfer_registration("worker", &options)
        .is_err());
    super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
    // Adoption under another name can't take the pane Herdr assigned,
    // even though no destination record names it yet.
    let other = ManagedAgents::new(&fixture.client, &registry).unwrap();
    assert_eq!(
        other.claim_owner("project-pane", None, None).unwrap().as_deref(),
        Some("worker")
    );
    assert_eq!(
        other.claim_owner("owned", None, None).unwrap().as_deref(),
        Some("worker")
    );
}

#[test]
fn transfer_journal_refuses_an_incoherent_workspace_move() {
    let fixture = Fixture::new();
    fixture.start(None);
    workspace_destination(&fixture, "project-agents");
    let mut options = moving_options(&fixture);
    options.dry_run = true;
    let plan = fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    let journal = || {
        serde_json::from_value::<super::super::transfer::TransferJournal>(plan["journal"].clone())
            .unwrap()
    };
    journal().validate().unwrap();
    let mut bad = journal();
    bad.workspace_move.as_mut().unwrap().source_pane_id = "someone-else".to_owned();
    assert!(bad.validate().is_err(), "the move names another pane");
    let mut bad = journal();
    let plan = bad.workspace_move.as_mut().unwrap();
    plan.destination_workspace_id = plan.source_workspace_id.clone();
    assert!(bad.validate().is_err(), "the move goes nowhere");
    let mut bad = journal();
    bad.schema = "agentctl-transfer/v1".to_owned();
    assert!(
        bad.validate().is_err(),
        "a v1 reader mustn't flip without moving"
    );
}

#[test]
fn transfer_replaces_partial_staging_a_crash_left_behind() {
    let fixture = Fixture::new();
    live_queue(&fixture);
    let registry = workspace_destination(&fixture, "project-agents");
    let token = fixture.manager().load("worker").unwrap().token;
    let options = moving_options(&fixture);
    super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = Some("after-staging"));
    assert!(fixture
        .manager()
        .transfer_registration("worker", &options)
        .is_err());
    super::super::transfer::FAIL_TRANSFER_AT.with(|at| *at.borrow_mut() = None);
    // What a crash inside a copy leaves: a staged file holding some of
    // the bytes, which the rerun must replace rather than trust or
    // trip over.
    let staged = fs::read_dir(registry.join(".transfers"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.is_dir())
        .expect("staging directory");
    fs::write(
        staged.join("staged/agent/queue/processed/real-one.json"),
        b"{\"id\": \"real",
    )
    .unwrap();
    fixture
        .manager()
        .transfer_registration("worker", &options)
        .unwrap();
    assert_moved_and_transferred(&fixture, &registry, &token);
}
