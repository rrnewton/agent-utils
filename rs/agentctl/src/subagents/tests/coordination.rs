//! Manager roles, parking, markers, and the writers that refuse them.

use super::*;
use crate::sender_header::Sender;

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
        "manager_role",
        "parked",
        "unowned",
        "finished",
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

/// An assigned edge alone creates no authority, so a fixture that means a
/// real manager grants the role too.
fn grant_manager(fixture: &Fixture, manager: &str) {
    if !directory(fixture, manager).join("agent.json").exists() {
        return;
    }
    let registry_text = fs::canonicalize(registry(fixture))
        .unwrap()
        .display()
        .to_string();
    edit(fixture, manager, |document| {
        if document.get("manager_role").is_none() {
            document["manager_role"] = json!({
                "schema": "agentctl-manager-role/v1", "state": "granted",
                "grant_id": "0123456789abcdef0123456789abcdef",
                "root": {"name": "coord", "registry": registry_text, "token": "coord-generation"},
                "changed_at": 1.0,
                "proof": {"kind": "designated-coordinator", "agent": "coord", "token": "coord-generation"},
                "charter_attempt": 1,
            });
        }
    });
}

fn managed(fixture: &Fixture, name: &str, manager: &str) {
    grant_manager(fixture, manager);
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
        &OrgMoveRequest::Root(root.to_owned()),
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
        &OrgMoveRequest::Under {
            agent: agent.to_owned(),
            parent: parent.to_owned(),
        },
        dry,
        &fixture.root.join("teams-state"),
    )
}

/// One archived generation as the stale route judges it: the
/// directory pinned, the record decoded from it, and its exact
/// bytes, all through the route's own private read.
fn judged_archive(directory: &Path, name: &str) -> (PinnedAgentDirectory, AgentRecord, Vec<u8>) {
    crate::subagents::revive::read_record_at(directory, name).unwrap()
}

fn raw_managed(fixture: &Fixture, name: &str, manager: &str) {
    let value = edge(fixture, manager);
    edit(fixture, name, |document| document["managed_by"] = value);
}
fn setup(names: &[&str]) -> (Fixture, Value) {
    let fixture = Fixture::new();
    let template = template();
    for name in names {
        put(&fixture, &template, name);
    }
    (fixture, template)
}
fn owner() -> std::result::Result<(String, String), String> {
    Ok(("owner".to_owned(), "x".to_owned()))
}
fn sender() -> Sender {
    Sender::Other("human@test".to_owned())
}

#[test]
fn grant_queues_one_charter_and_a_repeat_sends_nothing() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "lead");
    let first = manager
        .manager_grant(
            "lead",
            Some("Own the parser span."),
            None,
            &sender(),
            owner(),
        )
        .unwrap();
    assert_eq!(first["granted"], true);
    assert_eq!(
        document(&fixture, "lead")["manager_role"]["state"],
        "granted"
    );
    assert!(document(&fixture, "lead")["manager_role"]["brief_sha256"].is_string());
    // The charter on disk says what it is, so it never counts as work.
    let queue = directory(&fixture, "lead").join("queue");
    let kinds: Vec<Value> = ["inbox", "inbox.v2"]
        .iter()
        .flat_map(|lane| {
            fs::read_dir(queue.join(lane))
                .into_iter()
                .flatten()
                .flatten()
        })
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| agent::read_private_json(&entry.path()).ok())
        .map(|item| item["send_kind"].clone())
        .collect();
    assert_eq!(kinds, vec![json!("charter")], "{kinds:?}");
    let tree = manager.tree().unwrap();
    assert!(tree.to_string().contains("granted"), "{tree}");
    let again = manager
        .manager_grant(
            "lead",
            Some("Own the parser span."),
            None,
            &sender(),
            owner(),
        )
        .unwrap();
    assert_eq!(again["granted"], false);
    assert_eq!(again["charter_message_id"], first["charter_message_id"]);
    assert!(
        again["message"].is_null(),
        "a pending charter isn't sent again: {again}"
    );
    let list = manager.manager_list().unwrap();
    assert!(list["managers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "lead" && r["current"] == true));
}

#[test]
fn grant_refusals_name_the_state() {
    let (fixture, _) = setup(&["coord", "lead"]);
    let manager = fixture.manager();
    assert!(manager
        .manager_grant("lead", None, None, &sender(), owner())
        .unwrap_err()
        .to_string()
        .contains("no designated"));
    designate(&fixture, &manager, "coord");
    assert!(manager
        .manager_grant("coord", None, None, &sender(), owner())
        .is_err());
    assert!(manager
        .manager_grant(
            "lead",
            None,
            None,
            &sender(),
            Err("not a console".to_owned())
        )
        .unwrap_err()
        .to_string()
        .contains("owner console"));
    edit(&fixture, "lead", |d| {
        d["finished"] = json!({
        "schema": "agentctl-finished/v1", "kind": "done", "since": 1.0, "verdict": "DONE: x"})
    });
    let error = manager
        .manager_grant("lead", None, None, &sender(), owner())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("finished") && error.contains("park"),
        "{error}"
    );
}

#[test]
fn revoke_keeps_the_state_and_reports_roll_up() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "lead");
    let result = manager.manager_revoke("lead", owner()).unwrap();
    assert_eq!(result["state"], "revoked");
    assert_eq!(result["reports_rolled_up"], json!(["worker"]));
    assert_eq!(
        document(&fixture, "lead")["manager_role"]["state"],
        "revoked"
    );
    assert_eq!(manager.children_count("lead"), 0);
    assert!(
        manager.manager_decline().is_err(),
        "decline needs a proved caller"
    );
}

#[test]
fn park_and_unpark_round_trip_with_the_remembered_edge() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "lead");
    let dry = manager
        .park(&["worker".to_owned()], "finished", 2.0, owner(), true)
        .unwrap();
    assert_eq!(dry["dry_run"], true);
    assert!(document(&fixture, "worker").get("parked").is_none());
    manager
        .park(&["worker".to_owned()], "finished", 2.0, owner(), false)
        .unwrap();
    assert!(document(&fixture, "worker").get("managed_by").is_none());
    assert_eq!(manager.children_count("lead"), 0);
    let back = manager
        .unpark(&["worker".to_owned()], owner(), false)
        .unwrap();
    assert_eq!(back["unparked"][0]["outcome"], "remembered-edge");
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "lead");
}

#[test]
fn park_refusals_and_repark() {
    let (fixture, _) = setup(&["coord", "lead", "worker", "stopped"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "lead");
    edit(&fixture, "stopped", |d| d["lifecycle"] = json!("stopped"));
    for (names, reason, days) in [
        (vec!["coord".to_owned()], "x", 1.0),
        (vec!["lead".to_owned()], "x", 1.0), // live reports
        (vec!["stopped".to_owned()], "x", 1.0),
        (vec!["worker".to_owned()], "x", 8.0),
        (vec!["worker".to_owned()], "", 1.0),
        (vec!["worker".to_owned(), "worker".to_owned()], "x", 1.0),
    ] {
        assert!(
            manager.park(&names, reason, days, owner(), false).is_err(),
            "{names:?} {days}"
        );
    }
    manager
        .park(&["worker".to_owned()], "finished", 1.0, owner(), false)
        .unwrap();
    let first = document(&fixture, "worker")["parked"].clone();
    manager
        .park(&["worker".to_owned()], "looked again", 3.0, owner(), false)
        .unwrap();
    let second = document(&fixture, "worker")["parked"].clone();
    assert_eq!(second["previous_managed_by"], first["previous_managed_by"]);
    assert!(second["review_at"].as_f64().unwrap() > first["review_at"].as_f64().unwrap());
    // A parked subject refuses tree writers by name.
    let error = manager
        .manage("worker", ManageAction::By("lead".to_owned()))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("parked") && error.contains("unpark"),
        "{error}"
    );
}

#[test]
fn unpark_falls_back_when_the_remembered_manager_is_gone_from_the_role() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "lead");
    manager
        .park(&["worker".to_owned()], "finished", 1.0, owner(), false)
        .unwrap();
    manager.manager_revoke("lead", owner()).unwrap();
    let back = manager
        .unpark(&["worker".to_owned()], owner(), false)
        .unwrap();
    assert_eq!(back["unparked"][0]["outcome"], "coordinator");
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
}

#[test]
fn manage_refuses_nominal_managers_and_the_marker_follows_counting() {
    let (fixture, _) = setup(&["coord", "slice", "worker", "free", "stale"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let error = manager
        .manage("worker", ManageAction::By("slice".to_owned()))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("manager grant") && error.contains("park"),
        "{error}"
    );
    raw_managed(&fixture, "worker", "slice");
    manager.manage("worker", ManageAction::Clear).unwrap();
    assert!(
        document(&fixture, "worker").get("unowned").is_some(),
        "unclassified still counted"
    );
    manager.manage("free", ManageAction::Clear).unwrap();
    assert!(
        document(&fixture, "free").get("unowned").is_none(),
        "a no-op claims nothing"
    );
    edit(&fixture, "stale", |d| {
        d["managed_by"] = json!({"agent": "gone",
        "registry": fs::canonicalize(registry(&fixture)).unwrap().display().to_string(),
        "token": "gone-1", "proof": "assigned"})
    });
    manager.manage("stale", ManageAction::Clear).unwrap();
    assert!(
        document(&fixture, "stale").get("unowned").is_none(),
        "a repair stamps nothing"
    );
    grant_manager(&fixture, "slice");
    manager
        .manage("worker", ManageAction::By("slice".to_owned()))
        .unwrap();
    assert!(
        document(&fixture, "worker").get("unowned").is_none(),
        "an authorized edge clears it"
    );
}

#[test]
fn delegate_grants_an_ungranted_target_in_the_same_command() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "coord");
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take the span.").unwrap();
    let dry = manager
        .delegate(
            "lead",
            &["worker".to_owned()],
            "Take the span.",
            &brief,
            &sender(),
            true,
        )
        .unwrap();
    assert_eq!(dry["manager_grant"]["created"], true);
    assert!(
        document(&fixture, "lead").get("manager_role").is_none(),
        "dry run writes nothing"
    );
    let result = manager
        .delegate(
            "lead",
            &["worker".to_owned()],
            "Take the span.",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(result["manager_grant"]["created"], true);
    assert_eq!(
        document(&fixture, "lead")["manager_role"]["state"],
        "granted"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "lead");
}

#[test]
fn org_root_preserves_the_span_and_claims_no_free_lane() {
    let (fixture, _) = setup(&["coord", "next", "worker", "free", "nominal", "slice"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "coord");
    raw_managed(&fixture, "nominal", "slice");
    let result = move_root(&fixture, &manager, "next", false).unwrap();
    assert_eq!(
        document(&fixture, "coord")["manager_role"]["proof"]["kind"],
        "previous-coordinator"
    );
    assert!(
        document(&fixture, "free").get("managed_by").is_none(),
        "free lanes aren't claimed"
    );
    assert_eq!(result["after"]["parents"]["worker"], json!("coord"));
    assert_eq!(result["after"]["parents"]["free"], json!("next"));
}

#[test]
fn org_under_refuses_a_nominal_parent_and_pins_a_roll_up() {
    let (fixture, _) = setup(&["coord", "lead", "slice", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "slice");
    assert!(move_under(&fixture, &manager, "worker", "slice", true).is_err());
    // Moving the nominal slice under a real manager would move the
    // worker's roll-up with it, so the worker is pinned honestly.
    let result = move_under(&fixture, &manager, "slice", "lead", false).unwrap();
    assert_eq!(result["after"]["parents"]["worker"], json!("coord"));
    assert!(
        result["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["agent"] == "worker" && w["reason"] == "unclassified"),
        "{result}"
    );
}

#[test]
fn the_audit_is_partial_beside_damage_and_names_remedies() {
    let (fixture, _) = setup(&["coord", "slice", "worker", "stale", "broken"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "slice");
    let gone = edge(&fixture, "gone");
    edit(&fixture, "stale", |d| d["managed_by"] = gone);
    fs::write(directory(&fixture, "broken").join("agent.json"), "{no").unwrap();
    let audit = manager.org_audit().unwrap();
    assert_eq!(audit["partial"], true);
    assert_eq!(audit["unclassified_managers"][0]["manager"], "slice");
    // The org snapshot refuses the broken record, so the row
    // withholds both commands it used to print over the damage.
    let row = &audit["unclassified_managers"][0];
    assert!(row["park_command"].is_null(), "{row}");
    assert!(row["grant_command"].is_null(), "{row}");
    let remedy = row["remedy"].as_str().unwrap();
    assert!(
        remedy.contains("broken") && !remedy.contains("--reason"),
        "{remedy}"
    );
    // Clearing a stale edge reads the narrower direct snapshot,
    // which tolerates damage elsewhere, so that remedy stands —
    // and it really runs.
    let stale = audit["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["kind"] == "stale-edge" && f["agent"] == "stale")
        .unwrap_or_else(|| panic!("no stale finding: {audit}"));
    assert!(
        stale["remedy"].as_str().unwrap().contains("--clear"),
        "{stale}"
    );
    manager.manage("stale", ManageAction::Clear).unwrap();
    assert!(document(&fixture, "stale").get("managed_by").is_none());
    let text = render_org_audit(&audit);
    assert!(
        text.contains("Unclassified") && text.contains("Remedy:"),
        "{text}"
    );
}

#[test]
fn a_departure_rehomes_reports_and_a_revived_token_is_exact() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    managed(&fixture, "worker", "lead");
    let token = document(&fixture, "lead")["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let preparation = manager
        .prepare_departure("lead", &token, unix_seconds(), None, None, &[])
        .unwrap();
    assert!(preparation.nonce.is_some());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    // The tree document itself carries both facts, so a reader of
    // `tree --json` sees the departing lead and a counting lane
    // without re-deriving anything.
    let tree = manager.tree().unwrap().to_string();
    assert!(tree.contains("\"departing\":true"), "{tree}");
    assert!(tree.contains("\"counting\":true"), "{tree}");
    // A successor answering to the old token only as a former token
    // doesn't depart for ever.
    edit(&fixture, "lead", |d| {
        d["former_tokens"] = json!([token]);
        d["token"] = json!("lead-new-generation");
    });
    assert!(!manager
        .tree()
        .unwrap()
        .to_string()
        .contains("\"departing\":true"));
}

#[test]
fn malformed_coordination_fields_read_as_absent() {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "lead");
    edit(&fixture, "lead", |d| {
        d["manager_role"] = json!({"schema": "agentctl-manager-role/v9"})
    });
    edit(&fixture, "worker", |d| {
        d["parked"] = json!({"schema": "agentctl-parked/v1",
        "parked_at": 1.0, "review_at": 99999999.0, "reason": "x",
        "parked_by": {"kind": "owner-console", "user": "o"}})
    });
    let audit = manager.org_audit().unwrap();
    assert!(
        audit["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["kind"] == "malformed-field")
            .count()
            >= 2,
        "{audit}"
    );
    assert_eq!(manager.children_count("lead"), 0);
}

// --- The review's core blockers, through the real callers ---------

fn called_from(pids: &[u64]) -> Option<Option<agent_queue::identity::Ancestry>> {
    let mut links = vec![agent_queue::identity::Ancestor {
        pid: 999_999,
        starttime_ticks: 999_999,
    }];
    links.extend(pids.iter().map(|pid| agent_queue::identity::Ancestor {
        pid: *pid,
        starttime_ticks: *pid,
    }));
    Some(Some(agent_queue::identity::Ancestry {
        boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
        links,
    }))
}

/// A manager whose proved caller is `name`, by the pinned harness of
/// that lane standing among this process's ancestors. Standing tests
/// need this rather than the owner, because the whole question is
/// what one lane may do to another.
fn caller<'a>(fixture: &'a Fixture, name: &str, pid: u64) -> ManagedAgents<'a, Fake> {
    edit(fixture, name, |d| {
        d["harness_identity"] = json!(Fake::harness(pid))
    });
    let mut manager = fixture.manager();
    manager.caller_ancestry = called_from(&[pid]);
    manager
}

fn not_a_console() -> std::result::Result<(String, String), String> {
    Err("not a console".to_owned())
}

fn cap_is(fixture: &Fixture, cap: usize) {
    fs::write(
        registry(fixture).join("settings.json"),
        format!("{{\"direct_report_cap\": {cap}}}"),
    )
    .unwrap();
}

fn role_state(fixture: &Fixture, name: &str, state: &str) {
    edit(fixture, name, |d| {
        d["manager_role"] = json!({
            "schema": "agentctl-manager-role/v1", "state": state,
            "changed_at": 1.0,
            "proof": if state == "declined" {
                json!({"kind": "self", "agent": name, "token": format!("{name}-generation")})
            } else {
                json!({"kind": "owner-console", "user": "owner"})
            },
        })
    });
}

/// A creation edge, which is the only authority a helper's creator
/// holds and exactly as much of it as it holds.
fn created(fixture: &Fixture, name: &str, creator: &str) {
    let mut value = edge(fixture, creator);
    value["proof"] = json!("harness-ancestry");
    edit(fixture, name, |d| {
        d["created_by"] = value.clone();
        d["managed_by"] = value;
    });
}

/// A park on the coordinator's list, overdue or not, remembering
/// `remembered` where one stands.
fn park_field(fixture: &Fixture, name: &str, remembered: Option<&str>, overdue: bool) {
    let now = unix_seconds();
    let edge = remembered.map(|manager| edge(fixture, manager));
    edit(fixture, name, |d| {
        d.as_object_mut().unwrap().remove("managed_by");
        d["parked"] = json!({
            "schema": "agentctl-parked/v1",
            "parked_at": now - 3600.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished; awaiting retirement",
            "review_at": if overdue { now - 60.0 } else { now + 3600.0 },
            "previous_managed_by": edge,
        });
    });
}

fn headless() -> HeadlessStart {
    HeadlessStart {
        harness: "claude".to_owned(),
        arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
        launch: false,
        record_edges: true,
        ..HeadlessStart::default()
    }
}

/// One queue document in `lane`, written the way a producer writes
/// it, so the stamp's scan reads a real queue rather than a mock.
fn queue_doc(fixture: &Fixture, agent: &str, lane: &str, id: &str, mut doc: Value) {
    use std::os::unix::fs::PermissionsExt as _;
    let lane_directory = directory(fixture, agent).join("queue").join(lane);
    fs::create_dir_all(&lane_directory).unwrap();
    fs::set_permissions(
        directory(fixture, agent).join("queue"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::set_permissions(&lane_directory, fs::Permissions::from_mode(0o700)).unwrap();
    doc["id"] = json!(id);
    doc["text"] = json!("a prompt");
    agent::atomic_json(&lane_directory.join(format!("{id}.json")), &doc).unwrap();
}

fn set_queue_mtime(path: &Path, seconds: f64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs_f64(seconds))
        .unwrap();
}

/// One unreadable queue document in `lane`, dated by its file time
/// explicitly: a file written after a test captures its clock only
/// looks recent by accident.
fn broken_queue_doc(fixture: &Fixture, agent: &str, lane: &str, id: &str, at: f64) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let lane_directory = directory(fixture, agent).join("queue").join(lane);
    fs::create_dir_all(&lane_directory).unwrap();
    for directory in [
        directory(fixture, agent).join("queue"),
        lane_directory.clone(),
    ] {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = lane_directory.join(format!("{id}.json"));
    fs::write(&path, "{no").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    set_queue_mtime(&path, at);
    path
}

/// One queue lane that won't list, because a file stands where its
/// directory should. The queue root itself stays private, as a real
/// producer leaves it: the delivery lock rightly errors on a loose
/// queue directory rather than judging a span from one, and that
/// error isn't the unknown-document scene this stands in for.
fn unlistable_queue_lane(fixture: &Fixture, agent: &str, lane: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let queue = directory(fixture, agent).join("queue");
    fs::create_dir_all(&queue).unwrap();
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).unwrap();
    let path = queue.join(lane);
    fs::write(&path, "not a lane").unwrap();
    path
}

/// A pending rename journal reserving `name`, through the writer a
/// real rename uses.
fn rename_journal(manager: &ManagedAgents<'_, Fake>, name: &str) {
    let record = manager.read_record(name).unwrap();
    manager
        .write_rename_journal(&RenameJournal {
            token: record.token.clone(),
            old: record.name.clone(),
            new: format!("{name}-renamed"),
            adapter: record.adapter.clone(),
            pane_id: record.pane_id.clone().unwrap(),
            tab_id: record.tab_id.clone().unwrap(),
            terminal_id: record.terminal_id.clone(),
            workspace_id: record.workspace_id.clone(),
            journal_id: new_journal_id().unwrap(),
            started_at: unix_seconds(),
            keep_alias_until: None,
            bindings_action: None,
            binding_bridges: Vec::new(),
            bindings_unchecked: Vec::new(),
            binding_scope: false,
            binding_targets: None,
        })
        .unwrap();
}

#[test]
fn standing_answers_for_proved_callers_not_only_the_owner() {
    // The designated coordinator grants anyone, with no owner
    // console to fall back on.
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    let manager = caller(&fixture, "coord", 77);
    let granted = manager
        .manager_grant("lead", None, None, &sender(), not_a_console())
        .unwrap();
    assert_eq!(granted["granted"], true, "{granted}");
    assert_eq!(
        document(&fixture, "lead")["manager_role"]["proof"]["kind"],
        "designated-coordinator"
    );

    // A granted manager delegates further down its own subtree and
    // can't reach across the tree, for a grant or for the source a
    // delegate would hand its reports from.
    let (fixture, _) = setup(&["coord", "lead", "sub", "outsider", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "sub", "lead");
    raw_managed(&fixture, "outsider", "coord");
    raw_managed(&fixture, "worker", "coord");
    let manager = caller(&fixture, "lead", 77);
    let error = manager
        .manager_grant("outsider", None, None, &sender(), not_a_console())
        .unwrap_err()
        .to_string();
    assert!(error.contains("subtree"), "{error}");
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.").unwrap();
    let error = manager
        .delegate(
            "sub",
            &["worker".to_owned()],
            "Take it.",
            &brief,
            &sender(),
            true,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("subtree") || error.contains("standing"),
        "a dry run predicts the source refusal: {error}"
    );
    let granted = manager
        .manager_grant("sub", None, None, &sender(), not_a_console())
        .unwrap();
    assert_eq!(granted["granted"], true, "{granted}");
    assert_eq!(
        document(&fixture, "sub")["manager_role"]["proof"]["agent"],
        "lead"
    );

    // A creation-only manager grants nobody, its own helper included.
    let (fixture, _) = setup(&["coord", "creator", "helper"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "creator", "coord");
    created(&fixture, "helper", "creator");
    let manager = caller(&fixture, "creator", 77);
    let error = manager
        .manager_grant("helper", None, None, &sender(), not_a_console())
        .unwrap_err()
        .to_string();
    assert!(error.contains("no current manager grant"), "{error}");
    assert!(document(&fixture, "helper").get("manager_role").is_none());
}

#[test]
fn a_delegate_needs_standing_only_when_it_creates_the_grant() {
    let (fixture, _) = setup(&["coord", "plain", "worker", "target", "lead"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "worker", "coord");
    grant_manager(&fixture, "lead");
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take the span.").unwrap();
    let manager = caller(&fixture, "plain", 77);
    // The target needs the grant, so this delegate is creating
    // authority and a plain lane may not.
    let error = manager
        .delegate(
            "target",
            &["worker".to_owned()],
            "Take the span.",
            &brief,
            &sender(),
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("no current manager grant"), "{error}");
    assert!(document(&fixture, "target").get("manager_role").is_none());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    // The same caller moving the same lane to a manager who already
    // holds a grant creates nothing, so today's caller model stands.
    let moved = manager
        .delegate(
            "lead",
            &["worker".to_owned()],
            "Take the span.",
            &brief,
            &sender(),
            false,
        )
        .unwrap();
    assert_eq!(moved["moving"], json!(["worker"]), "{moved}");
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "lead");
}

#[test]
fn breaking_a_cycle_cant_push_another_manager_over_the_cap() {
    // Granted a-mgr and b-mgr manage each other, so the tree cuts
    // a-mgr to the root and b-mgr sits at the cap with its lane.
    // Clearing or delegating b-mgr makes a-mgr's authorized edge
    // real, and b-mgr gains a-mgr without ever being the
    // destination a narrower check would have judged.
    let (fixture, _) = setup(&["coord", "a-mgr", "b-mgr", "lane"]);
    designate(&fixture, &fixture.manager(), "coord");
    grant_manager(&fixture, "a-mgr");
    grant_manager(&fixture, "b-mgr");
    raw_managed(&fixture, "a-mgr", "b-mgr");
    raw_managed(&fixture, "b-mgr", "a-mgr");
    raw_managed(&fixture, "lane", "b-mgr");
    cap_is(&fixture, 1);
    let manager = fixture.manager();
    let error = manager
        .manage("b-mgr", ManageAction::Clear)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("b-mgr") && error.contains("direct_report_cap 1"),
        "{error}"
    );
    assert_eq!(document(&fixture, "b-mgr")["managed_by"]["agent"], "a-mgr");
    let brief = fixture.root.join("brief.md");
    fs::write(&brief, "Take it.").unwrap();
    let error = manager
        .delegate(
            "coord",
            &["b-mgr".to_owned()],
            "Take it.",
            &brief,
            &sender(),
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("b-mgr"), "{error}");
    assert_eq!(document(&fixture, "b-mgr")["managed_by"]["agent"], "a-mgr");
    // An org move of b-mgr can't pin its way out either. Moving
    // b-mgr makes a-mgr's authorized edge to it real, so a pin back
    // to the coordinator would destroy an edge the simulated tree
    // uses; the planner refuses rather than growing b-mgr or
    // rewriting a-mgr, exactly as the three-member cycle in the org
    // tests does.
    let before: Vec<_> = ["coord", "a-mgr", "b-mgr", "lane"]
        .iter()
        .map(|name| record_bytes(&fixture, name))
        .collect();
    let error = move_under(&fixture, &manager, "b-mgr", "coord", true)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "org move refused: no honest pin can make a-mgr report as planned, because a \
             pin never touches a parked lane or an edge the tree already uses"
        ) && error.contains("nothing was changed"),
        "{error}"
    );
    for (name, bytes) in ["coord", "a-mgr", "b-mgr", "lane"].iter().zip(&before) {
        assert_eq!(&record_bytes(&fixture, name), bytes, "{name} moved");
    }
    // Moving the cut node itself, which is what the audit's remedy
    // names, answers for the whole tree instead: the cycle comes
    // with it whole, no span grows, and only the asked edge is a
    // write.
    let plan = move_under(&fixture, &manager, "a-mgr", "coord", true).unwrap();
    assert_eq!(plan["after"]["parents"]["a-mgr"], json!("coord"), "{plan}");
    assert_eq!(plan["after"]["parents"]["b-mgr"], json!("a-mgr"), "{plan}");
    assert_eq!(plan["after"]["parents"]["lane"], json!("b-mgr"), "{plan}");
    let writes = plan["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 1, "one edge was asked for: {plan}");
    assert_eq!(writes[0]["kind"], "subject", "{plan}");
    assert_eq!(writes[0]["agent"], "a-mgr", "{plan}");
    assert_eq!(writes[0]["reason"], "requested-move", "{plan}");
}

#[test]
fn split_guidance_names_only_lanes_a_writer_would_accept() {
    // Every counted report is an overdue park, so no subset can
    // move and the guidance mustn't claim one fits.
    let (fixture, _) = setup(&["coord", "parked-a", "parked-b"]);
    designate(&fixture, &fixture.manager(), "coord");
    park_field(&fixture, "parked-a", Some("coord"), true);
    park_field(&fixture, "parked-b", Some("coord"), true);
    cap_is(&fixture, 2);
    let manager = fixture.manager();
    let error = manager
        .start_headless("new-lane", &fixture.root, headless())
        .unwrap_err()
        .to_string();
    assert!(error.contains("overdue parked"), "{error}");
    assert!(error.contains("no counted report can move yet"), "{error}");
    assert!(!error.contains("subset that fits"), "{error}");
    assert!(!error.contains("--takes-reports parked"), "{error}");
    assert!(!error.contains("delegate --to SUB parked"), "{error}");

    // A creation-only manager full of helpers gets a delegate and
    // the grant that would make a split start possible, never a
    // `--managed-by` start the cap check would refuse, and parking
    // names who may actually do it.
    let (fixture, _) = setup(&["coord", "creator", "helper-a", "helper-b"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "creator", "coord");
    created(&fixture, "helper-a", "creator");
    created(&fixture, "helper-b", "creator");
    cap_is(&fixture, 2);
    let manager = caller(&fixture, "creator", 77);
    let error = manager
        .start_headless("helper-c", &fixture.root, headless())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("delegate --to SUB helper-a helper-b"),
        "{error}"
    );
    assert!(!error.contains("--managed-by creator"), "{error}");
    assert!(error.contains("manager grant creator"), "{error}");
    assert!(
        error.contains("have the coordinator or the owner park"),
        "{error}"
    );

    // Journalled reports carry the conditional remedy every
    // journal refusal carries, worded for the list. Guidance
    // never asks the loser judgement, so it can't say whether
    // either journal is a superseded copy; saying only that
    // completion rejudges the carried record would leave the
    // operator waiting for a completion such a copy never has.
    // Two lanes, because the singular wording can't prove the
    // sentence survives a list of names.
    let (fixture, _) = setup(&["coord", "lane-a", "lane-b"]);
    designate(&fixture, &fixture.manager(), "coord");
    for name in ["lane-a", "lane-b"] {
        managed(&fixture, name, "coord");
        replace_journal(&fixture, name, "exited");
    }
    cap_is(&fixture, 2);
    let error = fixture
        .manager()
        .start_headless("new-lane", &fixture.root, headless())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "lane-a, lane-b carry a pending revive, rename, or restart journal and \
             can't move or park until completion rejudges the carried record; for \
             each such journal, if it's a superseded switch or replace copy no \
             operation can finish, a Rust revive, restart, or switch rerun of its \
             own lane retires it into `.restarts/custody/retired/` and reports it"
        ),
        "{error}"
    );
    assert!(error.contains("no counted report can move yet"), "{error}");
}

#[test]
fn a_declined_coordinator_holds_its_span_and_stays_declined_after() {
    let (fixture, _) = setup(&["lead", "next", "worker", "other"]);
    let manager = fixture.manager();
    role_state(&fixture, "lead", "declined");
    raw_managed(&fixture, "worker", "lead");
    designate(&fixture, &manager, "lead");
    // Designation wins over the decline, so the span is a real one
    // and the ordinary writers accept the root. Nesting also holds
    // the two free lanes the tree hung there.
    assert_eq!(manager.counted_direct_reports("lead"), ["worker"]);
    assert_eq!(manager.children_count("lead"), 3);
    manager
        .manage("other", ManageAction::By("lead".to_owned()))
        .unwrap();
    let tree = manager.tree().unwrap().to_string();
    assert!(!tree.contains("unclassified"), "{tree}");
    // The state stayed on the record, so the org root move finds a
    // declined previous coordinator and makes it no preservation
    // grant; its reports roll up to the new root.
    let result = move_root(&fixture, &manager, "next", false).unwrap();
    assert_eq!(
        document(&fixture, "lead")["manager_role"]["state"],
        "declined"
    );
    assert_eq!(
        result["after"]["parents"]["worker"],
        json!("next"),
        "{result}"
    );
    assert_eq!(
        result["after"]["parents"]["other"],
        json!("next"),
        "{result}"
    );
}

#[test]
fn a_stamp_reads_a_real_queue_and_moves_every_report_it_may() {
    use crate::subagents::coordination::write_departure;
    let (fixture, _) = setup(&["coord", "lead", "worker", "parked", "journalled"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "lead");
    park_field(&fixture, "parked", Some("lead"), false);
    raw_managed(&fixture, "journalled", "lead");
    let manager = fixture.manager();
    rename_journal(&manager, "journalled");
    let journalled_before = fs::read(directory(&fixture, "journalled").join("agent.json")).unwrap();
    // Work that isn't waiting any more, in every shape the queue
    // crate sets aside, beside notices that never were
    // work. A document nobody can read has its
    // own test now, since it refuses the stamp.
    let now = unix_seconds();
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "expired",
        json!({
        "send_kind": "ordinary", "not_after": ((now - 3600.0) * 1000.0) as u64}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "invalid-deadline",
        json!({
        "send_kind": "brief", "not_after": "soon"}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "tombstoned",
        json!({"send_kind": "ordinary"}),
    );
    queue_doc(
        &fixture,
        "lead",
        "cancel",
        "tombstoned",
        json!({
        "reason": "superseded", "cancelled_at": now}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "cancelled-copy",
        json!({
        "send_kind": "goal", "delivery_state": "cancelled"}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "digest",
        json!({"send_kind": "watcher-notice"}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "charter",
        json!({"send_kind": "charter"}),
    );
    let token = manager.read_record("lead").unwrap().token;
    let verdict = Finished::verdict(false, now, None, None, "DONE: shipped");
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some(&token), now)
        .unwrap();
    let FinishedTransaction::Stamped {
        reports,
        warnings,
        unreadable_queue,
        ..
    } = outcome
    else {
        panic!("expired and cancelled work kept a lane unstamped: {outcome:?}")
    };
    assert!(unreadable_queue.is_empty(), "{unreadable_queue:?}");
    assert!(manager.read_record("lead").unwrap().finished().is_some());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    // The parked lane stays parked, with its memory settled to the
    // destination rather than left pointing at a finished manager.
    assert!(document(&fixture, "parked").get("managed_by").is_none());
    assert_eq!(
        document(&fixture, "parked")["parked"]["previous_managed_by"]["agent"],
        "coord"
    );
    assert!(reports.iter().any(|r| r.name == "parked"), "{reports:?}");
    // The journal reserves the name and still owes its operation,
    // so completion is what rejudges that edge.
    assert_eq!(
        fs::read(directory(&fixture, "journalled").join("agent.json")).unwrap(),
        journalled_before
    );
    assert!(
        warnings.iter().any(|w| w.contains("journalled")),
        "{warnings:?}"
    );

    // Work still waiting cancels the next verdict, and a lane with
    // no observed token can't be stamped at all.
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "worker", "lead");
    let manager = fixture.manager();
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "live-work",
        json!({
        "send_kind": "ordinary", "not_after": ((now + 3600.0) * 1000.0) as u64}),
    );
    let token = manager.read_record("lead").unwrap().token;
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some(&token), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["live-work".to_owned()]),
        "{outcome:?}"
    );
    assert!(manager.read_record("lead").unwrap().finished().is_none());
    // An unreadable lane directory names itself beside the items.
    let inflight = directory(&fixture, "lead").join("queue/inflight");
    fs::write(&inflight, "not a directory").unwrap();
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some(&token), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { unreadable_queue, .. }
            if unreadable_queue.iter().any(|path| path.contains("inflight"))),
        "{outcome:?}"
    );
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, None, now)
        .unwrap();
    assert!(matches!(outcome, FinishedTransaction::Changed { .. }));

    // A departing lane and a journalled one own their records, so
    // neither takes a stamp and neither loses one it carries.
    fs::remove_file(directory(&fixture, "lead").join("queue/inbox.v2/live-work.json")).unwrap();
    fs::remove_file(&inflight).unwrap();
    let mut record = manager.read_record("lead").unwrap();
    record.set_finished(Some(&verdict));
    manager.save(&record).unwrap();
    write_departure(&registry(&fixture), "lead", &token).unwrap();
    let outcome = manager
        .stamp_finished_and_rehome("lead", &Finished::dead(now), 0, Some(&token), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::Changed { reason, .. }
            if reason.contains("departing")),
        "{outcome:?}"
    );
    assert!(!manager.clear_finished_stamp("lead", Some(&token)).unwrap());
    assert!(manager.read_record("lead").unwrap().finished().is_some());
    let (fixture, _) = setup(&["coord", "lead"]);
    designate(&fixture, &fixture.manager(), "coord");
    let manager = fixture.manager();
    rename_journal(&manager, "lead");
    let token = manager.read_record("lead").unwrap().token;
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some(&token), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::Changed { reason, .. }
            if reason.contains("journal")),
        "{outcome:?}"
    );
}

#[test]
fn stopping_a_manager_through_the_real_route_rehomes_its_span() {
    let fixture = Fixture::new();
    fixture.start(None);
    let template = template();
    for name in ["coord", "lane", "parked", "journalled"] {
        put(&fixture, &template, name);
    }
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    // The started worker is the manager, granted, reporting to the
    // coordinator, with a normal report, a parked one remembering
    // it, and one a rename journal pins.
    let worker_token = manager.read_record("worker").unwrap().token;
    grant_manager(&fixture, "worker");
    raw_managed(&fixture, "worker", "coord");
    let to_worker = json!({
        "agent": "worker",
        "registry": fs::canonicalize(registry(&fixture)).unwrap().display().to_string(),
        "token": worker_token, "proof": "assigned",
    });
    for name in ["lane", "journalled"] {
        let value = to_worker.clone();
        edit(&fixture, name, |d| d["managed_by"] = value);
    }
    let now = unix_seconds();
    edit(&fixture, "parked", |d| {
        d["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": now - 60.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": now + 3600.0,
            "previous_managed_by": to_worker,
        })
    });
    rename_journal(&manager, "journalled");
    let journalled_before = fs::read(directory(&fixture, "journalled").join("agent.json")).unwrap();

    let stopped = manager.stop("worker").unwrap();
    assert_eq!(stopped["pane_closed"], true, "{stopped}");
    assert!(
        !directory(&fixture, "worker").exists(),
        "the record archived"
    );
    assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "coord");
    assert_eq!(
        document(&fixture, "parked")["parked"]["previous_managed_by"]["agent"],
        "coord"
    );
    assert_eq!(
        fs::read(directory(&fixture, "journalled").join("agent.json")).unwrap(),
        journalled_before,
        "a journalled record moved"
    );
    assert!(
        crate::subagents::coordination::read_departures(&registry(&fixture))
            .markers
            .is_empty(),
        "a settled stop left its marker standing"
    );
    assert!(
        stopped.to_string().contains("journalled"),
        "the stop names what it couldn't rewrite: {stopped}"
    );
}

#[test]
fn a_marker_waits_for_the_rewrites_it_would_otherwise_split() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fixture, _) = setup(&["coord", "lead", "a-lane", "z-lane"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "a-lane", "lead");
    raw_managed(&fixture, "z-lane", "lead");
    let manager = fixture.manager();
    let token = manager.read_record("lead").unwrap().token;
    // A report directory nobody can write is the part-way failure a
    // marker-first order would turn into two transactions.
    fs::set_permissions(
        directory(&fixture, "z-lane"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let error = manager
        .prepare_departure("lead", &token, unix_seconds(), None, None, &[])
        .unwrap_err()
        .to_string();
    fs::set_permissions(
        directory(&fixture, "z-lane"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert!(error.contains("a-lane already moved"), "{error}");
    assert!(error.contains("no departure marker stands"), "{error}");
    assert!(
        crate::subagents::coordination::read_departures(&registry(&fixture))
            .markers
            .is_empty()
    );
    assert_eq!(document(&fixture, "a-lane")["managed_by"]["agent"], "coord");
    assert_eq!(document(&fixture, "z-lane")["managed_by"]["agent"], "lead");
    let prepared = manager
        .prepare_departure("lead", &token, unix_seconds(), None, None, &[])
        .unwrap();
    assert!(prepared.nonce.is_some());
    assert_eq!(document(&fixture, "z-lane")["managed_by"]["agent"], "coord");
}

#[test]
fn an_archived_repeat_reads_its_own_edge_and_leaves_the_successor() {
    let (fixture, template) = setup(&["coord", "lieutenant", "lane", "old-lane", "parked"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lieutenant", "coord");
    grant_manager(&fixture, "lieutenant");
    // The archived lead reported to the lieutenant and carried a
    // former token besides its current one. A same-name successor
    // is live under the coordinator, and no tree node may stand for
    // both of them.
    let archive = registry(&fixture).join("archive/lead-old");
    fs::create_dir_all(&archive).unwrap();
    for directory in [registry(&fixture).join("archive"), archive.clone()] {
        fs::set_permissions(
            &directory,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
    }
    let mut old = template.clone();
    old["name"] = json!("lead");
    old["token"] = json!("lead-old-generation");
    agent::atomic_json(&archive.join("agent.json"), &old).unwrap();
    let mut doc = agent::read_private_json(&archive.join("agent.json")).unwrap();
    doc["managed_by"] = edge(&fixture, "lieutenant");
    doc["former_tokens"] = json!(["lead-first-generation"]);
    agent::atomic_json(&archive.join("agent.json"), &doc).unwrap();
    put(&fixture, &template, "lead");
    edit(&fixture, "lead", |d| {
        d["token"] = json!("lead-new-generation")
    });
    raw_managed(&fixture, "lead", "coord");
    let registry_text = fs::canonicalize(registry(&fixture))
        .unwrap()
        .display()
        .to_string();
    for (name, token) in [
        ("lane", "lead-old-generation"),
        ("old-lane", "lead-first-generation"),
    ] {
        let value = json!({"agent": "lead", "registry": registry_text,
                           "token": token, "proof": "assigned"});
        edit(&fixture, name, |d| d["managed_by"] = value);
    }
    let now = unix_seconds();
    edit(&fixture, "parked", |d| {
        d["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": now - 60.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": now + 3600.0,
            "previous_managed_by": {"agent": "lead", "registry": registry_text,
                "token": "lead-old-generation", "proof": "assigned"},
        })
    });
    let successor_before = document(&fixture, "lead");

    let manager = fixture.manager();
    let (pinned, record, bytes) = judged_archive(&archive, "lead");
    let prepared = manager
        .prepare_archived_departure(&pinned, &record, &bytes, now)
        .unwrap();
    assert!(prepared.nonce.is_none(), "an archived lane takes no marker");
    // The lieutenant, not the coordinator: falling straight to the
    // root is what the archived edge exists to prevent.
    for name in ["lane", "old-lane"] {
        assert_eq!(
            document(&fixture, name)["managed_by"]["agent"],
            "lieutenant",
            "{name}"
        );
    }
    assert_eq!(
        document(&fixture, "parked")["parked"]["previous_managed_by"]["agent"],
        "lieutenant"
    );
    assert_eq!(document(&fixture, "lead"), successor_before);

    // A foreign archived edge resolves nowhere here, so the
    // eligible coordinator is the destination rather than a guess.
    let (fixture, template) = setup(&["coord", "lane"]);
    designate(&fixture, &fixture.manager(), "coord");
    let archive = registry(&fixture).join("archive/lead-old");
    fs::create_dir_all(&archive).unwrap();
    for directory in [registry(&fixture).join("archive"), archive.clone()] {
        fs::set_permissions(
            &directory,
            <fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
    }
    let mut old = template.clone();
    old["name"] = json!("lead");
    old["token"] = json!("lead-old-generation");
    agent::atomic_json(&archive.join("agent.json"), &old).unwrap();
    let mut doc = agent::read_private_json(&archive.join("agent.json")).unwrap();
    doc["managed_by"] = json!({"agent": "elsewhere", "registry": "/another/registry",
                               "token": "elsewhere-token", "proof": "assigned"});
    agent::atomic_json(&archive.join("agent.json"), &doc).unwrap();
    let value = json!({"agent": "lead",
                       "registry": fs::canonicalize(registry(&fixture)).unwrap().display().to_string(),
                       "token": "lead-old-generation", "proof": "assigned"});
    edit(&fixture, "lane", |d| d["managed_by"] = value);
    let (pinned, record, bytes) = judged_archive(&archive, "lead");
    fixture
        .manager()
        .prepare_archived_departure(&pinned, &record, &bytes, now)
        .unwrap();
    assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "coord");
}

#[test]
fn the_audit_names_its_cases_and_the_chat_tree_claims_nothing_it_refused() {
    use crate::subagents::coordination::write_departure;
    let (fixture, _) = setup(&[
        "coord",
        "selfy",
        "lead",
        "twin",
        "worker",
        "free",
        "departing-lane",
        "stranded",
    ]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "selfy", "selfy");
    // Two records answer to the token worker's edge names.
    edit(&fixture, "twin", |d| {
        d["former_tokens"] = json!(["lead-generation"])
    });
    raw_managed(&fixture, "worker", "lead");
    raw_managed(&fixture, "stranded", "departing-lane");
    let manager = fixture.manager();
    write_departure(
        &registry(&fixture),
        "departing-lane",
        &manager.read_record("departing-lane").unwrap().token,
    )
    .unwrap();
    let audit = manager.org_audit().unwrap();
    let kinds: Vec<(&str, &str)> = audit["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["kind"].as_str().unwrap(),
                f["agent"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert!(kinds.contains(&("self-edge", "selfy")), "{kinds:?}");
    assert!(!kinds.contains(&("stale-edge", "selfy")), "{kinds:?}");
    assert!(
        kinds.iter().any(|(k, _)| *k == "ambiguous-token"),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&("report-under-departing", "stranded")),
        "{kinds:?}"
    );
    // Free-floating means no edge at all, so the lane carrying a
    // self-edge isn't buried in that list too.
    assert!(kinds.contains(&("free-floating", "free")), "{kinds:?}");
    assert!(!kinds.contains(&("free-floating", "selfy")), "{kinds:?}");
    assert_eq!(audit["partial"], true);

    // A valid marker beside a malformed one claims nothing, and the
    // path that rides into chat can't open markdown or a new line.
    let bad = registry(&fixture).join("departures/bad\n*name*.json");
    fs::write(&bad, "{no").unwrap();
    let view = crate::subagents::registry_tree_view(&registry(&fixture));
    let error = view.departure_error.clone().unwrap();
    assert!(!error.contains('\n'), "{error}");
    assert!(error.contains("\\*name\\*"), "{error}");
    for agent in &view.agents {
        assert!(agent.managed_by.is_none(), "{}", agent.name);
        assert_eq!(agent.control, "unknown", "{}", agent.name);
        assert!(!agent.departing && !agent.counting, "{}", agent.name);
        assert!(agent.recorded_parent.is_none(), "{}", agent.name);
    }
    assert!(view.parents.is_empty());
}

#[test]
fn a_carried_edge_keeps_an_eligible_manager_and_otherwise_takes_the_marker() {
    // A creator still holds exactly the helper it created.
    let (fixture, _) = setup(&["coord", "creator", "helper"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "creator", "coord");
    created(&fixture, "helper", "creator");
    let manager = fixture.manager();
    let carried = manager
        .rejudged_revive_carrier(&manager.read_record("helper").unwrap())
        .unwrap();
    assert_eq!(
        carried
            .edge(crate::subagents::control::MANAGED_BY)
            .unwrap()
            .agent,
        "creator"
    );
    assert!(carried.unowned().is_none());

    for state in ["stopped-manager", "parked-manager", "nominal"] {
        let (fixture, _) = setup(&["coord", "lead", "worker"]);
        designate(&fixture, &fixture.manager(), "coord");
        raw_managed(&fixture, "worker", "lead");
        match state {
            "stopped-manager" => {
                grant_manager(&fixture, "lead");
                // The manager the edge names no longer answers.
                fs::remove_dir_all(directory(&fixture, "lead")).unwrap();
            }
            "parked-manager" => {
                grant_manager(&fixture, "lead");
                park_field(&fixture, "lead", Some("coord"), false);
            }
            _ => {}
        }
        let manager = fixture.manager();
        let planned = manager.planned_revive_edge(&manager.read_record("worker").unwrap());
        assert_eq!(planned["outcome"], "unowned", "{state}: {planned}");
        let carried = manager
            .rejudged_revive_carrier(&manager.read_record("worker").unwrap())
            .unwrap();
        assert!(
            carried
                .edge(crate::subagents::control::MANAGED_BY)
                .is_none(),
            "{state}"
        );
        assert!(carried.unowned().is_some(), "{state}: no marker");
    }
}

#[test]
fn the_evicted_transaction_settles_by_proof_and_always_pins() {
    let former: Vec<String> = (0..32).map(|i| format!("former-{i}")).collect();
    let evicted_edge = |fixture: &Fixture, proof: &str| {
        json!({"agent": "lead",
               "registry": fs::canonicalize(registry(fixture)).unwrap().display().to_string(),
               "token": "former-0", "proof": proof})
    };
    // A granted manager's reports take an assigned edge to the
    // pre-revive token, while provenance, a foreign edge, and a
    // journal's bytes don't move at all.
    let (fixture, _) = setup(&["coord", "lead", "lane", "parked", "foreign", "journalled"]);
    designate(&fixture, &fixture.manager(), "coord");
    grant_manager(&fixture, "lead");
    edit(&fixture, "lead", |d| d["former_tokens"] = json!(former));
    let value = evicted_edge(&fixture, "harness-ancestry");
    edit(&fixture, "lane", |d| {
        d["created_by"] = value.clone();
        d["managed_by"] = value;
    });
    let now = unix_seconds();
    let value = evicted_edge(&fixture, "assigned");
    edit(&fixture, "parked", |d| {
        d["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": now - 60.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": now + 3600.0,
            "previous_managed_by": value,
        })
    });
    edit(&fixture, "foreign", |d| {
        d["managed_by"] = json!({"agent": "lead", "registry": "/another/registry",
                                 "token": "former-0", "proof": "assigned"})
    });
    let value = evicted_edge(&fixture, "assigned");
    edit(&fixture, "journalled", |d| d["managed_by"] = value);
    let manager = fixture.manager();
    rename_journal(&manager, "journalled");
    let journalled_before = document(&fixture, "journalled");
    let pins = manager
        .revive_evicted_token_transaction("lead", None)
        .unwrap()
        .expect("pins stand when a token evicts");
    assert_eq!(pins.record_token, "lead-generation");
    assert_eq!(
        document(&fixture, "lane")["managed_by"]["token"],
        "lead-generation"
    );
    assert_eq!(
        document(&fixture, "lane")["managed_by"]["proof"],
        "assigned"
    );
    assert_eq!(
        document(&fixture, "lane")["created_by"]["token"],
        "former-0",
        "provenance moved"
    );
    assert_eq!(
        document(&fixture, "parked")["parked"]["previous_managed_by"]["token"],
        "lead-generation"
    );
    assert_eq!(
        document(&fixture, "foreign")["managed_by"]["token"],
        "former-0"
    );
    assert_eq!(document(&fixture, "journalled"), journalled_before);

    // A creation-only manager's helper loses the proof the bound
    // took, so it takes the marker and a parked memory simply ends.
    let (fixture, _) = setup(&["coord", "lead", "lane", "parked"]);
    designate(&fixture, &fixture.manager(), "coord");
    edit(&fixture, "lead", |d| d["former_tokens"] = json!(former));
    let value = evicted_edge(&fixture, "harness-ancestry");
    edit(&fixture, "lane", |d| {
        d["created_by"] = value.clone();
        d["managed_by"] = value;
    });
    let value = evicted_edge(&fixture, "assigned");
    edit(&fixture, "parked", |d| {
        d["parked"] = json!({
            "schema": "agentctl-parked/v1", "parked_at": now - 60.0,
            "parked_by": {"kind": "owner-console", "user": "owner"},
            "reason": "finished", "review_at": now + 3600.0,
            "previous_managed_by": value,
        })
    });
    fixture
        .manager()
        .revive_evicted_token_transaction("lead", None)
        .unwrap();
    assert!(document(&fixture, "lane").get("managed_by").is_none());
    assert!(document(&fixture, "lane").get("unowned").is_some());
    assert!(document(&fixture, "parked")["parked"]
        .get("previous_managed_by")
        .is_none_or(Value::is_null));

    // Nothing to evict still pins what the transaction judged, so a
    // successor in the gap can't be revived on its predecessor.
    let (fixture, _) = setup(&["coord", "lead"]);
    designate(&fixture, &fixture.manager(), "coord");
    let pins = fixture
        .manager()
        .revive_evicted_token_transaction("lead", None)
        .unwrap()
        .expect("pins stand when nothing evicts");
    assert_eq!(pins.record_token, "lead-generation");
    assert!(pins.former_tokens.is_empty());
}

/// One `.restarts/` journal, in the shape a restart route writes it.
fn restart_journal(fixture: &Fixture, file_token: &str, document: Value) {
    let directory = registry(fixture).join(".restarts");
    agent::create_private_directory(&directory, "restart journal directory", true, true).unwrap();
    agent::atomic_json(&directory.join(format!("{file_token}.json")), &document).unwrap();
}

/// A replace that crashed after the old harness exited: the switch
/// object and the replace object stand, the old generation is
/// `token`, and the lane hasn't taken its new name yet.
fn replace_journal(fixture: &Fixture, name: &str, phase: &str) {
    restart_journal(
        fixture,
        &format!("{name}-generation"),
        json!({
            "schema": "agentctl-restart/v1", "name": name,
            "token": format!("{name}-generation"), "session": "session-1",
            "session_transcript": null, "started_at": unix_seconds() - 60.0,
            "harness_switch": {"from_harness": "claude", "harness": "muse",
                "arguments": [], "brief": null, "old_record": {}},
            "replace": {"new_name": format!("{name}-next"), "profile": null,
                "cwd": null, "model": null, "purpose": "the span",
                "managed_by": null, "takes_reports": false},
            "phase": phase,
        }),
    );
}

fn ordinary_restart(fixture: &Fixture, name: &str, token: &str, phase: &str) {
    restart_journal(
        fixture,
        token,
        json!({
            "schema": "agentctl-restart/v1", "name": name, "old_token": token,
            "session": "session-1", "started_at": unix_seconds() - 60.0,
            "phase": phase,
        }),
    );
}

fn record_bytes(fixture: &Fixture, name: &str) -> Vec<u8> {
    fs::read(directory(fixture, name).join("agent.json")).unwrap()
}

/// The canonical launch-only v2 shape of one flat record.
fn nested_archive_record(flat: &Value) -> Value {
    let mut argv = vec![flat["harness"].clone()];
    argv.extend(flat["arguments"].as_array().unwrap().iter().cloned());
    json!({
        "schema": "agentctl-session/v2",
        "name": flat["name"], "token": flat["token"],
        "created_at": flat["created_at"], "lifecycle": flat["lifecycle"],
        "launch": {
            "schema": "agentctl-launch/v1", "harness": flat["harness"],
            "cwd": flat["cwd"], "adapter": flat["adapter"], "mode": flat["mode"],
            "backend": flat["backend"], "model": flat["model"],
            "resume": flat["resume"], "profile": null, "argv": argv,
            "environment_names": [], "runtime_home": flat["runtime_home"],
            "runtime_ownership": "owned", "executable": null,
        },
        "workspace_id": flat["workspace_id"], "tab_id": flat["tab_id"],
        "pane_id": flat["pane_id"], "session_agent": flat["session_agent"],
        "session_value": flat["session_value"],
        "startup_warning": flat["startup_warning"],
        "effective_reasoning_effort": flat["effective_reasoning_effort"],
        "error": flat["error"], "goal": flat["goal"],
        "goal_delivery": flat["goal_delivery"],
        "goal_session_id": flat["goal_session_id"],
        "goal_command": flat["goal_command"],
        "goal_messages": flat["goal_messages"],
        "goal_message_id": flat["goal_message_id"], "paused": flat["paused"],
        "pane_reported_by_agentctl": flat["pane_reported_by_agentctl"],
        "custom_process_identity": flat["custom_process_identity"],
        "foreign_shell_identity": flat["foreign_shell_identity"],
        "runner_identity": null, "extensions": {},
    })
}

#[test]
fn an_unsafe_archive_never_drives_a_repeat_or_blocks_one() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fixture, template) = setup(&["coord", "lieutenant", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lieutenant", "coord");
    grant_manager(&fixture, "lieutenant");
    raw_managed(&fixture, "worker", "lead");
    let archive = registry(&fixture).join("archive");
    let archived = |directory: &str, document: &Value| {
        let directory = archive.join(directory);
        agent::create_private_directory(&directory, "archived agent", true, true).unwrap();
        agent::atomic_json(&directory.join("agent.json"), document).unwrap();
        directory
    };
    let mut lead = template.clone();
    lead["name"] = json!("lead");
    lead["token"] = json!("lead-generation");
    lead["lifecycle"] = json!("stopped");
    lead["managed_by"] = edge(&fixture, "lieutenant");
    let judged = archived("lead-old", &lead);
    // The same name and token again, once loose and once behind a
    // symlink. A tolerant shared scan would keep all three, which
    // is the unsafe copies naming a session or a span just as
    // surely as moving one themselves would be.
    let loose = archived("lead-loose", &lead);
    fs::set_permissions(loose.join("agent.json"), fs::Permissions::from_mode(0o644)).unwrap();
    let outside = fixture.root.join("outside.json");
    agent::atomic_json(&outside, &lead).unwrap();
    let linked = archive.join("lead-linked");
    agent::create_private_directory(&linked, "archived agent", true, true).unwrap();
    std::os::unix::fs::symlink(&outside, linked.join("agent.json")).unwrap();
    std::os::unix::fs::symlink(archive.join("lead-old"), archive.join("lead-directory")).unwrap();
    // A private nested archive still decodes beside the flat one,
    // and a loose nested copy of it doesn't.
    let mut nested = template.clone();
    nested["name"] = json!("nested");
    nested["token"] = json!("nested-generation");
    nested["lifecycle"] = json!("stopped");
    let nested = nested_archive_record(&nested);
    archived("nested-old", &nested);
    let loose_nested = archived("nested-loose", &nested);
    fs::set_permissions(
        loose_nested.join("agent.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();

    let manager = fixture.manager();
    let mut names: Vec<String> = manager
        .archived_records()
        .iter()
        .map(|record| record.name.clone())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["lead", "nested"],
        "the shared scan kept an unsafe archive"
    );
    // A second archive with the same name and token, private and
    // perfectly readable, pointing at the coordinator instead.
    // Preparation doesn't scan for it, so it can't make the repeat
    // ambiguous, and the worker follows the judged record's own
    // edge to the lieutenant rather than the copy's.
    let mut copy = lead.clone();
    copy["managed_by"] = edge(&fixture, "coord");
    archived("lead-copy", &copy);
    let (pinned, record, bytes) = judged_archive(&judged, "lead");
    let prepared = manager
        .prepare_archived_departure(&pinned, &record, &bytes, unix_seconds())
        .unwrap();
    assert_eq!(prepared.reports.len(), 1, "{prepared:?}");
    assert_eq!(
        document(&fixture, "worker")["managed_by"]["agent"],
        "lieutenant"
    );

    // An archive the stale route named for the digest it judged
    // answers only while the pinned directory still holds the
    // exact judged bytes. The judgement below is the one from
    // before the rewrite, so its digest still matches the
    // directory's name; only re-reading that directory and
    // comparing bytes can refuse, and the refusal moves nothing.
    let (fixture, template) = setup(&["coord", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "worker", "lead");
    let mut lead = template;
    lead["name"] = json!("lead");
    lead["token"] = json!("lead-generation");
    lead["lifecycle"] = json!("stopped");
    lead["managed_by"] = edge(&fixture, "coord");
    let staging = fixture.root.join("staging.json");
    agent::atomic_json(&staging, &lead).unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&staging).unwrap()));
    let stale = registry(&fixture)
        .join("archive")
        .join(format!("lead-stale-{digest}"));
    agent::create_private_directory(&stale, "archived agent", true, true).unwrap();
    fs::copy(&staging, stale.join("agent.json")).unwrap();
    let manager = fixture.manager();
    let (pinned, record, bytes) = judged_archive(&stale, "lead");
    manager
        .prepare_archived_departure(&pinned, &record, &bytes, unix_seconds())
        .unwrap();
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    raw_managed(&fixture, "worker", "lead");
    let worker_before = fs::read(directory(&fixture, "worker").join("agent.json")).unwrap();
    lead["purpose"] = json!("rewritten after the route judged it");
    agent::atomic_json(&stale.join("agent.json"), &lead).unwrap();
    let error = manager
        .prepare_archived_departure(&pinned, &record, &bytes, unix_seconds())
        .unwrap_err()
        .to_string();
    assert!(error.contains("exact bytes and digest"), "{error}");
    assert!(error.contains("nothing was changed"), "{error}");
    assert_eq!(
        fs::read(directory(&fixture, "worker").join("agent.json")).unwrap(),
        worker_before,
        "a refused repeat rewrote the worker anyway"
    );
}

fn stamp_fixture() -> Fixture {
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "lead");
    fixture
}

#[test]
fn work_delivered_after_the_verdict_cancels_the_stamp() {
    // The pass saw a verdict beside a deliverable backlog, and the
    // headless wrapper started that work during the pass, under
    // the delivery lock alone. The item the classification saw
    // pending therefore stands in `processed/` in the wrapper's
    // shape when the transaction runs: a claim, a harness input,
    // and `started_at` beside `confirmed_at`.
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let now = unix_seconds();
    let turn_end = now - 600.0;
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "real-work",
        json!({"send_kind": "ordinary"}),
    );
    let queue = directory(&fixture, "lead").join("queue");
    fs::remove_file(queue.join("inbox.v2/real-work.json")).unwrap();
    queue_doc(
        &fixture,
        "lead",
        "processed",
        "real-work",
        json!({
            "send_kind": "ordinary", "delivery_state": "processed",
            "inflight_at": now - 120.0, "harness_input_id": "input-1",
            "started_at": now - 119.0, "confirmed_at": now - 119.0,
            "mid_turn": false,
        }),
    );
    // Its file time is the one that write left, after the anchor,
    // so the anchored scan reads it rather than skipping history.
    set_queue_mtime(&queue.join("processed/real-work.json"), now - 119.0);
    let lead_before = record_bytes(&fixture, "lead");
    let worker_before = record_bytes(&fixture, "worker");
    let verdict = Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped");
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some("lead-generation"), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["real-work".to_owned()]),
        "{outcome:?}"
    );
    assert_eq!(
        record_bytes(&fixture, "lead"),
        lead_before,
        "a working lane took a stamp"
    );
    assert_eq!(
        record_bytes(&fixture, "worker"),
        worker_before,
        "its span moved anyway"
    );

    // An unmanaged interactive drain leaves the other shape: the
    // prompt typed behind the stamped turn, so the drain filed it
    // `queued` with a pane and a confirmation after the turn ended.
    // A screen-only verdict anchors on when it was first seen.
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    queue_doc(
        &fixture,
        "lead",
        "processed",
        "queued-work",
        json!({
            "send_kind": "brief", "delivery_state": "queued",
            "inflight_at": turn_end - 30.0, "confirmed_at": now - 60.0,
            "delivery_pane": "lead-pane",
        }),
    );
    let lead_before = record_bytes(&fixture, "lead");
    let verdict = Finished::verdict(false, turn_end, None, None, "DONE: shipped");
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some("lead-generation"), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["queued-work".to_owned()]),
        "{outcome:?}"
    );
    assert_eq!(record_bytes(&fixture, "lead"), lead_before);
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "lead");
}

#[test]
fn old_or_notice_only_deliveries_leave_a_verdict_standing() {
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let now = unix_seconds();
    let turn_end = now - 600.0;
    // The prompt that ran the stamped turn, a charter and a watcher
    // notice delivered after it, a failed filing a transcript proof
    // only reclassified just now, an input a wrapper restart
    // recovered from the transcript, and two processed documents
    // nobody can place. None of them is work the verdict never saw,
    // and the reclassified one matters most: judging it by its
    // confirmation would cancel this same verdict on every pass.
    for (id, document) in [
        (
            "the-turn-itself",
            json!({
                "send_kind": "ordinary", "delivery_state": "processed",
                "inflight_at": turn_end - 900.0, "started_at": turn_end - 899.0,
                "confirmed_at": turn_end - 899.0,
            }),
        ),
        (
            "at-the-anchor",
            json!({
                "send_kind": "ordinary", "delivery_state": "processed",
                "confirmed_at": turn_end, "delivery_pane": "lead-pane",
            }),
        ),
        (
            "digest",
            json!({
                "send_kind": "watcher-notice", "delivery_state": "processed",
                "started_at": now - 30.0, "confirmed_at": now - 30.0,
            }),
        ),
        (
            "charter",
            json!({
                "send_kind": "charter", "delivery_state": "queued",
                "confirmed_at": now - 30.0, "delivery_pane": "lead-pane",
            }),
        ),
        (
            "reclassified",
            json!({
                "send_kind": "ordinary", "delivery_state": "processed",
                "inflight_at": turn_end - 1200.0,
                "delivery_failed_at": turn_end - 1100.0,
                "reclassified_at": now - 30.0, "confirmed_at": now - 30.0,
                "delivery_proof": {"kind": "transcript"},
            }),
        ),
        (
            "recovered",
            json!({
                "send_kind": "goal", "delivery_state": "processed",
                "inflight_at": turn_end - 1200.0, "recovered": "transcript",
                "confirmed_at": now - 30.0,
            }),
        ),
        (
            "undated",
            json!({"send_kind": "ordinary", "delivery_state": "processed"}),
        ),
    ] {
        queue_doc(&fixture, "lead", "processed", id, document);
    }
    broken_queue_doc(&fixture, "lead", "processed", "broken", turn_end - 30.0);
    // File times as their writers left them: the turn itself long
    // before the anchor, the at-anchor filing inside the file-time
    // grace, and the digests and transcript-recovered filings
    // rewritten just now, whatever their claims say. The broken
    // and undated filings predate the turn too.
    for (id, at) in [
        ("the-turn-itself", turn_end - 899.0),
        ("at-the-anchor", turn_end),
        ("digest", now - 30.0),
        ("charter", now - 30.0),
        ("reclassified", now - 30.0),
        ("recovered", now - 30.0),
        ("undated", turn_end - 30.0),
    ] {
        set_queue_mtime(
            &directory(&fixture, "lead")
                .join("queue/processed")
                .join(format!("{id}.json")),
            at,
        );
    }

    let verdict = Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped");
    let outcome = manager
        .stamp_finished_and_rehome("lead", &verdict, 0, Some("lead-generation"), now)
        .unwrap();
    let FinishedTransaction::Stamped {
        unreadable_queue, ..
    } = outcome
    else {
        panic!("old work kept a lane unstamped: {outcome:?}")
    };
    assert!(manager.read_record("lead").unwrap().finished().is_some());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    // A broken or undated filing the scan had read would name
    // itself here, so an empty list is what proves the anchored
    // scan skipped the crossed history the turn rules out instead
    // of reading it under the locks — while the fresh rewrites
    // above were read and dated by their claims.
    assert!(
        unreadable_queue.is_empty(),
        "crossed history before the anchor was read anyway: {unreadable_queue:?}"
    );
}

#[test]
fn an_unreadable_queue_document_stops_the_stamp_it_could_cancel() {
    // Withdrawal treats a broken document alone as unknown and
    // withdraws nothing, which is right there. The stamp asks the
    // opposite question, so every case here drives the transaction
    // itself and checks the span didn't move. Whole seconds, so a
    // file time set exactly on a boundary reads back on it.
    let now = unix_seconds().floor();
    let turn_end = now - 600.0;
    let verdict = || Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped");
    let unjudged = |fixture: &Fixture, stamp: &Finished, named: &str| {
        let lead_before = record_bytes(fixture, "lead");
        let worker_before = record_bytes(fixture, "worker");
        let outcome = fixture
            .manager()
            .stamp_finished_and_rehome("lead", stamp, 0, Some("lead-generation"), now)
            .unwrap();
        let FinishedTransaction::Unjudged {
            reason,
            unreadable_queue,
        } = &outcome
        else {
            panic!("an unknown let a stamp land: {outcome:?}")
        };
        assert!(reason.contains(named), "{reason}");
        assert!(
            unreadable_queue.iter().any(|path| path.contains(named)),
            "{unreadable_queue:?}"
        );
        assert_eq!(record_bytes(fixture, "lead"), lead_before);
        assert_eq!(
            record_bytes(fixture, "worker"),
            worker_before,
            "the span moved on a queue nobody could read"
        );
    };

    // A verdict beside a broken document alone, in each phase.
    // Pending and inflight block at any age, so their files are
    // old on purpose; crossed phases are dated, so theirs changed
    // after the turn ended.
    for (lane, at) in [
        ("inbox", turn_end - 86_400.0),
        ("inbox.v2", turn_end - 86_400.0),
        ("inflight", turn_end - 86_400.0),
        ("processed", turn_end + 30.0),
        ("failed", turn_end + 30.0),
    ] {
        let fixture = stamp_fixture();
        broken_queue_doc(&fixture, "lead", lane, "broken", at);
        unjudged(&fixture, &verdict(), "broken.json");
    }
    // Readable but unplaceable, the two sources corrupt JSON
    // wouldn't prove: no delivery clock, and a filing that may
    // have been typed with no clock at all.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "processed",
        "undated",
        json!({"send_kind": "ordinary", "delivery_state": "processed"}),
    );
    set_queue_mtime(
        &directory(&fixture, "lead").join("queue/processed/undated.json"),
        turn_end + 30.0,
    );
    unjudged(&fixture, &verdict(), "undated.json");
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "clockless",
        json!({
            "send_kind": "brief", "possibly_submitted": true,
            "reached_target": "unproven",
        }),
    );
    set_queue_mtime(
        &directory(&fixture, "lead").join("queue/failed/clockless.json"),
        turn_end + 30.0,
    );
    unjudged(&fixture, &verdict(), "clockless.json");

    // The other side of the dating: queues keep crossed documents
    // indefinitely, so a corrupt filing older than the turn can't
    // strand the span. The anchored scan doesn't read the old one
    // at all, while the one written exactly at the turn's end sits
    // inside the file-time grace, so it's read and names itself
    // even though its date can't cancel anything.
    let fixture = stamp_fixture();
    broken_queue_doc(&fixture, "lead", "processed", "broken", turn_end - 30.0);
    broken_queue_doc(&fixture, "lead", "failed", "broken", turn_end);
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome("lead", &verdict(), 0, Some("lead-generation"), now)
        .unwrap();
    let FinishedTransaction::Stamped {
        unreadable_queue, ..
    } = outcome
    else {
        panic!("a stale corrupt filing stranded a verdict: {outcome:?}")
    };
    assert_eq!(unreadable_queue.len(), 1, "{unreadable_queue:?}");
    assert!(
        unreadable_queue[0].contains("failed"),
        "{unreadable_queue:?}"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");

    // A lane that won't list has no documents to date, so it
    // blocks on its own even where it's a file with an old time.
    let fixture = stamp_fixture();
    let lane = unlistable_queue_lane(&fixture, "lead", "inflight");
    set_queue_mtime(&lane, turn_end - 86_400.0);
    unjudged(&fixture, &verdict(), "inflight");

    // Proven work wins over a broken document: the proving
    // document shouldn't lose to the unknown one.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "live-work",
        json!({"send_kind": "brief", "queued_at": turn_end + 60.0}),
    );
    broken_queue_doc(&fixture, "lead", "processed", "broken", turn_end + 30.0);
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome("lead", &verdict(), 0, Some("lead-generation"), now)
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["live-work".to_owned()]),
        "{outcome:?}"
    );

    // A dead stamp answers the narrower question. Pending can't
    // touch one at any age and stale crossed documents predate the
    // pass that re-proved the harness gone, so the span moves; a
    // crossed document changed after the pass's clock doesn't.
    let fixture = stamp_fixture();
    broken_queue_doc(&fixture, "lead", "inbox", "broken", now + 30.0);
    broken_queue_doc(&fixture, "lead", "inflight", "broken", now - 30.0);
    broken_queue_doc(&fixture, "lead", "processed", "broken", now);
    broken_queue_doc(&fixture, "lead", "failed", "broken", now - 30.0);
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    let FinishedTransaction::Stamped {
        unreadable_queue, ..
    } = &outcome
    else {
        panic!("waiting or stale unknowns spared a gone lane: {outcome:?}")
    };
    // A dead stamp anchors on the pass's clock: the failed filing
    // written before it wasn't read, while waiting and claimed
    // documents are read whole at any age and the processed one
    // sits inside the grace, so those three name themselves.
    assert_eq!(unreadable_queue.len(), 3, "{unreadable_queue:?}");
    assert!(
        unreadable_queue.iter().all(|path| !path.contains("failed")),
        "{unreadable_queue:?}"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    for lane in ["inflight", "processed", "failed"] {
        let fixture = stamp_fixture();
        broken_queue_doc(&fixture, "lead", lane, "broken", now + 30.0);
        unjudged(&fixture, &Finished::dead(now - 3600.0), "broken.json");
    }
    // A pending lane that won't list can't touch a dead stamp
    // either, where a crossed one can.
    let fixture = stamp_fixture();
    let _ = unlistable_queue_lane(&fixture, "lead", "inbox");
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Stamped { .. }),
        "{outcome:?}"
    );
}

#[test]
fn a_dead_stamp_moves_the_span_unless_work_landed_during_the_pass() {
    // Waiting work, held input, and a delivery this pass already
    // re-proved the harness gone after: a dead lane runs none of
    // it, and its reports still need to move.
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let now = unix_seconds();
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "waiting",
        json!({"send_kind": "ordinary"}),
    );
    queue_doc(
        &fixture,
        "lead",
        "processed",
        "before-the-pass",
        json!({
            "send_kind": "ordinary", "delivery_state": "processed",
            "started_at": now - 60.0, "confirmed_at": now - 60.0,
        }),
    );
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            3,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Stamped { .. }),
        "{outcome:?}"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");

    // Real work taken after the pass's own clock is the one case
    // that cancels one, because a harness that accepted it either
    // came back or was never gone.
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    queue_doc(
        &fixture,
        "lead",
        "processed",
        "during-the-pass",
        json!({
            "send_kind": "ordinary", "delivery_state": "processed",
            "inflight_at": now + 5.0, "started_at": now + 6.0,
            "confirmed_at": now + 6.0, "mid_turn": false,
        }),
    );
    let lead_before = record_bytes(&fixture, "lead");
    let worker_before = record_bytes(&fixture, "worker");
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["during-the-pass".to_owned()]),
        "{outcome:?}"
    );
    assert_eq!(record_bytes(&fixture, "lead"), lead_before);
    assert_eq!(record_bytes(&fixture, "worker"), worker_before);
}

#[test]
fn a_replace_that_crashed_after_the_exit_keeps_its_span() {
    // The harness is gone and the journal stands at `exited`, which
    // is exactly what a watcher reads as a dead lane. The replaced
    // lane isn't dead-stamped, its report isn't rehomed out from
    // under it, and neither name the journal reserves takes an org
    // decision until the replace is rerun.
    let fixture = stamp_fixture();
    replace_journal(&fixture, "lead", "exited");
    let manager = fixture.manager();
    let names = manager.pending_journal_names().unwrap();
    assert!(
        names.contains("lead") && names.contains("lead-next"),
        "{names:?}"
    );
    let lead_before = record_bytes(&fixture, "lead");
    let worker_before = record_bytes(&fixture, "worker");
    let now = unix_seconds();
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::Changed { reason, .. }
            if reason.contains("restart journal")),
        "{outcome:?}"
    );
    assert_eq!(record_bytes(&fixture, "lead"), lead_before);
    assert_eq!(record_bytes(&fixture, "worker"), worker_before);
    for error in [
        manager
            .manager_grant("worker", None, None, &sender(), owner())
            .unwrap_err()
            .to_string(),
        manager
            .park(&["worker".to_owned()], "finished", 1.0, owner(), false)
            .unwrap_err()
            .to_string(),
        manager
            .manager_revoke("lead", owner())
            .unwrap_err()
            .to_string(),
    ] {
        assert!(error.contains("journal"), "{error}");
        // Org never asks the loser judgement, so its refusal has
        // to carry the conditional remedy: "finish it first" alone
        // names the one operation a superseded copy can't finish.
        assert!(
            error.contains("superseded switch or replace copy")
                && error
                    .contains("a Rust revive, restart, or switch rerun of its own lane retires it"),
            "{error}"
        );
    }
    assert_eq!(record_bytes(&fixture, "worker"), worker_before);

    // The same journal on a report skips that report alone, with a
    // warning, while the manager's own stamp moves the rest.
    let (fixture, _) = setup(&["coord", "lead", "worker", "restarting"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "lead");
    raw_managed(&fixture, "restarting", "lead");
    replace_journal(&fixture, "restarting", "handoff");
    let manager = fixture.manager();
    let restarting_before = record_bytes(&fixture, "restarting");
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    let FinishedTransaction::Stamped { warnings, .. } = outcome else {
        panic!("the manager didn't stamp: {outcome:?}")
    };
    assert_eq!(record_bytes(&fixture, "restarting"), restarting_before);
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    assert!(
        warnings.iter().any(|w| w.contains("restarting")
            && w.contains("restart journal")
            && w.contains("a Rust revive, restart, or switch rerun of its own lane retires it")),
        "{warnings:?}"
    );
}

#[test]
fn restart_journals_pin_only_what_their_routes_would_keep() {
    let (fixture, _) = setup(&["coord", "lead", "worker", "other"]);
    designate(&fixture, &fixture.manager(), "coord");
    let manager = fixture.manager();
    // A refused ordinary restart leaves `planned` beside a healthy
    // lane and the route's own reader ignores it, while an earlier
    // generation's journal is the one its stale sweep drops.
    ordinary_restart(&fixture, "lead", "lead-generation", "planned");
    ordinary_restart(&fixture, "worker", "worker-earlier", "exited");
    ordinary_restart(&fixture, "other", "other-generation", "exiting");
    let names = manager.pending_journal_names().unwrap();
    assert_eq!(names, BTreeSet::from(["other".to_owned()]), "{names:?}");
    // A switch pins in every phase instead, because its target was
    // already built from the record a rewrite would change.
    replace_journal(&fixture, "lead", "planned");
    let names = manager.pending_journal_names().unwrap();
    assert!(
        names.contains("lead") && names.contains("lead-next"),
        "{names:?}"
    );
    assert!(!names.contains("worker"), "{names:?}");

    // Nobody can say which record an unreadable restart journal
    // pins, so the whole set refuses, exactly as a revive or a
    // rename journal makes it refuse.
    let broken = registry(&fixture).join(".restarts/broken-generation.json");
    fs::write(&broken, "{no").unwrap();
    let error = manager.pending_journal_names().unwrap_err().to_string();
    assert!(error.contains("invalid restart journal"), "{error}");
    fs::remove_file(&broken).unwrap();
    restart_journal(
        &fixture,
        "broken-generation",
        json!({
            "schema": "agentctl-restart/v1", "name": "lead",
            "old_token": "broken-generation", "phase": "somewhere",
        }),
    );
    assert!(manager.pending_journal_names().is_err());
}

#[test]
fn a_departing_report_keeps_its_bytes_through_a_stamp_and_a_stop() {
    use crate::subagents::coordination::write_departure;
    let (fixture, _) = setup(&["coord", "lead", "worker", "leaving"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "lead");
    raw_managed(&fixture, "leaving", "lead");
    write_departure(&registry(&fixture), "leaving", "leaving-generation").unwrap();
    let manager = fixture.manager();
    let leaving_before = record_bytes(&fixture, "leaving");
    let now = unix_seconds();
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    let FinishedTransaction::Stamped { warnings, .. } = outcome else {
        panic!("the manager didn't stamp: {outcome:?}")
    };
    assert_eq!(
        record_bytes(&fixture, "leaving"),
        leaving_before,
        "a manager's stamp broke the report's own stop"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("leaving") && w.contains("departing")),
        "{warnings:?}"
    );

    // The real stop route says the same thing in its document.
    let fixture = Fixture::new();
    fixture.start(None);
    let template = template();
    for name in ["coord", "lane", "leaving"] {
        put(&fixture, &template, name);
    }
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    let worker_token = manager.read_record("worker").unwrap().token;
    grant_manager(&fixture, "worker");
    raw_managed(&fixture, "worker", "coord");
    let to_worker = json!({
        "agent": "worker",
        "registry": fs::canonicalize(registry(&fixture)).unwrap().display().to_string(),
        "token": worker_token, "proof": "assigned",
    });
    for name in ["lane", "leaving"] {
        let value = to_worker.clone();
        edit(&fixture, name, |d| d["managed_by"] = value);
    }
    write_departure(&registry(&fixture), "leaving", "leaving-generation").unwrap();
    let leaving_before = record_bytes(&fixture, "leaving");
    let stopped = manager.stop("worker").unwrap();
    assert_eq!(
        record_bytes(&fixture, "leaving"),
        leaving_before,
        "{stopped}"
    );
    assert_eq!(document(&fixture, "lane")["managed_by"]["agent"], "coord");
    assert!(
        stopped.to_string().contains("leaving") && stopped.to_string().contains("departing"),
        "the stop names what it couldn't rewrite: {stopped}"
    );
}

#[test]
fn a_departing_lane_takes_no_role_write_either() {
    use crate::subagents::coordination::write_departure;
    let (fixture, _) = setup(&["coord", "lead", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "lead", "coord");
    grant_manager(&fixture, "lead");
    raw_managed(&fixture, "worker", "lead");
    write_departure(&registry(&fixture), "lead", "lead-generation").unwrap();
    let manager = fixture.manager();
    let lead_before = record_bytes(&fixture, "lead");
    let error = manager
        .manager_revoke("lead", owner())
        .unwrap_err()
        .to_string();
    assert!(error.contains("departing"), "{error}");
    assert_eq!(record_bytes(&fixture, "lead"), lead_before);
    // Its own decline refuses too: a stop route owns the record,
    // even against the lane itself.
    let declined = caller(&fixture, "lead", 77);
    let lead_before = record_bytes(&fixture, "lead");
    let error = declined.manager_decline().unwrap_err().to_string();
    assert!(error.contains("departing"), "{error}");
    assert_eq!(record_bytes(&fixture, "lead"), lead_before);
}

#[test]
fn a_bare_grant_warns_about_the_span_it_made_real() {
    let (fixture, _) = setup(&["coord", "lead", "lane-a", "lane-b", "lane-c"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "lead", "coord");
    for name in ["lane-a", "lane-b", "lane-c"] {
        raw_managed(&fixture, name, "lead");
    }
    cap_is(&fixture, 2);
    let manager = fixture.manager();
    // The grant doesn't refuse, since the lanes were already
    // recording this manager and refusing would leave them
    // unclassified. It doesn't say nothing either.
    let granted = manager
        .manager_grant("lead", None, None, &sender(), owner())
        .unwrap();
    assert_eq!(granted["granted"], true, "{granted}");
    let warnings = granted["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| {
            let w = w.as_str().unwrap_or_default();
            w.contains("lead") && w.contains("over direct_report_cap 2")
        }),
        "{granted}"
    );
    // A repeat touches the same over-cap span, so it warns again
    // rather than answering as though the span had settled.
    let again = manager
        .manager_grant("lead", None, None, &sender(), owner())
        .unwrap();
    assert_eq!(again["granted"], false, "{again}");
    assert!(
        again["warnings"].as_array().unwrap().iter().any(|w| {
            w.as_str()
                .unwrap_or_default()
                .contains("over direct_report_cap 2")
        }),
        "{again}"
    );
}

#[test]
fn the_audit_park_batch_only_names_lanes_park_would_accept() {
    use crate::subagents::coordination::write_departure;
    let (fixture, _) = setup(&[
        "coord",
        "slice",
        "lane",
        "done-lane",
        "leaving",
        "holder",
        "held",
    ]);
    designate(&fixture, &fixture.manager(), "coord");
    for name in ["lane", "done-lane", "leaving", "holder"] {
        raw_managed(&fixture, name, "slice");
    }
    // A terminal lane spends no span, a departing one's stop pinned
    // its bytes, and a lane still holding a live report outside the
    // batch can't park. `park` refuses its whole batch for any one
    // of them, so a remedy naming all four wouldn't run at all.
    grant_manager(&fixture, "holder");
    raw_managed(&fixture, "held", "holder");
    edit(&fixture, "done-lane", |d| d["lifecycle"] = json!("stopped"));
    write_departure(&registry(&fixture), "leaving", "leaving-generation").unwrap();
    let manager = fixture.manager();
    let audit = manager.org_audit().unwrap();
    let row = audit["unclassified_managers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["manager"] == "slice")
        .unwrap_or_else(|| panic!("no slice row: {audit}"));
    assert_eq!(row["parkable"], json!(["lane"]), "{row}");
    let command = row["park_command"].as_str().unwrap();
    assert!(command.contains("lane"), "{command}");
    for refused in ["done-lane", "leaving", "holder"] {
        assert!(!command.contains(refused), "{command} names {refused}");
        assert!(
            row["remedy"].as_str().unwrap().contains(refused),
            "the remedy doesn't say why {refused} isn't in the batch: {row}"
        );
    }
    // The suggested batch really parks.
    manager
        .park(
            &["lane".to_owned()],
            "finished; awaiting retirement",
            1.0,
            owner(),
            false,
        )
        .unwrap();
    assert!(document(&fixture, "lane").get("parked").is_some());

    // A row with nothing park would accept prints no park command
    // rather than an empty or refused one.
    let (fixture, _) = setup(&["coord", "slice", "done-lane"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "done-lane", "slice");
    edit(&fixture, "done-lane", |d| d["lifecycle"] = json!("stopped"));
    let audit = fixture.manager().org_audit().unwrap();
    let row = &audit["unclassified_managers"][0];
    assert!(row["park_command"].is_null(), "{row}");
    assert_eq!(row["parkable"], json!([]), "{row}");
}

#[test]
fn single_lane_audit_remedies_name_commands_that_would_run() {
    use crate::subagents::coordination::write_departure;
    let remedy = |audit: &Value, kind: &str, agent: &str| {
        audit["findings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["kind"] == kind && f["agent"] == agent)
            .unwrap_or_else(|| panic!("no {kind} finding for {agent}: {audit}"))["remedy"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let finished = |fixture: &Fixture, name: &str| {
        edit(fixture, name, |d| {
            d["finished"] = json!({
                "schema": "agentctl-finished/v1", "kind": "done", "since": 1.0,
                "verdict": "DONE: x"})
        });
    };

    // One registry holding most of the states park refuses. The
    // batch learned these first, and the individual findings kept
    // suggesting parks long after it did.
    let (fixture, _) = setup(&[
        "coord",
        "done-mgr",
        "parked-stopped",
        "parked-leaving",
        "stopped-report",
        "free-leaving",
        "holder",
        "held",
    ]);
    designate(&fixture, &fixture.manager(), "coord");
    managed(&fixture, "done-mgr", "coord");
    grant_manager(&fixture, "done-mgr");
    finished(&fixture, "done-mgr");
    park_field(&fixture, "parked-stopped", None, true);
    let gone = edge(&fixture, "gone");
    edit(&fixture, "parked-stopped", |d| {
        d["lifecycle"] = json!("stopped");
        d["managed_by"] = gone;
    });
    park_field(&fixture, "parked-leaving", Some("done-mgr"), false);
    raw_managed(&fixture, "parked-leaving", "done-mgr");
    write_departure(
        &registry(&fixture),
        "parked-leaving",
        "parked-leaving-generation",
    )
    .unwrap();
    raw_managed(&fixture, "stopped-report", "done-mgr");
    edit(&fixture, "stopped-report", |d| {
        d["lifecycle"] = json!("stopped")
    });
    write_departure(
        &registry(&fixture),
        "free-leaving",
        "free-leaving-generation",
    )
    .unwrap();
    grant_manager(&fixture, "holder");
    raw_managed(&fixture, "held", "holder");
    let manager = fixture.manager();
    let audit = manager.org_audit().unwrap();
    for kind in ["stale-edge", "parked-with-edge", "parked-overdue"] {
        let words = remedy(&audit, kind, "parked-stopped");
        assert!(
            words.contains("unpark parked-stopped") && !words.contains("--reason"),
            "{kind}: {words}"
        );
    }
    let overdue = audit["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["kind"] == "parked-overdue" && f["agent"] == "parked-stopped")
        .unwrap();
    assert!(
        !overdue["detail"]
            .as_str()
            .unwrap()
            .contains("counts against"),
        "a stopped lane counts for nobody: {overdue}"
    );
    // Parked and departing was the worst of these: the parked
    // branch came first, so the finding printed two commands and
    // both refused.
    let words = remedy(&audit, "report-under-finished", "parked-leaving");
    assert!(
        words.contains("departure settle")
            && !words.contains("--reason")
            && !words.contains("unpark parked-leaving"),
        "{words}"
    );
    let words = remedy(&audit, "report-under-finished", "stopped-report");
    assert!(
        words.starts_with("leave it") && !words.contains("--reason"),
        "{words}"
    );
    let words = remedy(&audit, "free-floating", "free-leaving");
    assert!(
        words.contains("departure settle") && !words.contains("--reason"),
        "{words}"
    );
    let words = remedy(&audit, "free-floating", "holder");
    assert!(
        words.contains("manage holder --by MANAGER") && !words.contains("--reason"),
        "{words}"
    );
    // The recommended commands really run, which strings alone
    // never proved.
    manager
        .unpark(&["parked-stopped".to_owned()], owner(), false)
        .unwrap();
    assert!(document(&fixture, "parked-stopped").get("parked").is_none());
    manager
        .manage("holder", ManageAction::By("coord".to_owned()))
        .unwrap();
    assert_eq!(document(&fixture, "holder")["managed_by"]["agent"], "coord");

    // The coordinator itself, parked overdue under a finished
    // manager and carrying a previous root's grant. Park and
    // revoke both refuse the root by name, so unpark and leave-it
    // are the only honest remedies.
    let (fixture, _) = setup(&["coord", "done-mgr"]);
    designate(&fixture, &fixture.manager(), "coord");
    grant_manager(&fixture, "done-mgr");
    finished(&fixture, "done-mgr");
    grant_manager(&fixture, "coord");
    edit(&fixture, "coord", |d| {
        d["manager_role"]["root"]["token"] = json!("old-root-generation");
    });
    park_field(&fixture, "coord", Some("done-mgr"), true);
    raw_managed(&fixture, "coord", "done-mgr");
    let manager = fixture.manager();
    let audit = manager.org_audit().unwrap();
    for kind in ["report-under-finished", "parked-overdue"] {
        let words = remedy(&audit, kind, "coord");
        assert!(
            words.contains("unpark coord") && !words.contains("--reason"),
            "{kind}: {words}"
        );
    }
    let words = remedy(&audit, "grant-previous-root", "coord");
    assert!(
        words.starts_with("leave it") && !words.contains("revoke coord"),
        "{words}"
    );
    manager
        .unpark(&["coord".to_owned()], owner(), false)
        .unwrap();
    assert!(document(&fixture, "coord").get("parked").is_none());
    assert!(document(&fixture, "coord").get("managed_by").is_none());

    // No root at all: parking is nobody's list yet, so the batch
    // and the free lane both ask for a designation instead.
    let (fixture, _) = setup(&["slice", "worker"]);
    raw_managed(&fixture, "worker", "slice");
    let audit = fixture.manager().org_audit().unwrap();
    let row = &audit["unclassified_managers"][0];
    assert!(row["park_command"].is_null(), "{row}");
    assert!(row["grant_command"].is_null(), "{row}");
    assert!(
        row["remedy"].as_str().unwrap().contains("coordinator set"),
        "{row}"
    );
    let words = remedy(&audit, "free-floating", "slice");
    assert!(
        words.contains("coordinator set") && !words.contains("--reason"),
        "{words}"
    );

    // The unpark cap refusal filters its own batch the same way.
    // The parked coordinator rides in the request, and the park
    // command in the refusal mustn't name it.
    let (fixture, _) = setup(&["coord", "lane-a", "lane-b"]);
    designate(&fixture, &fixture.manager(), "coord");
    cap_is(&fixture, 1);
    park_field(&fixture, "lane-a", Some("coord"), false);
    park_field(&fixture, "lane-b", Some("coord"), false);
    park_field(&fixture, "coord", None, false);
    let error = fixture
        .manager()
        .unpark(
            &["coord".to_owned(), "lane-a".to_owned(), "lane-b".to_owned()],
            owner(),
            false,
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("direct_report_cap 1"), "{error}");
    assert!(error.contains("park lane-a lane-b --reason"), "{error}");
}

#[test]
fn claimed_and_failed_work_cancels_a_verdict_the_queue_couldnt_recall() {
    // Every case drives the stamp transaction itself, because the
    // caller's own filter is half the rule: a helper test would stay
    // green while the transaction went back to waiting and processed
    // alone.
    let now = unix_seconds();
    let turn_end = now - 600.0;
    let verdict = || Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped");
    let refused = |fixture: &Fixture, id: &str| {
        let lead_before = record_bytes(fixture, "lead");
        let worker_before = record_bytes(fixture, "worker");
        let outcome = fixture
            .manager()
            .stamp_finished_and_rehome("lead", &verdict(), 0, Some("lead-generation"), now)
            .unwrap();
        assert!(
            matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
                if items == &vec![id.to_owned()]),
            "{outcome:?}"
        );
        assert_eq!(record_bytes(fixture, "lead"), lead_before);
        assert_eq!(
            record_bytes(fixture, "worker"),
            worker_before,
            "the span moved under work the queue had already taken"
        );
    };

    // Claimed, then cancelled. The queue crate's own cancel writes
    // its tombstone without any lock and sets only pending work
    // aside, exactly because an inflight item may already be
    // typing; the old scan ran the pending filter over it anyway.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "claimed-then-cancelled",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "inflight_at": turn_end + 120.0, "paste_started_at": turn_end + 121.0,
            "possibly_submitted": true,
        }),
    );
    agent_queue::queue::cancel(
        &directory(&fixture, "lead").join("queue"),
        "claimed-then-cancelled",
        "the sender changed their mind",
    )
    .unwrap();
    refused(&fixture, "claimed-then-cancelled");

    // A deadline that passed against the pass's clock, after the
    // claim. Nothing recalls a paste by expiring it.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "expired-claim",
        json!({
            "send_kind": "ordinary", "queued_at": turn_end + 60.0,
            "inflight_at": turn_end + 120.0, "paste_started_at": turn_end + 121.0,
            "possibly_submitted": true,
            "not_after": ((turn_end + 180.0) * 1000.0) as u64,
        }),
    );
    refused(&fixture, "expired-claim");

    // An acknowledgement deadline's filing, in the wrapper's shape:
    // the claim stands, the paste stamps are stripped, and nobody
    // proved whether the harness took it.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "ack-deadline",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "inflight_at": turn_end + 120.0, "harness_input_id": "input-9",
            "possibly_submitted": true, "reached_target": "unproven",
            "delivery_failed_at": now - 30.0,
            "delivery_error": "the harness didn't acknowledge the input",
        }),
    );
    set_queue_mtime(
        &directory(&fixture, "lead").join("queue/failed/ack-deadline.json"),
        now - 30.0,
    );
    refused(&fixture, "ack-deadline");

    // An unproven interactive drain's filing, which isn't the ack
    // shape: `file_undelivered` strips the claim and paste-start
    // stamps, so only `delivery_failed_at` can date it. That's the
    // fallback this case exists for, and its cost is deliberate —
    // a filing dated by when it was filed cancels every verdict
    // whose turn ended before it, where the ack deadline's old
    // claim lets one land.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "unproven-drain",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "possibly_submitted": true, "typing_began": true,
            "reached_target": "unproven", "reached_pane": "yes",
            "reached_pane_evidence": "typing began and the delivery died before \
                                      Herdr confirmed the write",
            "delivery_failed_at": turn_end + 120.0,
            "delivery_error": "its delivery attempts ran out",
        }),
    );
    refused(&fixture, "unproven-drain");

    // What still doesn't block one: pending work nobody claimed,
    // cancelled by a real tombstone and expired beside it, a failed
    // filing from before the verdict that a deadline only filed
    // during this pass, and a prompt proved never to have reached
    // its pane. Dating the old filing by `delivery_failed_at` would
    // cancel this same verdict on every pass.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "never-claimed",
        json!({"send_kind": "brief", "queued_at": turn_end + 60.0}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "expired-pending",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "not_after": ((turn_end + 180.0) * 1000.0) as u64,
        }),
    );
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "the-stamped-turn",
        json!({
            "send_kind": "brief", "queued_at": turn_end - 900.0,
            "inflight_at": turn_end - 800.0, "possibly_submitted": true,
            "reached_target": "unproven", "delivery_failed_at": now - 30.0,
        }),
    );
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "blocked-for-good",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "inflight_at": turn_end + 120.0, "reached_target": "proven_not",
            "delivery_failed_at": now - 30.0,
        }),
    );
    // Cancelled while a drain holds the delivery lock, so the
    // tombstone stands beside the pending document rather than the
    // cancel setting it aside itself: the scan's own filter is what
    // has to judge it.
    {
        let queue = directory(&fixture, "lead").join("queue");
        let holder =
            agent::open_private_lock(&queue.join(".delivery.lock"), "held delivery lock").unwrap();
        holder.lock_exclusive().unwrap();
        agent_queue::queue::cancel(&queue, "never-claimed", "the sender changed their mind")
            .unwrap();
        assert!(queue.join("inbox.v2/never-claimed.json").exists());
        assert!(queue.join("cancel/never-claimed.json").exists());
    }
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome("lead", &verdict(), 0, Some("lead-generation"), now)
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Stamped { .. }),
        "work nobody typed, or work the verdict already saw, kept the lane unstamped: \
         {outcome:?}"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
}

#[test]
fn work_claimed_or_filed_failed_during_the_pass_cancels_a_dead_stamp() {
    let now = unix_seconds();
    for (lane, id, document) in [
        (
            "inflight",
            "claimed-during-the-pass",
            json!({
                "send_kind": "brief", "queued_at": now - 60.0,
                "inflight_at": now + 5.0, "paste_started_at": now + 6.0,
                "possibly_submitted": true,
            }),
        ),
        (
            "failed",
            "failed-during-the-pass",
            json!({
                "send_kind": "brief", "queued_at": now - 60.0,
                "inflight_at": now + 5.0, "possibly_submitted": true,
                "reached_target": "unproven", "delivery_failed_at": now + 20.0,
            }),
        ),
    ] {
        let fixture = stamp_fixture();
        queue_doc(&fixture, "lead", lane, id, document);
        let lead_before = record_bytes(&fixture, "lead");
        let worker_before = record_bytes(&fixture, "worker");
        let outcome = fixture
            .manager()
            .stamp_finished_and_rehome(
                "lead",
                &Finished::dead(now - 3600.0),
                0,
                Some("lead-generation"),
                now,
            )
            .unwrap();
        assert!(
            matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
                if items == &vec![id.to_owned()]),
            "a harness that took work during the pass took a dead stamp: {outcome:?}"
        );
        assert_eq!(record_bytes(&fixture, "lead"), lead_before);
        assert_eq!(record_bytes(&fixture, "worker"), worker_before);
    }

    // A stale claim a deadline only filed during the pass is the
    // other side: the pass re-proved the harness gone after that
    // work crossed, so the span still moves.
    let fixture = stamp_fixture();
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "stale-claim",
        json!({
            "send_kind": "brief", "queued_at": now - 7200.0,
            "inflight_at": now - 7100.0, "possibly_submitted": true,
            "reached_target": "unproven", "delivery_failed_at": now + 20.0,
        }),
    );
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "crashed-claim",
        json!({
            "send_kind": "brief", "queued_at": now - 7200.0,
            "inflight_at": now - 7100.0, "possibly_submitted": true,
        }),
    );
    let outcome = fixture
        .manager()
        .stamp_finished_and_rehome(
            "lead",
            &Finished::dead(now - 3600.0),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(outcome, FinishedTransaction::Stamped { .. }),
        "stale work spared a lane that really is gone: {outcome:?}"
    );
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
}

#[test]
fn a_pending_duplicate_of_processed_work_isnt_waiting_work() {
    use super::super::coordination::{queue_phase_scan, QueuePhase};
    // The claim settles a pending copy against the processed record
    // beside it, so the scan mustn't let that stale copy cancel a
    // verdict at any age. The neighbouring shapes stay: a filing a
    // resend can heal, a claim that may be typing, a set the copies
    // can't judge, and both pending lanes, whose raw stamps the
    // callers already dedupe by identifier.
    let fixture = stamp_fixture();
    let now = unix_seconds();
    let anchor = now - 600.0;
    let processed = json!({
        "send_kind": "ordinary", "delivery_state": "processed",
        "queued_at": now - 1000.0, "confirmed_at": now - 900.0,
    });
    for lane in ["inbox", "inbox.v2"] {
        queue_doc(
            &fixture,
            "lead",
            lane,
            "settled",
            json!({"send_kind": "ordinary", "queued_at": now - 1000.0}),
        );
    }
    queue_doc(&fixture, "lead", "processed", "settled", processed.clone());
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "held",
        json!({"send_kind": "ordinary", "queued_at": now - 1000.0}),
    );
    queue_doc(
        &fixture,
        "lead",
        "failed",
        "held",
        json!({
            "send_kind": "ordinary", "queued_at": now - 1000.0,
            "inflight_at": now - 900.0, "possibly_submitted": true,
            "delivery_error": "possibly submitted",
        }),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "claimed",
        json!({"send_kind": "ordinary", "queued_at": now - 1000.0}),
    );
    queue_doc(&fixture, "lead", "processed", "claimed", processed.clone());
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "claimed",
        json!({
            "send_kind": "ordinary", "queued_at": now - 1000.0,
            "inflight_at": now - 60.0, "possibly_submitted": true,
        }),
    );
    // Copies that disagree on the kind refuse the claim by name, and
    // a torn processed record can't decide anything: both pending
    // copies stay rather than read as settled.
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "disagreeing",
        json!({"send_kind": "brief", "queued_at": now - 1000.0}),
    );
    let mut other_kind = processed.clone();
    other_kind["send_kind"] = json!("orientation");
    queue_doc(&fixture, "lead", "processed", "disagreeing", other_kind);
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "torn",
        json!({"send_kind": "ordinary", "queued_at": now - 1000.0}),
    );
    broken_queue_doc(&fixture, "lead", "processed", "torn", now - 900.0);
    queue_doc(
        &fixture,
        "lead",
        "inbox",
        "two-lanes",
        json!({"send_kind": "ordinary", "queued_at": now - 1000.0}),
    );
    queue_doc(
        &fixture,
        "lead",
        "inbox.v2",
        "two-lanes",
        json!({
            "send_kind": "ordinary", "queued_at": now - 1000.0,
            "stranded_at": now - 60.0, "paste_written_at": now - 60.0,
        }),
    );

    let queue = directory(&fixture, "lead").join("queue");
    let scan = queue_phase_scan(&queue, now, Some(anchor));
    let phases = |id: &str| {
        scan.items
            .iter()
            .filter(|item| item.id == id)
            .map(|item| item.phase)
            .collect::<Vec<_>>()
    };
    assert_eq!(phases("settled"), [QueuePhase::Processed], "{scan:?}");
    assert!(phases("held").contains(&QueuePhase::Pending), "{scan:?}");
    assert!(phases("claimed").contains(&QueuePhase::Pending), "{scan:?}");
    assert!(
        phases("disagreeing").contains(&QueuePhase::Pending),
        "{scan:?}"
    );
    assert_eq!(phases("torn"), [QueuePhase::Pending], "{scan:?}");
    // The stranded lane's typing stamps survive the other lane's
    // plain copy, and the identifier still answers once.
    assert_eq!(
        scan.work_after(anchor, &[QueuePhase::Pending]),
        ["two-lanes"],
        "{scan:?}"
    );
    // Nothing here cancels a verdict through the settled copy: its
    // processed record stands before the anchor, like the filing.
    assert!(
        !scan
            .work_after(anchor, &[QueuePhase::Processed, QueuePhase::Failed])
            .contains(&"settled".to_owned()),
        "{scan:?}"
    );
}

#[test]
fn a_busy_delivery_lock_sends_the_round_around_and_the_move_is_seen_whole() {
    use super::super::coordination::{queue_phase_scan, QueuePhase, NARROW_TRANSACTION_BOUND};
    // The production bound itself, stated once: the rounds below
    // answer to a stated clock instead, so this test never waits
    // two minutes out on a hot machine and never asserts a duration
    // another lane's load could break.
    assert_eq!(NARROW_TRANSACTION_BOUND, Duration::from_secs(120));

    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let now = unix_seconds();
    let turn_end = now - 600.0;
    queue_doc(
        &fixture,
        "lead",
        "inflight",
        "moving-work",
        json!({
            "send_kind": "brief", "queued_at": turn_end + 60.0,
            "inflight_at": turn_end + 120.0, "paste_started_at": turn_end + 121.0,
            "possibly_submitted": true,
        }),
    );
    let queue = directory(&fixture, "lead").join("queue");
    // The real lock the production try takes, held the way a
    // drainer's claim holds it. The judgement's second round is
    // the drain committing: the document moves from the claim to
    // `processed/` with its confirmation, and only then does the
    // lock go. Driving the move from the round rather than from a
    // sleeping thread is what makes the interleaving a fact here;
    // a thread's timer could fire before the first try on a loaded
    // host and prove nothing.
    let holder =
        agent::open_private_lock(&queue.join(".delivery.lock"), "held delivery lock").unwrap();
    holder.lock_exclusive().unwrap();
    let mut holder = Some(holder);
    let mut rounds = 0_usize;
    let mut seen: Vec<Vec<QueuePhase>> = Vec::new();
    let names = BTreeSet::from(["lead".to_owned()]);
    let (locks, phases) = manager
        .narrow_transaction_within(
            "the finished stamp",
            Duration::from_secs(30),
            "thirty seconds",
            |_| {
                rounds += 1;
                if rounds == 2 {
                    let processed = queue.join("processed");
                    fs::create_dir_all(&processed).unwrap();
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        fs::set_permissions(&processed, fs::Permissions::from_mode(0o700)).unwrap();
                    }
                    let mut document =
                        agent::read_private_json(&queue.join("inflight/moving-work.json")).unwrap();
                    document["delivery_state"] = json!("processed");
                    document["confirmed_at"] = json!(turn_end + 130.0);
                    agent::atomic_json(&processed.join("moving-work.json"), &document).unwrap();
                    fs::remove_file(queue.join("inflight/moving-work.json")).unwrap();
                    holder = None;
                }
                let phases: Vec<QueuePhase> = queue_phase_scan(&queue, now, None)
                    .items
                    .iter()
                    .filter(|item| item.id == "moving-work")
                    .map(|item| item.phase)
                    .collect();
                seen.push(phases.clone());
                Ok((names.clone(), phases))
            },
            |_| names.clone(),
            |_| Some("lead".to_owned()),
        )
        .unwrap();
    assert!(
        rounds >= 3,
        "a busy delivery lock didn't send the round around again: {rounds} judgements"
    );
    assert_eq!(
        seen.first(),
        Some(&vec![QueuePhase::Inflight]),
        "the first judgement saw the claim"
    );
    assert_eq!(
        phases,
        [QueuePhase::Processed],
        "the judgement under the locks saw the move torn: {seen:?}"
    );
    assert!(
        seen.iter().all(|phases| phases.len() == 1),
        "one document stood in two phases, or in none: {seen:?}"
    );
    drop(locks);

    // And the caller the rounds serve: the work that moved during
    // them cancels the stamp by name.
    let outcome = manager
        .stamp_finished_and_rehome(
            "lead",
            &Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped"),
            0,
            Some("lead-generation"),
            now,
        )
        .unwrap();
    assert!(
        matches!(&outcome, FinishedTransaction::CancelledByWork { items, .. }
            if items == &vec!["moving-work".to_owned()]),
        "{outcome:?}"
    );

    // A lock nobody releases refuses at the bound and changes
    // nothing, naming the delivery lock it wanted. The bound is
    // the stated one, so the refusal arrives without the
    // production two minutes and without measuring how long it took.
    let holder =
        agent::open_private_lock(&queue.join(".delivery.lock"), "held delivery lock").unwrap();
    holder.lock_exclusive().unwrap();
    let mut judgements = 0_usize;
    let error = manager
        .narrow_transaction_within(
            "the finished stamp",
            Duration::from_millis(200),
            "a fifth of a second",
            |_| {
                judgements += 1;
                Ok((names.clone(), ()))
            },
            |_| names.clone(),
            |_| Some("lead".to_owned()),
        )
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(judgements >= 1);
    assert!(error.contains("a fifth of a second"), "{error}");
    assert!(error.contains("queue delivery lock"), "{error}");
    assert!(error.contains("nothing was changed"), "{error}");
    // The stamp itself, not only its rounds: deleting its delivery
    // request would let this stamp through beside the held lock.
    fs::remove_file(queue.join("processed/moving-work.json")).unwrap();
    let before = fs::read(directory(&fixture, "lead").join("agent.json")).unwrap();
    let error = manager
        .stamp_finished_within(
            "lead",
            &Finished::verdict(false, turn_end, None, Some(turn_end), "DONE: shipped"),
            0,
            Some("lead-generation"),
            now,
            Duration::from_millis(200),
            "a fifth of a second",
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("queue delivery lock"), "{error}");
    assert_eq!(
        fs::read(directory(&fixture, "lead").join("agent.json")).unwrap(),
        before,
        "a stamp refused at the bound changed the record"
    );
    drop(holder);
}

fn standing_revive_journal(fixture: &Fixture, name: &str) {
    use std::os::unix::fs::MetadataExt as _;
    let digest = format!("{:x}", Sha256::digest(record_bytes(fixture, name)));
    let token = format!("{name}-generation");
    let journals = registry(fixture).join(".revives");
    agent::create_private_directory(&journals, "revive journals", false, false).unwrap();
    let metadata = fs::metadata(directory(fixture, name)).unwrap();
    agent::atomic_json(
        &journals.join(format!("{token}.json")),
        &json!({
            "schema": "agentctl-revive/v1", "name": name, "old_token": token,
            "new_token": format!("{name}-next"), "phase": "ready", "started_at": 1.0,
            "old_directory_device": metadata.dev(), "old_directory_inode": metadata.ino(),
            "new_directory_device": metadata.dev(), "new_directory_inode": metadata.ino() + 1,
            "old_record_sha256": digest, "stopped_record_sha256": digest,
            "ready_record_sha256": digest,
            "proof": {"kind": "missing", "pane_id": format!("{name}-pane"),
                      "tab_id": format!("{name}-tab"), "workspace_id": "workspace",
                      "cwd": fixture.root.display().to_string(), "terminal_id": null,
                      "reported_agent": null, "reported_session_agent": null,
                      "reported_session_value": null, "shell": null, "shell_executable": null},
        }),
    )
    .unwrap();
}

#[test]
fn departure_preparation_refuses_every_journal_on_the_subject() {
    // A stop's preflight asked this too, but its lock dropped
    // before preparation took its own set, so a journal in the gap
    // moved the span first and refused after. Driving preparation
    // itself is what proves the fence binds at the writes.
    for (kind, needle) in [
        ("revive", "pending revive journal"),
        (
            "rename",
            "pending rename journal ('lead' to 'lead-renamed')",
        ),
        (
            "ordinary",
            "agent 'lead' has an interrupted restart in its exiting phase",
        ),
        (
            "replace",
            "agent 'lead' has an interrupted replace in its planned phase",
        ),
    ] {
        let fixture = stamp_fixture();
        let manager = fixture.manager();
        let token = manager.read_record("lead").unwrap().token;
        match kind {
            "revive" => standing_revive_journal(&fixture, "lead"),
            "rename" => rename_journal(&manager, "lead"),
            "ordinary" => ordinary_restart(&fixture, "lead", "lead-generation", "exiting"),
            _ => replace_journal(&fixture, "lead", "planned"),
        }
        let before = record_bytes(&fixture, "worker");
        let error = manager
            .prepare_departure("lead", &token, unix_seconds(), None, None, &[])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("departure preparation refused") && error.contains(needle),
            "{kind}: {error}"
        );
        assert_eq!(record_bytes(&fixture, "worker"), before, "{kind}");
        assert!(
            crate::subagents::coordination::read_departures(&registry(&fixture))
                .markers
                .is_empty(),
            "{kind}"
        );
    }
}

#[test]
fn departure_preparation_owns_exactly_its_journals_and_tolerates_a_pinned_coordinator() {
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let token = manager.read_record("lead").unwrap().token;
    replace_journal(&fixture, "lead", "exiting");
    standing_revive_journal(&fixture, "lead");
    let wrong = registry(&fixture).join(".restarts/other-generation.json");
    let error = manager
        .prepare_departure(
            "lead",
            &token,
            unix_seconds(),
            Some(&wrong),
            Some("lead"),
            &[],
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("interrupted replace"), "{error}");
    let own = registry(&fixture).join(".restarts/lead-generation.json");
    let prepared = manager
        .prepare_departure(
            "lead",
            &token,
            unix_seconds(),
            Some(&own),
            Some("lead"),
            &[],
        )
        .unwrap();
    assert!(prepared.nonce.is_some());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");

    // Only the subject is fenced: a coordinator under its own
    // handoff journal still takes the report.
    let fixture = stamp_fixture();
    let manager = fixture.manager();
    let token = manager.read_record("lead").unwrap().token;
    replace_journal(&fixture, "coord", "handoff");
    let coord_before = record_bytes(&fixture, "coord");
    assert!(manager
        .prepare_departure("lead", &token, unix_seconds(), None, None, &[])
        .unwrap()
        .nonce
        .is_some());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
    assert_eq!(record_bytes(&fixture, "coord"), coord_before);
}

fn archived_departure_scene() -> (Fixture, PathBuf) {
    let (fixture, template) = setup(&["coord", "lead", "worker"]);
    designate(&fixture, &fixture.manager(), "coord");
    raw_managed(&fixture, "lead", "coord");
    let archive = registry(&fixture).join("archive/lead-old");
    agent::create_private_directory(&archive, "archived agent", true, true).unwrap();
    let mut old = template;
    old["name"] = json!("lead");
    old["token"] = json!("lead-old-generation");
    old["lifecycle"] = json!("stopped");
    old["managed_by"] = edge(&fixture, "coord");
    agent::atomic_json(&archive.join("agent.json"), &old).unwrap();
    let stranded = json!({"agent": "lead",
        "registry": fs::canonicalize(registry(&fixture)).unwrap().display().to_string(),
        "token": "lead-old-generation", "proof": "assigned"});
    edit(&fixture, "worker", |d| d["managed_by"] = stranded);
    (fixture, archive)
}

#[test]
fn an_archived_repeat_tolerates_the_revive_journal_and_refuses_the_rest() {
    for (kind, needle) in [
        ("replace", "interrupted replace"),
        ("rename", "pending rename journal"),
    ] {
        let (fixture, archive) = archived_departure_scene();
        let manager = fixture.manager();
        match kind {
            "rename" => rename_journal(&manager, "lead"),
            _ => replace_journal(&fixture, "lead", "planned"),
        }
        let before = record_bytes(&fixture, "worker");
        let (pinned, record, bytes) = judged_archive(&archive, "lead");
        let error = manager
            .prepare_archived_departure(&pinned, &record, &bytes, unix_seconds())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("archived departure refused") && error.contains(needle),
            "{kind}: {error}"
        );
        assert_eq!(record_bytes(&fixture, "worker"), before, "{kind}");
    }
    // Deliberate asymmetry: the route judges revive by exact token
    // file, so the successor's revive journal doesn't fence it.
    let (fixture, archive) = archived_departure_scene();
    standing_revive_journal(&fixture, "lead");
    let (pinned, record, bytes) = judged_archive(&archive, "lead");
    let prepared = fixture
        .manager()
        .prepare_archived_departure(&pinned, &record, &bytes, unix_seconds())
        .unwrap();
    assert!(prepared.nonce.is_none());
    assert_eq!(document(&fixture, "worker")["managed_by"]["agent"], "coord");
}

#[test]
fn doctor_retires_an_orphaned_exited_restart_journal() {
    // The journal's exact generation sits in the archive, but a
    // newer generation of the same name sits there too, and no live
    // record stands. Both sanctioned routes must refuse in the
    // words that send the operator to each other before doctor
    // earns its repair, and an unrelated grant must refuse beside
    // them, because the org snapshot reads the whole registry.
    let (fixture, _) = setup(&["coord", "lead", "worker", "gone"]);
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "lead");
    let archive = registry(&fixture).join("archive");
    let archived = |token: &str, pane: &str, modified: u64| {
        let mut record = document(&fixture, "gone");
        record["token"] = json!(token);
        record["pane_id"] = json!(pane);
        record["tab_id"] = json!(format!("{pane}-tab"));
        record["lifecycle"] = json!("stopped");
        let directory = archive.join(format!("gone-{token}"));
        agent::create_private_directory(&directory, "archived agent", true, true).unwrap();
        agent::atomic_json(&directory.join("agent.json"), &record).unwrap();
        fs::File::open(&directory)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
        directory
    };
    let exact = archived("gone-generation", "gone-pane", 1_700_000_000);
    let newest = archived("gone-newer", "gone-newer-pane", 1_700_000_100);
    assert_eq!(
        crate::subagents::revive::newest_archive(&archive, "gone"),
        Some(newest.clone()),
        "the fixture is only the loop while the newest archive isn't the journal's"
    );
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    let journal = registry(&fixture).join(".restarts/gone-generation.json");
    let journal_bytes = fs::read(&journal).unwrap();

    // Route one: the restart rerun every fence names needs a live
    // record, and there isn't one.
    let error = manager
        .restart(
            "gone",
            false,
            Duration::from_secs(1),
            Duration::from_secs(30),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown agent \"gone\""), "{error}");

    // Route two: revive --archived reads the newest archive, then
    // its stranger fence refuses the standing journal and sends
    // the operator back to that same restart rerun. A real run,
    // not a plan, and nothing moves.
    let error = manager
        .revive_archived("gone", false, None, Duration::from_secs(30))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("agent 'gone' has an interrupted restart in its exited phase")
            && error.contains("rerun that restart"),
        "{error}"
    );
    assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
    assert!(exact.is_dir() && newest.is_dir());
    assert!(manager.read_record("gone").is_err());

    // The pin's price: a grant that touches neither the journal
    // nor its name refuses all the same.
    let error = manager
        .manager_grant("lead", Some("Own the span."), None, &sender(), owner())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("restart of \"gone\" is incomplete")
            && error.contains("doctor --repair-orphan-restart-journals"),
        "the refusal names the remedy that can actually run: {error}"
    );

    let report = manager.repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
    assert!(!journal.exists());
    // The report masks the generation, so the custody file is
    // found by its digest rather than by reading a raw token back.
    assert!(!report.to_string().contains("gone-generation"), "{report}");
    assert_eq!(
        fs::read(registry(&fixture).join(format!(
            ".restarts/custody/retired/gone-generation.{:x}.json",
            Sha256::digest(&journal_bytes)
        )))
        .unwrap(),
        journal_bytes,
        "the journal moves whole"
    );
    assert!(exact.is_dir() && newest.is_dir());
    // The repair unblocks what the pin blocked.
    let granted = manager
        .manager_grant("lead", Some("Own the span."), None, &sender(), owner())
        .unwrap();
    assert_eq!(granted["granted"], true, "{granted}");
    assert!(!manager.pending_journal_names().unwrap().contains("gone"));

    // A journal with no exact archive stays standing.
    ordinary_restart(&fixture, "lost", "lost-generation", "exited");
    let lost = registry(&fixture).join(".restarts/lost-generation.json");
    let lost_bytes = fs::read(&lost).unwrap();
    assert_eq!(
        manager.repair_orphan_restart_journals().unwrap()["retired"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(fs::read(&lost).unwrap(), lost_bytes);
}

/// One stopped archive of `gone` at `token`, as a stop leaves it.
fn archive_gone(fixture: &Fixture, token: &str, lifecycle: &str) -> PathBuf {
    let mut record = document(fixture, "gone");
    record["token"] = json!(token);
    record["lifecycle"] = json!(lifecycle);
    let directory = registry(fixture)
        .join("archive")
        .join(format!("gone-{token}"));
    agent::create_private_directory(&directory, "archived agent", true, true).unwrap();
    agent::atomic_json(&directory.join("agent.json"), &record).unwrap();
    directory
}

/// The proved orphan shape, ready for one fact to spoil it.
fn orphan_fixture() -> Fixture {
    let (fixture, _) = setup(&["coord", "gone"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    fixture
}

#[test]
fn an_orphan_repair_leaves_everything_it_cant_prove_standing() {
    // The cold probes first, then the rest of the claim. Each case
    // spoils exactly one fact of the proved shape, and the journal
    // has to stand byte for byte with its reason in the report.
    let journal_of = |fixture: &Fixture| registry(fixture).join(".restarts/gone-generation.json");
    let check = |fixture: &Fixture, needle: Option<&str>| {
        let journal = journal_of(fixture);
        let before = fs::read(&journal).unwrap();
        let report = fixture.manager().repair_orphan_restart_journals().unwrap();
        assert_eq!(report["retired"].as_array().unwrap().len(), 0, "{report}");
        assert_eq!(fs::read(&journal).unwrap(), before, "{report}");
        if let Some(needle) = needle {
            assert!(
                report["standing"].to_string().contains(needle),
                "{needle}: {report}"
            );
        }
        report
    };

    // Probe: a torn live record beside an empty archive directory.
    let (fixture, _) = setup(&["gone"]);
    fs::write(directory(&fixture, "gone").join("agent.json"), b"{ torn").unwrap();
    agent::create_private_directory(
        &registry(&fixture).join("archive/gone-gone-generation"),
        "archived agent",
        true,
        true,
    )
    .unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("a live record stands"));

    // An empty archive alone, a link, another generation, and a
    // lane that never stopped.
    let fixture = orphan_fixture();
    fs::remove_file(registry(&fixture).join("archive/gone-gone-generation/agent.json")).unwrap();
    check(&fixture, Some("couldn't be read strictly"));

    let (fixture, _) = setup(&["gone"]);
    let real = archive_gone(&fixture, "gone-generation", "stopped");
    let elsewhere = registry(&fixture).join("archive/elsewhere");
    fs::rename(&real, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &real).unwrap();
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("couldn't be read strictly"));

    let (fixture, _) = setup(&["gone"]);
    let archived = archive_gone(&fixture, "gone-generation", "stopped");
    let mut record = agent::read_private_json(&archived.join("agent.json")).unwrap();
    record["token"] = json!("gone-other");
    agent::atomic_json(&archived.join("agent.json"), &record).unwrap();
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("isn't this generation, stopped"));

    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation", "running");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("isn't this generation, stopped"));

    // A readable live record, an earlier phase, and a replace.
    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("a live record stands"));

    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exiting");
    check(&fixture, None);

    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    replace_journal(&fixture, "gone", "exited");
    check(&fixture, None);

    // Probe: a pending revive beside it, which revive can finish.
    // A rename, a departure and queue custody say the same.
    let (fixture, _) = setup(&["gone"]);
    standing_revive_journal(&fixture, "gone");
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("pending revive journal"));

    let (fixture, _) = setup(&["gone"]);
    rename_journal(&fixture.manager(), "gone");
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    check(&fixture, Some("pending rename journal"));

    let fixture = orphan_fixture();
    crate::subagents::coordination::write_departure(&registry(&fixture), "gone", "gone-generation")
        .unwrap();
    check(&fixture, Some("departure marker"));

    let fixture = orphan_fixture();
    let custody = registry(&fixture).join(".restarts/custody");
    agent::create_private_directory(&custody, "custody directory", false, false).unwrap();
    fs::write(custody.join("gone-generation.json"), b"{}").unwrap();
    check(&fixture, Some("queue custody stands"));

    // Bare doctor names only the proved shape, with the remedy.
    let fixture = orphan_fixture();
    let findings = fixture.manager().orphan_restart_journal_findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["finding"], "orphan-restart-journal");
    assert!(findings[0]["remedy"]
        .as_str()
        .unwrap()
        .contains("--repair-orphan-restart-journals"));
    assert!(!findings[0].to_string().contains("gone-generation"));
}

/// When the restart below began, and when its lane was stopped.
const RESTART_BEGAN: f64 = 1_700_000_050.084_163;
const KEPT_STOP: f64 = 1_700_000_388.518_045_4;

/// The archive a kept-slot stop of an interrupted restart left
/// behind (#3492): the exact generation, its record still saying
/// `running`, one pinned pane process that has since exited, and
/// the stop recorded only in the `stop.json` beside it.
fn kept_stop_fixture() -> Fixture {
    let (fixture, _) = setup(&["coord", "lead", "worker", "gone"]);
    let process = Fake::harness(2_843_061);
    let archived = archive_gone(&fixture, "gone-generation", "running");
    let mut record = agent::read_private_json(&archived.join("agent.json")).unwrap();
    record["adapter"] = json!("herdr-pane");
    record["harness"] = json!("muse");
    record["launch_spec"]["harness"] = json!("muse");
    let root = fixture.root.display().to_string();
    record["slot"] = json!("gone-slot");
    record["slot_path"] = json!(format!("{root}/gone-slot"));
    record["slot_project"] = json!(root);
    record["slot_isolation"] = json!("cgroup");
    record["anchor_rule"] = Value::Null;
    record["harness_identity"] = Value::Null;
    record["custom_process_identity"] = json!(process);
    agent::atomic_json(&archived.join("agent.json"), &record).unwrap();
    agent::atomic_json(
        &archived.join("stop.json"),
        &json!({
            "slot_kept": {
                "awaiting": "coordinator", "kept": true,
                "project": root, "slot": "gone-slot",
            },
            "stopped_at": KEPT_STOP,
        }),
    )
    .unwrap();
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    restart_journal(
        &fixture,
        "gone-generation",
        json!({
            "schema": "agentctl-restart/v1", "name": "gone",
            "old_token": "gone-generation", "session": "session-1",
            "started_at": RESTART_BEGAN, "phase": "exited",
            "discarded_queued_input": [], "stopped_background_items": [],
        }),
    );
    fixture
        .client
        .custom_processes
        .lock()
        .unwrap()
        .insert("gone-pane".to_owned(), process);
    fixture
        .client
        .dead_panes
        .lock()
        .unwrap()
        .insert("gone-pane".to_owned());
    fixture
}

#[test]
fn a_kept_stop_that_left_its_archive_running_still_proves_the_orphan() {
    let fixture = kept_stop_fixture();
    let manager = fixture.manager();
    designate(&fixture, &manager, "coord");
    raw_managed(&fixture, "worker", "lead");
    let archived = registry(&fixture).join("archive/gone-gone-generation");
    let journal = registry(&fixture).join(".restarts/gone-generation.json");
    let kept = |name: &str| fs::read(archived.join(name)).unwrap();
    let (record, receipt) = (kept("agent.json"), kept("stop.json"));
    let journal_bytes = fs::read(&journal).unwrap();

    // The journal pins an unrelated grant, and bare doctor names it.
    let grant = || manager.manager_grant("lead", Some("Own the span."), None, &sender(), owner());
    let error = grant().unwrap_err().to_string();
    assert!(
        error.contains("restart of \"gone\" is incomplete"),
        "{error}"
    );
    let findings = manager.orphan_restart_journal_findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["agent"], "gone");

    let report = manager.repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["standing"], json!([]), "{report}");
    assert_eq!(report["failures"], json!([]), "{report}");
    assert!(!journal.exists());
    assert_eq!(
        fs::read(registry(&fixture).join(format!(
            ".restarts/custody/retired/gone-generation.{:x}.json",
            Sha256::digest(&journal_bytes)
        )))
        .unwrap(),
        journal_bytes,
        "the journal moves whole"
    );
    // The archive is evidence, so the repair doesn't correct it.
    assert_eq!(
        (kept("agent.json"), kept("stop.json")),
        (record, receipt),
        "the archived record and its receipt stand as they were"
    );
    assert_eq!(grant().unwrap()["granted"], true);

    // A receipt from the same instant the restart began counts, and
    // so does a pinned harness process in place of a pane process.
    let fixture = kept_stop_fixture();
    let archived = registry(&fixture).join("archive/gone-gone-generation");
    agent::atomic_json(
        &archived.join("stop.json"),
        &json!({"stopped_at": RESTART_BEGAN}),
    )
    .unwrap();
    let mut record = agent::read_private_json(&archived.join("agent.json")).unwrap();
    record["harness_identity"] = record["custom_process_identity"].take();
    agent::atomic_json(&archived.join("agent.json"), &record).unwrap();
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
}

#[test]
fn a_running_archive_without_the_whole_stop_proof_stays_standing() {
    // Each case spoils one fact of the proved shape above. The
    // journal and the archive have to stand byte for byte, with the
    // reason in the report and nothing for bare doctor to offer.
    type Spoil = fn(&Fixture, &Path);
    fn edit_record(archived: &Path, change: impl FnOnce(&mut Value)) {
        let mut record = agent::read_private_json(&archived.join("agent.json")).unwrap();
        change(&mut record);
        agent::atomic_json(&archived.join("agent.json"), &record).unwrap();
    }
    fn receipt(archived: &Path, value: Value) {
        agent::atomic_json(&archived.join("stop.json"), &value).unwrap();
    }
    const NO_RECEIPT: &str = "no readable stop receipt stands beside it";
    const NOT_LATER: &str = "its stop receipt isn't proved later than the restart";
    const NOT_GONE: &str = "a process it names isn't proved gone";
    const NOT_STOPPED: &str = "the archived record isn't this generation, stopped\"";
    let cases: [(&str, &str, Spoil); 14] = [
        ("no receipt", NO_RECEIPT, |_, archived| {
            fs::remove_file(archived.join("stop.json")).unwrap();
        }),
        ("a torn receipt", NO_RECEIPT, |_, archived| {
            fs::write(archived.join("stop.json"), b"{ torn").unwrap();
        }),
        ("a linked receipt", NO_RECEIPT, |fixture, archived| {
            let elsewhere = registry(fixture).join("elsewhere.json");
            fs::rename(archived.join("stop.json"), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, archived.join("stop.json")).unwrap();
        }),
        ("a receipt with no time", NO_RECEIPT, |_, archived| {
            receipt(archived, json!({"slot_kept": {"kept": true}}));
        }),
        ("a receipt with a text time", NO_RECEIPT, |_, archived| {
            receipt(archived, json!({"stopped_at": KEPT_STOP.to_string()}));
        }),
        // A revive renames an archive back without clearing the
        // receipt of the stop before it.
        (
            "a receipt older than the restart",
            NOT_LATER,
            |_, archived| {
                receipt(archived, json!({"stopped_at": RESTART_BEGAN - 0.001}));
            },
        ),
        ("a journal with no start time", NOT_LATER, |fixture, _| {
            let journal = registry(fixture).join(".restarts/gone-generation.json");
            let mut document = agent::read_private_json(&journal).unwrap();
            document.as_object_mut().unwrap().remove("started_at");
            agent::atomic_json(&journal, &document).unwrap();
        }),
        ("a live process", NOT_GONE, |fixture, _| {
            fixture.client.dead_panes.lock().unwrap().clear();
        }),
        ("a probe that can't tell", NOT_GONE, |fixture, _| {
            fixture
                .client
                .liveness_unknown
                .store(true, Ordering::Relaxed);
        }),
        (
            "a live harness beside a dead pane process",
            NOT_GONE,
            |fixture, archived| {
                let harness = Fake::harness(2_843_062);
                edit_record(archived, |record| {
                    record["harness_identity"] = json!(harness);
                });
                fixture
                    .client
                    .custom_processes
                    .lock()
                    .unwrap()
                    .insert("harness-pane".to_owned(), harness);
            },
        ),
        (
            "no recorded process",
            "it names no process to prove gone",
            |_, archived| {
                edit_record(archived, |record| {
                    record["custom_process_identity"] = Value::Null;
                });
            },
        ),
        ("a stop that never finished", NOT_STOPPED, |_, archived| {
            edit_record(archived, |record| record["lifecycle"] = json!("stopping"));
        }),
        ("a failed launch", NOT_STOPPED, |_, archived| {
            edit_record(archived, |record| {
                record["lifecycle"] = json!("launch_failed");
            });
        }),
        ("another generation", NOT_STOPPED, |_, archived| {
            edit_record(archived, |record| record["token"] = json!("gone-other"));
        }),
    ];
    for (case, reason, spoil) in cases {
        let fixture = kept_stop_fixture();
        let archived = registry(&fixture).join("archive/gone-gone-generation");
        let journal = registry(&fixture).join(".restarts/gone-generation.json");
        spoil(&fixture, &archived);
        let standing =
            || ["agent.json", "stop.json"].map(|name| fs::read(archived.join(name)).ok());
        let before = (fs::read(&journal).unwrap(), standing());
        assert_eq!(
            fixture.manager().orphan_restart_journal_findings(),
            Vec::<Value>::new(),
            "{case}"
        );
        let report = fixture.manager().repair_orphan_restart_journals().unwrap();
        assert_eq!(report["retired"], json!([]), "{case}: {report}");
        assert_eq!(report["failures"], json!([]), "{case}: {report}");
        assert!(
            report["standing"].to_string().contains(reason),
            "{case}: {report}"
        );
        assert_eq!(
            (fs::read(&journal).unwrap(), standing()),
            before,
            "{case}: {report}"
        );
    }
}

#[test]
fn an_orphan_collision_earns_a_numbered_copy_and_masks_its_token() {
    // The third cold probe: something already stands at the
    // custody name. The journal still retires, beside it, and the
    // report carries no raw generation token in either path.
    let fixture = orphan_fixture();
    let journal = registry(&fixture).join(".restarts/gone-generation.json");
    let bytes = fs::read(&journal).unwrap();
    let retired = registry(&fixture).join(".restarts/custody/retired");
    agent::create_private_directory(
        &registry(&fixture).join(".restarts/custody"),
        "custody directory",
        false,
        false,
    )
    .unwrap();
    agent::create_private_directory(&retired, "retired journal directory", false, false).unwrap();
    let taken = retired.join(format!("gone-generation.{:x}.json", Sha256::digest(&bytes)));
    fs::write(&taken, b"different").unwrap();
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
    assert!(
        report["failures"].as_array().unwrap().is_empty(),
        "{report}"
    );
    assert!(!report.to_string().contains("gone-generation"), "{report}");
    assert_eq!(
        report["retired"][0]["journal_sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    assert_eq!(fs::read(&taken).unwrap(), b"different");
    assert_eq!(
        fs::read(retired.join(format!(
            "gone-generation.{:x}.2.json",
            Sha256::digest(&bytes)
        )))
        .unwrap(),
        bytes
    );
    assert!(!journal.exists());
}

#[test]
fn an_orphan_report_names_switches_contention_and_partial_work() {
    // A switch stands with its reason, as an exiting journal does.
    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    restart_journal(
        &fixture,
        "gone-generation",
        json!({
            "schema": "agentctl-restart/v1", "name": "gone",
            "token": "gone-generation", "session": "session-1",
            "session_transcript": null, "started_at": unix_seconds() - 60.0,
            "harness_switch": {"from_harness": "claude", "harness": "muse",
                "arguments": [], "brief": null, "old_record": {}},
            "phase": "exited",
        }),
    );
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert_eq!(report["standing"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(
        report["standing"][0]["operation"],
        "interrupted harness switch"
    );

    // An alias and the unrestored carry each leave it standing.
    let fixture = orphan_fixture();
    let aliases = registry(&fixture).join("aliases");
    agent::create_private_directory(&aliases, "aliases", false, false).unwrap();
    agent::atomic_json(
        &aliases.join("gone.json"),
        &json!({"schema": ALIAS_SCHEMA, "old": "gone", "new": "coord",
                "token": "coord-generation", "created": 1.0, "expires": 9_999_999_999.0}),
    )
    .unwrap();
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert!(
        report["standing"].to_string().contains("is an alias"),
        "{report}"
    );

    let fixture = orphan_fixture();
    let custody = registry(&fixture).join(".restarts/custody");
    agent::create_private_directory(&custody, "custody directory", false, false).unwrap();
    fs::write(custody.join("gone-generation.unrestored.json"), b"{}").unwrap();
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert!(
        report["standing"].to_string().contains("queue custody"),
        "{report}"
    );

    // A running operation owns the lane: contention stands by name.
    let fixture = orphan_fixture();
    let manager = fixture.manager();
    let _held = manager.operation_lock("gone", "a test operation").unwrap();
    let report = manager.repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 0, "{report}");
    assert!(
        report["standing"].to_string().contains("already running"),
        "{report}"
    );
    drop(_held);

    // Damage that appears after the first retirement can't swallow
    // it: the move reports beside the failure.
    let (fixture, _) = setup(&["coord", "gone", "also"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    let mut also = document(&fixture, "also");
    also["lifecycle"] = json!("stopped");
    let archived = registry(&fixture).join("archive/also-also-generation");
    agent::create_private_directory(&archived, "archived agent", true, true).unwrap();
    agent::atomic_json(&archived.join("agent.json"), &also).unwrap();
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    fs::remove_dir_all(directory(&fixture, "also")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    ordinary_restart(&fixture, "also", "also-generation", "exited");
    let revives = registry(&fixture).join(".revives");
    crate::subagents::revive::act_once("orphan-journal-candidate", move || {
        agent::create_private_directory(&revives, "revive journals", false, false).unwrap();
        fs::write(revives.join("torn-generation.json"), b"{ torn").unwrap();
    });
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["failures"].as_array().unwrap().len(), 1, "{report}");

    // Unreadable journals keep their own labels in bare doctor,
    // and the rename finding isn't doubled.
    let (fixture, _) = setup(&["gone"]);
    let revives = registry(&fixture).join(".revives");
    agent::create_private_directory(&revives, "revive journals", false, false).unwrap();
    fs::write(revives.join("torn-generation.json"), b"{ torn").unwrap();
    let findings = fixture.manager().orphan_restart_journal_findings();
    assert_eq!(
        findings[0]["finding"], "revive-journal-unreadable",
        "{findings:?}"
    );
    let (fixture, _) = setup(&["gone"]);
    rename_journal(&fixture.manager(), "gone");
    for entry in fs::read_dir(registry(&fixture).join(".renames"))
        .unwrap()
        .flatten()
    {
        fs::write(entry.path(), b"{ torn").unwrap();
    }
    assert!(fixture
        .manager()
        .orphan_restart_journal_findings()
        .is_empty());
}

#[test]
fn an_orphan_move_failure_masks_an_unshaped_token() {
    use std::os::unix::fs::PermissionsExt as _;
    let (fixture, _) = setup(&["gone"]);
    archive_gone(&fixture, "gone-generation-secret", "stopped");
    // The archive record's token has to be the unshaped one.
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation-secret", "exited");
    let retired = registry(&fixture).join(".restarts/custody/retired");
    for directory in [registry(&fixture).join(".restarts/custody"), retired] {
        agent::create_private_directory(&directory, "custody", false, false).unwrap();
    }
    fs::set_permissions(
        registry(&fixture).join(".restarts"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    fs::set_permissions(
        registry(&fixture).join(".restarts"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    assert_eq!(report["failures"].as_array().unwrap().len(), 1, "{report}");
    assert!(
        !report.to_string().contains("gone-generation-secret"),
        "{report}"
    );
}

#[test]
fn a_torn_restart_journal_masks_its_unshaped_name_everywhere() {
    // The reader masks where the path is still data, so bare
    // doctor, the initial refusal and a partial repair's failures
    // all carry the marker rather than another generation's name.
    let (fixture, _) = setup(&["gone"]);
    let restarts = registry(&fixture).join(".restarts");
    agent::create_private_directory(&restarts, "restart journals", false, false).unwrap();
    fs::write(restarts.join("other-generation-secret.json"), b"{ torn").unwrap();
    let manager = fixture.manager();
    let findings = manager.orphan_restart_journal_findings();
    assert_eq!(findings[0]["finding"], "restart-journal-unreadable");
    assert!(
        !findings[0].to_string().contains("other-generation-secret"),
        "{findings:?}"
    );
    assert!(!manager
        .repair_orphan_restart_journals()
        .unwrap_err()
        .to_string()
        .contains("other-generation-secret"));

    let (fixture, _) = setup(&["coord", "gone", "also"]);
    archive_gone(&fixture, "gone-generation", "stopped");
    let mut also = document(&fixture, "also");
    also["lifecycle"] = json!("stopped");
    let archived = registry(&fixture).join("archive/also-also-generation");
    agent::create_private_directory(&archived, "archived agent", true, true).unwrap();
    agent::atomic_json(&archived.join("agent.json"), &also).unwrap();
    fs::remove_dir_all(directory(&fixture, "gone")).unwrap();
    fs::remove_dir_all(directory(&fixture, "also")).unwrap();
    ordinary_restart(&fixture, "gone", "gone-generation", "exited");
    ordinary_restart(&fixture, "also", "also-generation", "exited");
    let restarts = registry(&fixture).join(".restarts");
    crate::subagents::revive::act_once("orphan-journal-candidate", move || {
        fs::write(restarts.join("other-generation-secret.json"), b"{ torn").unwrap();
    });
    let report = fixture.manager().repair_orphan_restart_journals().unwrap();
    assert_eq!(report["retired"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["failures"].as_array().unwrap().len(), 1, "{report}");
    assert!(
        !report.to_string().contains("other-generation-secret"),
        "{report}"
    );
    // Custody keeps its literal name, since that name is the finding.
    let (fixture, _) = setup(&["gone"]);
    let restarts = registry(&fixture).join(".restarts");
    agent::create_private_directory(&restarts, "restart journals", false, false).unwrap();
    fs::write(restarts.join("custody"), b"{no").unwrap();
    assert!(fixture
        .manager()
        .restart_journals()
        .err()
        .unwrap()
        .to_string()
        .contains("custody"));
}

#[test]
fn a_stray_restart_name_masks_whole_whatever_its_bytes() {
    use std::os::unix::ffi::OsStrExt as _;
    // Whatever follows the last dot isn't a suffix anyone may
    // print, and a non-UTF-8 name earns a marker from its bytes
    // rather than a lossy raw path. Python pins the same set.
    for (name, shown) in [
        (
            b"stray.other-generation-secret".as_slice(),
            "sha256:d0c0cdda4bfb",
        ),
        (
            b"other-generation-secret.txt".as_slice(),
            "sha256:fc466012a3b4",
        ),
        (
            b"other-generation-secret-\xff.json".as_slice(),
            "sha256:3ce8495c59dd.json",
        ),
        (b"stray-\xff".as_slice(), "sha256:e1506a40432f"),
    ] {
        let (fixture, _) = setup(&["gone"]);
        let restarts = registry(&fixture).join(".restarts");
        agent::create_private_directory(&restarts, "restart journals", false, false).unwrap();
        fs::write(restarts.join(std::ffi::OsStr::from_bytes(name)), b"{ torn").unwrap();
        let manager = fixture.manager();
        let findings = manager.orphan_restart_journal_findings();
        assert_eq!(findings[0]["finding"], "restart-journal-unreadable");
        assert!(
            !findings[0].to_string().contains("other-generation-secret")
                && !findings[0].to_string().contains("stray"),
            "{findings:?}"
        );
        // The exact marker, which Python pins too: keeping `.txt`
        // or drifting from the byte rule can't pass this.
        assert!(findings[0]["detail"].as_str().unwrap().contains(shown));
        assert!(!manager
            .restart_journals()
            .err()
            .unwrap()
            .to_string()
            .contains("other-generation-secret"));
    }
}
