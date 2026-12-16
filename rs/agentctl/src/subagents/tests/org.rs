use super::*;
use agent_queue::identity::{Ancestor, Ancestry};

fn registry(fixture: &Fixture) -> PathBuf {
    fixture.root.join("registry")
}

fn directory(fixture: &Fixture, name: &str) -> PathBuf {
    agent_queue::registry::directory(&registry(fixture), name).unwrap()
}

fn document(fixture: &Fixture, name: &str) -> Value {
    agent::read_private_json(&directory(fixture, name).join("agent.json")).unwrap()
}

fn edit(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
    let mut value = document(fixture, name);
    change(&mut value);
    agent::atomic_json(&directory(fixture, name).join("agent.json"), &value).unwrap();
}

fn template() -> Value {
    let scratch = Fixture::new();
    scratch.start(None);
    document(&scratch, "worker")
}

fn put(fixture: &Fixture, template: &Value, name: &str) -> String {
    put_pid(
        fixture,
        template,
        name,
        10_000
            + name.bytes().fold(0_u64, |held, byte| {
                held.wrapping_mul(131).wrapping_add(u64::from(byte))
            }) % 50_000,
    )
}

fn put_pid(fixture: &Fixture, template: &Value, name: &str, pid: u64) -> String {
    let mut value = template.clone();
    let token = format!("{name}-generation");
    value["name"] = json!(name);
    value["token"] = json!(token);
    value["pane_id"] = json!(format!("{name}-pane"));
    value["tab_id"] = json!(format!("{name}-tab"));
    value["terminal_id"] = Value::Null;
    value["lifecycle"] = json!("running");
    value["paused"] = json!(false);
    value["cwd"] = json!(fixture.root.display().to_string());
    value["harness_identity"] = json!(Fake::harness(pid));
    null_session_fields(&mut value);
    for key in [
        "created_by",
        "managed_by",
        "purpose",
        "slot",
        "team_speaker",
    ] {
        value.as_object_mut().unwrap().remove(key);
    }
    value["slot"] = Value::Null;
    agent_queue::registry::prepare(&registry(fixture)).unwrap();
    let directory = directory(fixture, name);
    if !directory.exists() {
        DirBuilder::new().mode(0o700).create(&directory).unwrap();
    }
    agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
    token
}

fn edge(fixture: &Fixture, agent: &str) -> Value {
    json!({
        "agent": agent,
        "registry": fs::canonicalize(registry(fixture)).unwrap().display().to_string(),
        "token": format!("{agent}-generation"),
        "proof": "assigned",
    })
}

fn managed(fixture: &Fixture, name: &str, manager: &str) {
    let value = edge(fixture, manager);
    edit(fixture, name, |document| document["managed_by"] = value);
}

fn designate(fixture: &Fixture, manager: &ManagedAgents<'_, Fake>, name: &str) {
    manager
        .coordinator_set_in(name, &fixture.root.join("none"))
        .unwrap();
}

fn move_root(
    fixture: &Fixture,
    manager: &ManagedAgents<'_, Fake>,
    root: &str,
    dry: bool,
) -> Result<Value> {
    manager.org_move_in(
        &org::OrgMoveRequest::Root(root.to_owned()),
        dry,
        &fixture.root.join("teams-state"),
    )
}

fn move_under(
    fixture: &Fixture,
    manager: &ManagedAgents<'_, Fake>,
    agent: &str,
    parent: &str,
    dry: bool,
) -> Result<Value> {
    manager.org_move_in(
        &org::OrgMoveRequest::Under {
            agent: agent.to_owned(),
            parent: parent.to_owned(),
        },
        dry,
        &fixture.root.join("teams-state"),
    )
}

fn parents(document: &Value, when: &str) -> BTreeMap<String, Option<String>> {
    serde_json::from_value(document[when]["parents"].clone()).unwrap()
}

fn writes(document: &Value) -> Vec<(String, String, String)> {
    document["writes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|write| {
            (
                write["kind"].as_str().unwrap().to_owned(),
                write["agent"].as_str().unwrap().to_owned(),
                write["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Every path under `root`, directories by name and files by bytes,
/// so a dry run that creates even a lock file fails the comparison.
fn registry_bytes(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(root: &Path, at: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        let mut entries: Vec<_> = fs::read_dir(at).unwrap().flatten().collect();
        entries.sort_by_key(|entry| entry.path());
        for entry in entries {
            let path = entry.path();
            let held = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                out.insert(held, None);
                walk(root, &path, out);
            } else {
                out.insert(held, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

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
        boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
        links,
    }))
}

fn owner_ok() -> std::result::Result<(String, String), String> {
    Ok(("owner".to_owned(), "/dev/pts/1".to_owned()))
}

fn owner_err() -> std::result::Result<(String, String), String> {
    Err("console needs a terminal on standard input".to_owned())
}

#[test]
fn a_new_root_keeps_every_report_the_old_coordinator_only_looked_like_it_had() {
    // The live shape (#3135): the old coordinator holds an explicit
    // report, a stopped manager with its own lane, and four agents
    // the tree merely hangs under it, plus a cycle it cuts there.
    // The new root already holds a child of its own.
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "old",
        "liaison",
        "liaison-lane",
        "explicit",
        "unmanaged",
        "stale",
        "malformed",
        "selfish",
        "stopped",
        "stopped-lane",
        "cyc-a",
        "cyc-b",
        "cyc-c",
    ] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "old");
    managed(&fixture, "liaison-lane", "liaison");
    managed(&fixture, "explicit", "old");
    managed(&fixture, "stopped", "old");
    managed(&fixture, "stopped-lane", "stopped");
    managed(&fixture, "cyc-a", "cyc-b");
    managed(&fixture, "cyc-b", "cyc-c");
    managed(&fixture, "cyc-c", "cyc-a");
    managed(&fixture, "selfish", "selfish");
    edit(&fixture, "stopped", |d| d["lifecycle"] = json!("stopped"));
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    edit(
        &fixture,
        "stale",
        |d| d["managed_by"] = json!({"agent": "gone", "registry": registry_text, "token": "gone-generation", "proof": "assigned"}),
    );
    edit(&fixture, "malformed", |d| d["managed_by"] = json!("oops"));
    let manager = fixture.manager();
    designate(&fixture, &manager, "old");
    // Restore would get all three things wrong, and a declaration
    // still pins the old coordinator.
    agent::atomic_json(
        &registry(&fixture).join("restore.json"),
        &json!({"schema": "agentctl-restore/v1", "coordinator": "old",
                "exclude": ["liaison"], "agents": ["explicit", "liaison"]}),
    )
    .unwrap();
    let declaration = fixture
        .root
        .join("teams-state/teams.d/tools/declaration.json");
    fs::create_dir_all(declaration.parent().unwrap()).unwrap();
    agent::atomic_json(
        &declaration,
        &json!({"schema": "agent-teams-declaration/v1", "team": "tools",
                "deliverer": {"kind": "agentctl-queue", "registry": registry_text, "agent": "old"},
                "coordinator": {"designation": "registry"}, "accepts_from": [], "limits": {}}),
    )
    .unwrap();

    let dry = move_root(&fixture, &manager, "liaison", true).unwrap();
    assert_eq!(dry["schema"], "agentctl-org-move/v1");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["read_back"]["checked"], false);
    let before = parents(&dry, "before");
    let after = parents(&dry, "after");
    for name in ["unmanaged", "stale", "malformed", "selfish", "cyc-a"] {
        assert_eq!(before[name].as_deref(), Some("old"), "{name} before: {dry}");
        assert_eq!(after[name].as_deref(), Some("old"), "{name} after: {dry}");
    }
    assert_eq!(after["liaison"], None);
    assert_eq!(after["old"].as_deref(), Some("liaison"));
    assert_eq!(after["liaison-lane"].as_deref(), Some("liaison"));
    assert_eq!(after["stopped-lane"].as_deref(), Some("stopped"));
    assert_eq!(after["cyc-c"].as_deref(), Some("cyc-a"));
    assert_eq!(after["cyc-b"].as_deref(), Some("cyc-c"));
    let planned = writes(&dry);
    for expected in [
        ("pin", "cyc-a", "cycle-cut"),
        ("pin", "malformed", "malformed-edge"),
        ("pin", "selfish", "self-edge"),
        ("pin", "stale", "stale-token"),
        ("pin", "unmanaged", "unmanaged"),
        ("subject", "liaison", "requested-root"),
        ("subject", "old", "previous-coordinator"),
        ("designation", "liaison", "requested-root"),
    ] {
        let expected = (
            expected.0.to_owned(),
            expected.1.to_owned(),
            expected.2.to_owned(),
        );
        assert!(
            planned.contains(&expected),
            "{expected:?} not in {planned:?}"
        );
    }
    assert_eq!(
        planned.last().unwrap().0,
        "designation",
        "designation last: {planned:?}"
    );
    let warnings = dry["warnings"].to_string();
    for needle in [
        "restore.json names coordinator",
        "restore.json excludes the new root",
        "agents list without",
        "does not change chat bridges",
        "pins:",
    ] {
        assert!(warnings.contains(needle), "{needle} not in {warnings}");
    }
    let text = org::render_org_move(&dry);
    assert!(
        text.contains("Before\n") && text.contains("After\n"),
        "{text}"
    );
    let done = move_root(&fixture, &manager, "liaison", false).unwrap();
    assert_eq!(done["read_back"]["ok"], true, "{done}");
    assert_eq!(
        manager.designated_coordinator().unwrap().as_deref(),
        Some("liaison")
    );
    assert_eq!(parents(&done, "after"), after);
    // The tree on disk is the planned tree, edges included.
    let tree = manager.tree().unwrap();
    assert_eq!(tree["coordinator"], "liaison");
    for name in ["unmanaged", "stale", "malformed", "selfish", "cyc-a"] {
        assert_eq!(
            document(&fixture, name)["managed_by"]["agent"],
            "old",
            "{name}"
        );
    }
    assert!(document(&fixture, "liaison").get("managed_by").is_none());
    assert_eq!(document(&fixture, "old")["managed_by"]["agent"], "liaison");
    // Assembly guard (#3129): a coordinator replacement rewires the
    // old generation's explicit reports to the new root, and this
    // tree is one where that rewire would move them. Org reaches
    // the shared designation write only, so they stay with old.
    assert_eq!(document(&fixture, "explicit")["managed_by"]["agent"], "old");
    assert_eq!(document(&fixture, "stopped")["managed_by"]["agent"], "old");
    // The declaration fix and host index `coordinator set` makes,
    // both isolated in the fixture.
    assert_eq!(
        done["team_declarations"]["fixed"].as_array().unwrap().len(),
        1,
        "{done}"
    );
    assert!(agent::read_private_json(&declaration).unwrap()["deliverer"]
        .get("agent")
        .is_none());
    assert_eq!(done["host_index"]["registered"], true, "{done}");
    // Restore was warned about, never edited.
    assert_eq!(
        agent::read_private_json(&registry(&fixture).join("restore.json")).unwrap()["coordinator"],
        "old"
    );
    // A repeat is a no-op, so recovery past the designation works.
    let again = move_root(&fixture, &manager, "liaison", false).unwrap();
    assert!(again["writes"].as_array().unwrap().is_empty(), "{again}");
    assert_eq!(again["read_back"]["ok"], true);
}

#[test]
fn a_subtree_move_and_a_cycle_member_move_keep_everyone_else_where_they_were() {
    let fixture = Fixture::new();
    let template = template();
    for name in [
        "coord", "left", "right", "lane", "deep", "outside", "cyc-a", "cyc-b", "cyc-c",
    ] {
        put(&fixture, &template, name);
    }
    for (name, manager_name) in [
        ("left", "coord"),
        ("right", "coord"),
        ("lane", "left"),
        ("deep", "lane"),
        ("outside", "coord"),
        ("cyc-a", "cyc-b"),
        ("cyc-b", "cyc-c"),
        ("cyc-c", "cyc-a"),
    ] {
        managed(&fixture, name, manager_name);
    }
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");

    let done = move_under(&fixture, &manager, "lane", "right", false).unwrap();
    let after = parents(&done, "after");
    assert_eq!(after["lane"].as_deref(), Some("right"));
    assert_eq!(
        after["deep"].as_deref(),
        Some("lane"),
        "the subtree came along"
    );
    assert_eq!(writes(&done).len(), 1, "one edge was asked for: {done}");

    // Moving one cycle member would let the cut node follow it, so
    // the cut node is pinned where the tree had cut it.
    let done = move_under(&fixture, &manager, "cyc-b", "outside", false).unwrap();
    let after = parents(&done, "after");
    assert_eq!(after["cyc-b"].as_deref(), Some("outside"));
    assert_eq!(after["cyc-a"].as_deref(), Some("coord"), "{done}");
    assert_eq!(after["cyc-c"].as_deref(), Some("cyc-a"));
    assert!(
        writes(&done).contains(&("pin".into(), "cyc-a".into(), "cycle-cut".into())),
        "{done}"
    );
}

#[test]
fn a_coordinators_own_manager_does_not_close_a_cycle_through_a_move() {
    // Found by brute force over small graphs: the tree ignores the
    // root's manager, so a move can close a raw cycle through it
    // while every divergent node already records its desired parent.
    let fixture = Fixture::new();
    let template = template();
    for name in ["a", "b", "c"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "b", "a");
    managed(&fixture, "c", "b");
    let manager = fixture.manager();
    designate(&fixture, &manager, "b");
    let done = move_under(&fixture, &manager, "a", "c", false).unwrap();
    let after = parents(&done, "after");
    assert_eq!(after["a"].as_deref(), Some("c"), "{done}");
    assert_eq!(after["b"], None);
    assert!(
        writes(&done).contains(&("pin".into(), "b".into(), "coordinator-edge".into())),
        "{done}"
    );
    assert!(document(&fixture, "b").get("managed_by").is_none());
}

#[test]
fn a_move_never_leaves_a_raw_cycle_the_effective_tree_hides() {
    // The review's first shape (#3135): b was managed by a, then b
    // became coordinator without clearing that edge. Making the
    // tree's own picture explicit used to close a raw a-b cycle that
    // changed no effective parent, so the read-back passed and the
    // strict split checks refused every later split.
    let fixture = Fixture::new();
    let template = template();
    for name in ["a", "b", "sub"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "b", "a");
    managed(&fixture, "sub", "b");
    let manager = fixture.manager();
    designate(&fixture, &manager, "b");
    let done = move_under(&fixture, &manager, "a", "b", false).unwrap();
    assert!(
        writes(&done).contains(&("pin".into(), "b".into(), "coordinator-edge".into())),
        "{done}"
    );
    assert!(document(&fixture, "b").get("managed_by").is_none());
    assert_eq!(document(&fixture, "a")["managed_by"]["agent"], "b");
    manager
        .manage("a", ManageAction::By("sub".to_owned()))
        .unwrap();
    assert_eq!(document(&fixture, "a")["managed_by"]["agent"], "sub");

    // The second shape reshapes a standing cycle instead: a and b
    // name each other, c and d hang under a, and moving b under c
    // used to leave a-b-c-a. A disconnected cycle stays untouched,
    // because preserving it is what the move was asked to do.
    let fixture = Fixture::new();
    for name in ["a", "b", "c", "d", "x", "y"] {
        put(&fixture, &template, name);
    }
    for (name, manager_name) in [
        ("a", "b"),
        ("b", "a"),
        ("c", "a"),
        ("d", "a"),
        ("x", "y"),
        ("y", "x"),
    ] {
        managed(&fixture, name, manager_name);
    }
    let manager = fixture.manager();
    let done = move_under(&fixture, &manager, "b", "c", false).unwrap();
    assert!(
        writes(&done).contains(&("pin".into(), "a".into(), "raw-cycle".into())),
        "{done}"
    );
    assert!(document(&fixture, "a").get("managed_by").is_none());
    assert_eq!(document(&fixture, "b")["managed_by"]["agent"], "c");
    assert_eq!(document(&fixture, "x")["managed_by"]["agent"], "y");
    assert_eq!(document(&fixture, "y")["managed_by"]["agent"], "x");
    manager
        .manage("b", ManageAction::By("d".to_owned()))
        .unwrap();
    assert_eq!(document(&fixture, "b")["managed_by"]["agent"], "d");

    // Attaching a lane under a cycle touches that cycle too. The
    // lane itself sits on no cycle, but its chain reaches one, and
    // that is the chain the strict checks walk.
    let fixture = Fixture::new();
    for name in ["a", "b", "coord", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "a", "b");
    managed(&fixture, "b", "a");
    managed(&fixture, "lane", "coord");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let done = move_under(&fixture, &manager, "lane", "b", false).unwrap();
    assert!(
        writes(&done).contains(&("pin".into(), "a".into(), "raw-cycle".into())),
        "{done}"
    );
    assert_eq!(document(&fixture, "a")["managed_by"]["agent"], "coord");
    manager
        .manage("lane", ManageAction::By("a".to_owned()))
        .unwrap();

    // A repeat is judged too. Naming the current root moves no
    // designation, but it must not bless a cycle through that root
    // as a no-op.
    let fixture = Fixture::new();
    for name in ["a", "b"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "a", "b");
    managed(&fixture, "b", "a");
    let manager = fixture.manager();
    designate(&fixture, &manager, "b");
    let done = move_root(&fixture, &manager, "b", false).unwrap();
    assert_eq!(
        writes(&done),
        vec![("pin".into(), "b".into(), "coordinator-edge".into())],
        "{done}"
    );
    assert!(document(&fixture, "b").get("managed_by").is_none());
    assert!(
        !done["warnings"].to_string().contains("writes nothing"),
        "{done}"
    );
}

#[test]
fn ambiguous_and_foreign_cases_refuse_by_name_and_change_nothing() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "liaison", "lane", "deep", "foreign", "failed"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    managed(&fixture, "lane", "liaison");
    managed(&fixture, "deep", "lane");
    edit(&fixture, "foreign", |d| {
        d["managed_by"] = json!({"agent": "boss", "registry": "/elsewhere/.agentctl",
                                 "token": "boss-generation", "proof": "assigned"})
    });
    edit(&fixture, "failed", |d| {
        d["lifecycle"] = json!("launch_failed")
    });
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let before = registry_bytes(&registry(&fixture));
    let refused_with = |result: Result<Value>, needle: &str| {
        let error = result.unwrap_err();
        assert_eq!(error.exit_code(), 1, "{error}");
        assert!(
            error.to_string().contains(needle),
            "{needle} not in {error}"
        );
    };
    refused_with(
        move_under(&fixture, &manager, "liaison", "deep", false),
        "would make a cycle",
    );
    refused_with(
        move_under(&fixture, &manager, "coord", "liaison", false),
        "--root liaison",
    );
    refused_with(
        move_under(&fixture, &manager, "lane", "lane", false),
        "cannot report to itself",
    );
    refused_with(
        move_root(&fixture, &manager, "failed", false),
        "launch_failed",
    );
    // The plan would pin the foreign report under the old root.
    refused_with(move_root(&fixture, &manager, "liaison", false), "foreign");
    // A real run takes its locks before it can refuse, so lock files
    // may be new; every record and the designation must be exact.
    let state = |bytes: BTreeMap<String, Option<Vec<u8>>>| {
        bytes
            .into_iter()
            .filter(|(path, _)| !path.contains(".lock") && !path.starts_with("locks"))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(
        state(registry_bytes(&registry(&fixture))),
        state(before),
        "a refusal changed something"
    );

    // Moving the foreign-managed agent itself is explicit.
    let done = move_under(&fixture, &manager, "foreign", "liaison", false).unwrap();
    assert_eq!(
        parents(&done, "after")["foreign"].as_deref(),
        Some("liaison")
    );
}

#[test]
fn duplicate_tokens_unreadable_records_journals_and_aliases_refuse() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "liaison", "lane", "twin"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    managed(&fixture, "lane", "liaison");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");

    // Two records answering to the token lane's edge names.
    edit(&fixture, "twin", |d| {
        d["former_tokens"] = json!(["liaison-generation"])
    });
    let error = move_root(&fixture, &manager, "liaison", true).unwrap_err();
    assert!(
        error.to_string().contains("more than one registered agent"),
        "{error}"
    );
    edit(&fixture, "twin", |d| {
        d.as_object_mut().unwrap().remove("former_tokens");
    });

    // A name that is both a live alias and a live record.
    let aliases = registry(&fixture).join("aliases");
    fs::create_dir_all(&aliases).unwrap();
    agent::atomic_json(
        &aliases.join("lane.json"),
        &json!({"schema": "agentctl-alias/v1", "old": "lane", "new": "coord",
                "token": "coord-generation", "created": 1.0, "expires": 9_999_999_999.0}),
    )
    .unwrap();
    let error = move_under(&fixture, &manager, "lane", "coord", true).unwrap_err();
    assert!(error.to_string().contains("both a live alias"), "{error}");
    fs::remove_file(aliases.join("lane.json")).unwrap();

    // A journal directory that cannot be judged is not an empty one.
    let renames = registry(&fixture).join(".renames");
    fs::create_dir_all(&renames).unwrap();
    fs::set_permissions(&renames, fs::Permissions::from_mode(0o700)).unwrap();
    agent::atomic_json(&renames.join("bad.json"), &json!({"schema": "nope"})).unwrap();
    let error = move_root(&fixture, &manager, "liaison", true).unwrap_err();
    assert!(error.to_string().contains("rename journal"), "{error}");
    fs::remove_dir_all(&renames).unwrap();

    // An unreadable record is named, never dropped from the tree.
    let path = directory(&fixture, "twin").join("agent.json");
    fs::write(&path, "{").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let error = move_root(&fixture, &manager, "liaison", true).unwrap_err();
    assert!(error.to_string().contains("twin"), "{error}");
    assert_eq!(error.exit_code(), 1);

    // An unresolved designation has no root to insert above.
    put(&fixture, &template, "twin");
    agent::atomic_json(
        &registry(&fixture).join("coordinator.json"),
        &json!({"schema": "agentctl-coordinator/v1", "name": "gone",
                "token": "gone-generation", "set_at": 0}),
    )
    .unwrap();
    let error = move_root(&fixture, &manager, "liaison", true).unwrap_err();
    assert!(error.to_string().contains("unresolved"), "{error}");
    let error = move_under(&fixture, &manager, "lane", "coord", true).unwrap_err();
    assert!(error.to_string().contains("unresolved"), "{error}");
}

#[test]
fn a_dry_run_writes_nothing_at_all_and_expired_aliases_stay_put() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "liaison", "unmanaged"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let aliases = registry(&fixture).join("aliases");
    fs::create_dir_all(&aliases).unwrap();
    agent::atomic_json(
        &aliases.join("old-name.json"),
        &json!({"schema": "agentctl-alias/v1", "old": "old-name", "new": "liaison",
                "token": "liaison-generation", "created": 1.0, "expires": 2.0}),
    )
    .unwrap();
    let before = registry_bytes(&registry(&fixture));
    let dry = move_root(&fixture, &manager, "liaison", true).unwrap();
    assert_eq!(dry["dry_run"], true);
    assert_eq!(
        registry_bytes(&registry(&fixture)),
        before,
        "the dry run wrote"
    );
    assert!(
        !fixture.root.join("teams-state").exists(),
        "no declaration state"
    );
    let error = move_root(&fixture, &manager, "old-name", true).unwrap_err();
    assert!(error.to_string().contains("has expired"), "{error}");
    assert_eq!(
        registry_bytes(&registry(&fixture)),
        before,
        "an expired alias was pruned"
    );
}

#[test]
fn the_cap_refuses_an_asked_move_and_only_warns_on_a_new_root() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "dest", "one", "two", "lane", "unmanaged"] {
        put(&fixture, &template, name);
    }
    for (name, manager_name) in [
        ("dest", "coord"),
        ("one", "dest"),
        ("two", "dest"),
        ("lane", "coord"),
    ] {
        managed(&fixture, name, manager_name);
    }
    fs::write(
        registry(&fixture).join("settings.json"),
        "{\"direct_report_cap\": 2}",
    )
    .unwrap();
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let error = move_under(&fixture, &manager, "lane", "dest", false).unwrap_err();
    assert_eq!(error.exit_code(), 1, "{error}");
    assert!(error.to_string().contains("direct_report_cap 2"), "{error}");
    assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "coord");

    // The old coordinator's counted span jumps once the unmanaged
    // report becomes explicit, but its effective team did not grow.
    let done = move_root(&fixture, &manager, "dest", false).unwrap();
    let warnings = done["warnings"].to_string();
    assert!(warnings.contains("over direct_report_cap 2"), "{warnings}");
    assert_eq!(done["read_back"]["ok"], true);
}

#[test]
fn a_partial_write_and_a_read_back_mismatch_are_named_seventy_fives() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "liaison", "a-lane", "z-lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    fs::set_permissions(
        directory(&fixture, "z-lane"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let error = move_root(&fixture, &manager, "liaison", false).unwrap_err();
    assert_eq!(error.exit_code(), 75, "{error}");
    let text = error.to_string();
    assert!(text.contains("moved a-lane"), "{text}");
    assert!(text.contains("not moved z-lane"), "{text}");
    assert!(text.contains("designation was not written"), "{text}");
    assert!(
        text.contains("org move --root liaison"),
        "the repeat command: {text}"
    );
    fs::set_permissions(
        directory(&fixture, "z-lane"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let done = move_root(&fixture, &manager, "liaison", false).unwrap();
    assert_eq!(
        done["read_back"]["ok"], true,
        "the repeat finished it: {done}"
    );

    // A writer that ignored every lock, between the writes and the
    // read-back, must not read as success.
    let fixture = Fixture::new();
    for name in ["coord", "liaison", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    managed(&fixture, "lane", "coord");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let root = fixture.root.clone();
    let error = manager
        .org_move_with_hook(
            &org::OrgMoveRequest::Root("liaison".to_owned()),
            false,
            &fixture.root.join("teams-state"),
            &|| {
                // Rewrite lane's edge behind the locks.
                let path = root.join("registry/agents/lane/agent.json");
                let mut value = agent::read_private_json(&path).unwrap();
                value["managed_by"]["agent"] = json!("liaison");
                value["managed_by"]["token"] = json!("liaison-generation");
                agent::atomic_json(&path, &value).unwrap();
            },
        )
        .unwrap_err();
    assert_eq!(error.exit_code(), 75, "{error}");
    assert!(
        error.to_string().contains("does not match the plan"),
        "{error}"
    );
    assert!(error.to_string().contains("lane"), "{error}");

    // A raw edge the effective tree ignores counts too. The tree
    // forces coord to no parent either way, so only a raw comparison
    // can see its recorded manager change behind the locks.
    let fixture = Fixture::new();
    for name in ["coord", "lane", "x", "y"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "coord", "x");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let root = fixture.root.clone();
    let y_edge = edge(&fixture, "y");
    let error = manager
        .org_move_with_hook(
            &org::OrgMoveRequest::Under {
                agent: "lane".to_owned(),
                parent: "coord".to_owned(),
            },
            false,
            &fixture.root.join("teams-state"),
            &|| {
                let path = root.join("registry/agents/coord/agent.json");
                let mut value = agent::read_private_json(&path).unwrap();
                value["managed_by"] = y_edge.clone();
                agent::atomic_json(&path, &value).unwrap();
            },
        )
        .unwrap_err();
    assert_eq!(error.exit_code(), 75, "{error}");
    assert!(error.to_string().contains("records a manager"), "{error}");
}

#[test]
fn nested_records_are_pinned_and_granted_through_their_extensions() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "liaison", "nested-lane", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "liaison", "coord");
    managed(&fixture, "lane", "nested-lane");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    // The lane that needs a pin, and later a grant, is a nested row.
    let nested = super::control::nested_v2_record(&document(&fixture, "nested-lane"), json!({}));
    agent::atomic_json(
        &directory(&fixture, "nested-lane").join("agent.json"),
        &nested,
    )
    .unwrap();

    let done = move_root(&fixture, &manager, "liaison", false).unwrap();
    assert_eq!(done["read_back"]["ok"], true, "{done}");
    let stored = document(&fixture, "nested-lane");
    assert_eq!(
        stored["schema"], "agentctl-session/v2",
        "still nested: {stored}"
    );
    assert_eq!(stored["extensions"]["managed_by"]["agent"], "coord");

    let granted = manager
        .org_speaker_grant("nested-lane", owner_ok())
        .unwrap();
    assert_eq!(granted["speaker"]["current"], true, "{granted}");
    let stored = document(&fixture, "nested-lane");
    assert_eq!(
        stored["extensions"]["team_speaker"]["schema"],
        "agentctl-team-speaker/v1"
    );
    assert_eq!(
        stored["extensions"]["team_speaker"]["root"]["name"],
        "liaison"
    );
}

#[test]
fn a_speaker_grant_is_explicit_revocable_and_stale_under_a_new_root() {
    let fixture = Fixture::new();
    let template = template();
    put_pid(&fixture, &template, "coord", 88);
    put_pid(&fixture, &template, "lieutenant", 77);
    for name in ["lane", "loner", "liaison", "failed", "failed-lane"] {
        put(&fixture, &template, name);
    }
    for (name, manager_name) in [
        ("lieutenant", "coord"),
        ("lane", "lieutenant"),
        ("loner", "coord"),
        ("liaison", "coord"),
        ("failed", "coord"),
        ("failed-lane", "failed"),
    ] {
        managed(&fixture, name, manager_name);
    }
    edit(&fixture, "failed", |d| {
        d["lifecycle"] = json!("launch_failed")
    });
    let mut manager = fixture.manager();
    designate(&fixture, &manager, "coord");

    // Only the root or the owner may grant, and a proved lane cannot
    // borrow the owner's terminal.
    manager.caller_ancestry = called_from(&[77]);
    let error = manager
        .org_speaker_grant("lieutenant", owner_ok())
        .unwrap_err();
    assert!(
        error.to_string().contains("not the designated coordinator"),
        "{error}"
    );
    manager.caller_ancestry = Some(None);
    let error = manager
        .org_speaker_grant("lieutenant", owner_err())
        .unwrap_err();
    assert!(error.to_string().contains("owner console"), "{error}");
    for (name, needle) in [
        ("coord", "already speaks"),
        ("loner", "not a lieutenant"),
        ("failed", "launch_failed"),
    ] {
        let error = manager.org_speaker_grant(name, owner_ok()).unwrap_err();
        assert_eq!(error.exit_code(), 1, "{error}");
        assert!(
            error.to_string().contains(needle),
            "{needle} not in {error}"
        );
    }

    // The proved root grants it, and the grant records how.
    manager.caller_ancestry = called_from(&[88]);
    let granted = manager
        .org_speaker_grant("lieutenant", owner_err())
        .unwrap();
    assert_eq!(granted["granted"], true, "{granted}");
    assert_eq!(granted["speaker"]["current"], true);
    assert_eq!(granted["speaker"]["granted_by"], "coord");
    let stored = document(&fixture, "lieutenant");
    assert_eq!(
        stored["team_speaker"]["proof"]["kind"],
        "designated-coordinator"
    );
    assert_eq!(stored["team_speaker"]["root"]["token"], "coord-generation");
    let grant_id = granted["speaker"]["grant_id"].as_str().unwrap().to_owned();
    assert_eq!(grant_id.len(), 32);
    manager.caller_ancestry = Some(None);

    // The resolved view agent-teams shells, with no raw token.
    let listed = manager.org_speaker_list().unwrap();
    assert_eq!(listed["schema"], "agentctl-team-speakers/v1");
    assert_eq!(listed["coordinator"]["name"], "coord");
    assert_eq!(listed["speakers"].as_array().unwrap().len(), 1);
    assert_eq!(listed["speakers"][0]["grant_id"], json!(grant_id));
    assert_eq!(listed["speakers"][0]["reason"], Value::Null);
    assert!(
        !listed.to_string().contains("generation"),
        "no raw token: {listed}"
    );
    // A re-grant keeps the same grant, and eligibility does not
    // flicker when the report moves away.
    let again = manager.org_speaker_grant("lieutenant", owner_ok()).unwrap();
    assert_eq!(again["granted"], false);
    assert_eq!(again["speaker"]["grant_id"], json!(grant_id));
    move_under(&fixture, &manager, "lane", "coord", false).unwrap();
    assert_eq!(
        manager.org_speaker_list().unwrap()["speakers"][0]["current"],
        true
    );

    // The tree shows it in text and JSON.
    let tree = manager.tree().unwrap();
    let text = render_tree(&tree);
    assert!(
        text.contains("lieutenant (running; team speaker)"),
        "{text}"
    );
    assert!(tree.to_string().contains("\"team_speaker\""));

    // A revive keeps the grant beside the edges.
    let previous = manager.load("lieutenant").unwrap();
    let mut revived = previous.clone();
    revived.token = "lieutenant-revived".to_owned();
    revived.extra.remove("team_speaker");
    revived.succeed(&previous, true);
    assert!(revived.team_speaker_grant().is_some());

    // A new root makes the grant stale, by name, and the tree says
    // stale rather than implying authority that is not there.
    let done = move_root(&fixture, &manager, "liaison", false).unwrap();
    assert!(
        done["warnings"].to_string().contains("team speaker"),
        "{done}"
    );
    let listed = manager.org_speaker_list().unwrap();
    assert_eq!(listed["speakers"][0]["current"], false);
    assert!(
        listed["speakers"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("root generation changed"),
        "{listed}"
    );
    let text = render_tree(&manager.tree().unwrap());
    assert!(text.contains("stale team-speaker grant"), "{text}");

    let revoked = manager
        .org_speaker_revoke("lieutenant", owner_ok())
        .unwrap();
    assert_eq!(revoked["revoked"], true, "{revoked}");
    assert!(revoked["previous"].is_object());
    assert!(manager.org_speaker_list().unwrap()["speakers"]
        .as_array()
        .unwrap()
        .is_empty());
    let revoked = manager
        .org_speaker_revoke("lieutenant", owner_ok())
        .unwrap();
    assert_eq!(revoked["revoked"], false);
}

#[test]
fn no_designation_lists_speakers_as_not_current() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "lieutenant", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "lieutenant", "coord");
    managed(&fixture, "lane", "lieutenant");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    manager.org_speaker_grant("lieutenant", owner_ok()).unwrap();
    move_root(&fixture, &manager, "lieutenant", false).unwrap();
    let listed = manager.org_speaker_list().unwrap();
    assert_eq!(listed["speakers"][0]["current"], false, "{listed}");
    assert!(
        listed["speakers"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("speaker is the designated coordinator"),
        "{listed}"
    );
    manager.coordinator_clear().unwrap();
    let listed = manager.org_speaker_list().unwrap();
    assert_eq!(listed["coordinator"], Value::Null, "{listed}");
    assert_eq!(listed["speakers"][0]["current"], false);
    assert!(listed["speakers"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("no coordinator"));
    // The owner may still take the grant away.
    assert_eq!(
        manager
            .org_speaker_revoke("lieutenant", owner_ok())
            .unwrap()["revoked"],
        true
    );
    // And an under move still works with no root at all.
    let done = move_under(&fixture, &manager, "lane", "coord", false).unwrap();
    assert_eq!(done["coordinator"], Value::Null);
    assert_eq!(done["read_back"]["ok"], true);
}

#[test]
fn a_name_set_that_changed_while_the_locks_were_taken_refuses_with_a_repeat() {
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "lane"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "lane", "coord");
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let holder = manager.lock_exact("lane").unwrap();
    std::thread::scope(|scope| {
        let waiting =
            scope.spawn(|| move_under(&fixture, &fixture.manager(), "lane", "coord", false));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let report = crate::lock_wait::contention(&registry(&fixture), "lane");
            if report["waiters"]
                .as_array()
                .is_some_and(|list| !list.is_empty())
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "org move never waited: {report}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        put(&fixture, &template, "z-new");
        drop(holder);
        let error = waiting.join().unwrap().unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(error.to_string().contains("z-new"), "{error}");
        assert!(error.to_string().contains("repeat the command"), "{error}");
    });
}

#[test]
fn org_writes_take_designation_before_the_lifecycle_locks() {
    // #3129's replacement and repair paths take binding, then
    // designation, then their lifecycle locks. Org must meet them
    // in that one global order: holding lane's lifecycle lock here,
    // the waiting move has to be holding designation already, or a
    // set could hold designation and wait for a lane while this
    // move held the lane and waited for designation. Move and
    // speaker writes share `org_locks`, so this one path pins the set.
    let fixture = Fixture::new();
    let template = template();
    for name in ["coord", "lane"] {
        put(&fixture, &template, name);
    }
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let holder = manager.lock_exact("lane").unwrap();
    std::thread::scope(|scope| {
        let waiting =
            scope.spawn(|| move_under(&fixture, &fixture.manager(), "lane", "coord", false));
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut designation_held = false;
        while std::time::Instant::now() < deadline {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(registry(&fixture).join(".coordinator.lock"))
                .unwrap();
            if FileExt::try_lock_exclusive(&file).is_err() {
                designation_held = true;
                break;
            }
            drop(file);
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(holder);
        let done = waiting.join().unwrap().unwrap();
        assert!(
            designation_held,
            "org waited for a lifecycle lock without holding designation first"
        );
        assert_eq!(done["read_back"]["ok"], true, "{done}");
    });
}

#[test]
fn a_set_and_an_org_root_move_take_turns_in_both_orders() {
    // The assembled tree's deadlock gate (#3129, #3135). Each branch
    // pinned its own half of the global order; here a real set and a
    // real root move meet in one registry, in both orders, with the
    // first one stopped part way through its lock set. Holding
    // lane's lifecycle lock does that: the first writer takes
    // chat-binding and designation and then waits for lane, so the
    // second can only queue behind binding. A lock inversion, or a
    // rewire that had moved into the shared designation half (where
    // an org move would wait on lifecycle and cap flocks it already
    // holds), leaves one result missing at the bound below. The
    // threads are detached and the receives are bounded, because a
    // scoped join would turn that failure back into a hung suite.
    fn spawn_org(
        fixture: Arc<Fixture>,
        sender: std::sync::mpsc::Sender<std::result::Result<Value, String>>,
    ) {
        std::thread::spawn(move || {
            let _ = sender.send(
                move_root(&fixture, &fixture.manager(), "liaison", false)
                    .map_err(|error| error.to_string()),
            );
        });
    }
    fn spawn_set(
        fixture: Arc<Fixture>,
        sender: std::sync::mpsc::Sender<std::result::Result<Value, String>>,
    ) {
        std::thread::spawn(move || {
            let _ = sender.send(
                fixture
                    .manager()
                    .coordinator_set_in("successor", &fixture.root.join("teams-state"))
                    .map_err(|error| error.to_string()),
            );
        });
    }
    fn held(fixture: &Fixture, name: &str) -> bool {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(registry(fixture).join(name))
            .unwrap();
        FileExt::try_lock_exclusive(&file).is_err()
    }
    let template = template();
    for org_first in [true, false] {
        let fixture = Arc::new(Fixture::new());
        for name in ["coord", "lane", "liaison", "successor", "unmanaged"] {
            put(&fixture, &template, name);
        }
        for name in ["lane", "liaison", "successor"] {
            managed(&fixture, name, "coord");
        }
        let manager = fixture.manager();
        designate(&fixture, &manager, "coord");
        let holder = manager.lock_exact("lane").unwrap();
        let (org_sender, org_receiver) = std::sync::mpsc::channel();
        let mut org_sender = Some(org_sender);
        let (set_sender, set_receiver) = std::sync::mpsc::channel();
        let mut set_sender = Some(set_sender);
        if org_first {
            spawn_org(Arc::clone(&fixture), org_sender.take().unwrap());
        } else {
            spawn_set(Arc::clone(&fixture), set_sender.take().unwrap());
        }
        // The first writer is inside its lock set, waiting for lane
        // with binding and designation already taken.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let report = crate::lock_wait::contention(&registry(&fixture), "lane");
            if report["waiters"]
                .as_array()
                .is_some_and(|list| !list.is_empty())
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "org_first {org_first}: the first writer never waited for lane: {report}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            held(&fixture, ".chat_binding.lock"),
            "org_first {org_first}: binding was not held first"
        );
        assert!(
            held(&fixture, ".coordinator.lock"),
            "org_first {org_first}: designation was not held before the lifecycle locks"
        );
        if org_first {
            spawn_set(Arc::clone(&fixture), set_sender.take().unwrap());
        } else {
            spawn_org(Arc::clone(&fixture), org_sender.take().unwrap());
        }
        // Neither can finish while lane is held out here: the first
        // waits for lane, and the second holds nothing at all.
        assert!(org_receiver
            .recv_timeout(Duration::from_millis(200))
            .is_err());
        assert!(set_receiver
            .recv_timeout(Duration::from_millis(200))
            .is_err());
        drop(holder);
        let org = org_receiver
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| {
                panic!("org_first {org_first}: the org move did not finish inside 30s")
            })
            .unwrap_or_else(|error| panic!("org_first {org_first}: org move refused: {error}"));
        let set = set_receiver
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| {
                panic!("org_first {org_first}: the coordinator set did not finish inside 30s")
            })
            .unwrap_or_else(|error| panic!("org_first {org_first}: set refused: {error}"));
        assert_eq!(org["read_back"]["ok"], true, "org_first {org_first}: {org}");
        if org_first {
            // The move kept coord's team and pinned the unmanaged
            // lane, and the set that followed read that designation:
            // it rewired liaison's one proved report, coord, and
            // cleared successor's own edge rather than close a cycle
            // through it.
            assert_eq!(parents(&org, "after")["coord"].as_deref(), Some("liaison"));
            assert_eq!(set["direct_reports"]["previous"], "liaison", "{set}");
            assert_eq!(set["direct_reports"]["rewired"], json!(["coord"]), "{set}");
            assert_eq!(
                set["direct_reports"]["coordinator_edge_cleared"], true,
                "{set}"
            );
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("successor")
            );
            assert_eq!(
                document(&fixture, "coord")["managed_by"]["agent"],
                "successor"
            );
            assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "coord");
            assert_eq!(
                document(&fixture, "unmanaged")["managed_by"]["agent"],
                "coord"
            );
            assert!(document(&fixture, "successor").get("managed_by").is_none());
            assert!(document(&fixture, "liaison").get("managed_by").is_none());
        } else {
            // The set rewired coord's proved reports first, and the
            // move that followed re-planned on the tree it left: the
            // implicit coord and unmanaged lane pinned under
            // successor, and successor itself now under liaison.
            assert_eq!(set["direct_reports"]["previous"], "coord", "{set}");
            assert_eq!(
                set["direct_reports"]["rewired"],
                json!(["lane", "liaison"]),
                "{set}"
            );
            assert_eq!(
                set["direct_reports"]["coordinator_edge_cleared"], false,
                "{set}"
            );
            assert_eq!(
                manager.designated_coordinator().unwrap().as_deref(),
                Some("liaison")
            );
            let after = parents(&org, "after");
            assert_eq!(after["liaison"], None, "{org}");
            assert_eq!(after["successor"].as_deref(), Some("liaison"), "{org}");
            for name in ["coord", "lane", "unmanaged"] {
                assert_eq!(after[name].as_deref(), Some("successor"), "{name}: {org}");
                assert_eq!(
                    document(&fixture, name)["managed_by"]["agent"],
                    "successor",
                    "{name}"
                );
            }
            assert_eq!(
                document(&fixture, "successor")["managed_by"]["agent"],
                "liaison"
            );
            assert!(document(&fixture, "liaison").get("managed_by").is_none());
        }
    }
}

#[test]
fn org_cap_warnings_carry_the_fitted_split_and_the_wider_tree() {
    // The cap's own warnings on the one path the cap branch could
    // not reach (#3129, #3135): a refusal, the warning at six, and
    // an over-cap root each print the fitted split, and a manager
    // whose tree is materially wider than its counted span is named
    // with the uncounted lanes and the repair commands.
    let template = template();

    let fixture = Fixture::new();
    for name in ["coord", "dest", "one", "two", "lane", "unmanaged"] {
        put(&fixture, &template, name);
    }
    for (name, manager_name) in [
        ("dest", "coord"),
        ("one", "dest"),
        ("two", "dest"),
        ("lane", "coord"),
    ] {
        managed(&fixture, name, manager_name);
    }
    fs::write(
        registry(&fixture).join("settings.json"),
        "{\"direct_report_cap\": 2}",
    )
    .unwrap();
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let refused = move_under(&fixture, &manager, "lane", "dest", false).unwrap_err();
    let text = refused.to_string();
    assert!(text.contains("--takes-reports one,two"), "{text}");
    assert!(text.contains("set-effort LANE ultra"), "{text}");
    let done = move_root(&fixture, &manager, "dest", false).unwrap();
    let warnings = done["warnings"].to_string();
    assert!(warnings.contains("over direct_report_cap 2"), "{warnings}");
    assert!(warnings.contains("--takes-reports coord,one"), "{warnings}");
    assert!(warnings.contains("set-effort LANE ultra"), "{warnings}");

    let fixture = Fixture::new();
    for name in ["coord", "dest", "lane", "r-a", "r-b", "r-c", "r-d", "r-e"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "dest", "coord");
    managed(&fixture, "lane", "coord");
    for name in ["r-a", "r-b", "r-c", "r-d", "r-e"] {
        managed(&fixture, name, "dest");
    }
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let done = move_under(&fixture, &manager, "lane", "dest", false).unwrap();
    let warnings = done["warnings"].to_string();
    assert!(
        warnings.contains("now has 6 effective direct reports"),
        "{warnings}"
    );
    assert!(warnings.contains("--takes-reports lane,r-a"), "{warnings}");

    // Pins make most implicit reports counted, but an under move
    // leaves the root's unowned and stranded lanes where they were.
    let fixture = Fixture::new();
    for name in ["coord", "dest", "lane", "free-a", "free-b", "stranded"] {
        put(&fixture, &template, name);
    }
    managed(&fixture, "dest", "coord");
    managed(&fixture, "lane", "coord");
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    edit(&fixture, "stranded", |d| {
        d["managed_by"] = json!({"agent": "coord", "registry": registry_text,
            "token": "coord-earlier", "proof": "assigned"});
    });
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    for dry in [true, false] {
        let done = move_under(&fixture, &manager, "lane", "dest", dry).unwrap();
        let warnings = done["warnings"].to_string();
        assert!(
            warnings.contains("4 live tree children"),
            "dry {dry}: {warnings}"
        );
        assert!(
            warnings.contains("3 lanes hang there"),
            "dry {dry}: {warnings}"
        );
        assert!(
            warnings.contains("free-a, free-b, stranded"),
            "dry {dry}: {warnings}"
        );
        assert!(
            warnings.contains("coordinator repair-reports"),
            "dry {dry}: {warnings}"
        );
        assert!(
            warnings.contains("coordinator repair-reports --apply"),
            "dry {dry}: {warnings}"
        );
    }
}
