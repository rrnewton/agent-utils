//! #3056 chat-binding-health fixtures: resolution, completeness,
//! anomalies, request terms, revision, publishing, and bounds.

use super::*;
use crate::chat_runtime::tests::{config, indexed_delivery, temporary};

const AS_OF: u64 = 1_000_000;

fn agent(name: &str, token: &str, lifecycle: &str) -> BindingRegistryAgent {
    BindingRegistryAgent {
        name: name.to_owned(),
        token: token.to_owned(),
        former_tokens: Vec::new(),
        lifecycle: lifecycle.to_owned(),
        adapter: "herdr".to_owned(),
        harness: "codex".to_owned(),
        paused: false,
        pane_id: None,
    }
}

fn binding(thread: &str, name: &str, token: &str) -> bang::ThreadBinding {
    bang::ThreadBinding {
        channel_id: "spaces/example".to_owned(),
        thread_id: format!("spaces/example/threads/{thread}"),
        agent_name: name.to_owned(),
        agent_token: token.to_owned(),
        root_message_id: format!("spaces/example/messages/{thread}"),
        opened_at_millis: 1_000,
        state: "active".to_owned(),
        ended_reason: None,
        parent_notice_id: bang::parent_notice_id(thread),
        parent_notified: true,
        replaced_by: None,
        replaced_notice_body: None,
        opened_by: None,
        pending_notice: None,
        ended_at_millis: None,
        superseded_by_thread_id: None,
    }
}

fn ended(mut row: bang::ThreadBinding, reason: &str, at: Option<u64>) -> bang::ThreadBinding {
    row.state = "ended".to_owned();
    row.ended_reason = Some(reason.to_owned());
    row.ended_at_millis = at;
    row
}

fn bridge_config() -> BridgeConfiguration {
    let mut config = config();
    config.agent_name = "coord".to_owned();
    config
}

/// One registry read with no alias proved: the alias cases read a
/// registry on disk, as the bridge does.
fn registry_read(status: RegistryCompleteness, agents: &[BindingRegistryAgent]) -> BindingRegistry {
    BindingRegistry {
        completeness: status,
        agents: agents.to_vec(),
        alias_target: None,
        names: agents.iter().map(|agent| agent.name.clone()).collect(),
    }
}

fn doc(
    bindings: &[bang::ThreadBinding],
    status: RegistryCompleteness,
    agents: &[BindingRegistryAgent],
) -> Value {
    document(
        AS_OF,
        &bridge_config(),
        (false, None),
        bindings,
        &[],
        &registry_read(status, agents),
    )
}

fn ok(bindings: &[bang::ThreadBinding], agents: &[BindingRegistryAgent]) -> Value {
    doc(bindings, RegistryCompleteness::Ok, agents)
}

fn row_of<'a>(document: &'a Value, thread: &str) -> &'a Value {
    let thread_id = format!("spaces/example/threads/{thread}");
    document["bindings"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["thread_id"] == thread_id)
        .unwrap_or_else(|| panic!("no row for {thread_id} in {document}"))
}

#[test]
fn tokens_resolve_as_admission_does_and_a_reused_name_is_not_identity() {
    let mut former = agent("revived", "t-new", "starting");
    former.former_tokens = vec!["t-old".to_owned()];
    let mut early = agent("aaa", "t-aaa", "running");
    early.former_tokens = vec!["t-shared".to_owned()];
    let document = ok(
        &[
            binding("a", "old-name", "t-1"),
            binding("b", "revived", "t-old"),
            binding("c", "worker", "t-gone"),
            binding("d", "worker", ""),
            binding("e", "whoever", "t-shared"),
        ],
        &[
            early,
            agent("coord", "t-coord", "running"),
            agent("new-name", "t-1", "running"),
            former,
            agent("worker", "t-other", "running"),
            agent("zzz", "t-shared", "running"),
        ],
    );
    let renamed = row_of(&document, "a");
    assert_eq!(renamed["stored_agent_name"], "old-name");
    assert_eq!(renamed["resolution"]["status"], "resolved");
    assert_eq!(renamed["resolution"]["via"], "current_token");
    assert_eq!(renamed["resolution"]["current_agent_name"], "new-name");
    assert_eq!(renamed["health"], "running");
    assert_eq!(renamed["admission_route"]["kind"], "bound_agent");
    assert_eq!(renamed["admission_route"]["agent_name"], "new-name");
    assert_eq!(renamed["generation"], crate::subagents::token_marker("t-1"));
    let revived = row_of(&document, "b");
    assert_eq!(revived["resolution"]["via"], "former_token");
    assert_eq!(revived["health"], "running", "starting is record-running");
    // The stored name runs again under another token: still missing.
    let reused = row_of(&document, "c");
    assert_eq!(reused["resolution"]["status"], "missing");
    assert_eq!(reused["health"], "missing");
    assert_eq!(reused["admission_route"]["kind"], "bridge_target");
    assert_eq!(reused["admission_route"]["agent_name"], "coord");
    // An empty token is unconfirmed however healthy the name looks,
    // and admission still routes by that stored name.
    let legacy = row_of(&document, "d");
    assert_eq!(legacy["resolution"]["status"], "name_only");
    assert_eq!(legacy["resolution"]["via"], "stored_name");
    assert_eq!(legacy["health"], "unconfirmed");
    assert_eq!(legacy["generation"], Value::Null);
    assert_eq!(legacy["admission_route"]["agent_name"], "worker");
    // No current-before-former precedence: the first record in
    // registered-name order answering to either is admission's pick.
    let shared = row_of(&document, "e");
    assert_eq!(shared["resolution"]["current_agent_name"], "aaa");
    assert_eq!(shared["resolution"]["via"], "former_token");
    assert_eq!(document["bridge"]["target"]["health"], "running");
    let printed = document.to_string();
    for token in ["t-1", "t-old", "t-gone", "t-shared", "t-coord"] {
        assert!(!printed.contains(&format!("\"{token}\"")), "{token} leaked");
    }
    assert!(!printed.contains("agent_token"));
}

#[test]
fn every_lifecycle_is_record_state_and_a_future_word_stays_visible() {
    let lifecycles = [
        ("running", "running"),
        ("starting", "running"),
        ("stopping", "not_running"),
        ("stopped", "not_running"),
        ("launch_failed", "not_running"),
        ("adopt_failed", "not_running"),
        ("hibernating", "not_running"),
    ];
    let bindings: Vec<_> = lifecycles
        .iter()
        .enumerate()
        .map(|(index, _)| binding(&format!("t{index}"), "worker", &format!("t-{index}")))
        .collect();
    let agents: Vec<_> = lifecycles
        .iter()
        .enumerate()
        .map(|(index, (lifecycle, _))| {
            agent(&format!("agent-{index}"), &format!("t-{index}"), lifecycle)
        })
        .collect();
    let document = ok(&bindings, &agents);
    for (index, (lifecycle, health)) in lifecycles.iter().enumerate() {
        let row = row_of(&document, &format!("t{index}"));
        assert_eq!(row["health"], *health, "{lifecycle}");
        assert_eq!(row["resolution"]["lifecycle"], *lifecycle);
        assert_eq!(
            row["admission_route"]["kind"], "bound_agent",
            "a resolved binding routes to its agent even when not running"
        );
    }
    // Free-form record words are not a lifecycle the file carries.
    let document = ok(
        &[binding("x", "worker", "t-x")],
        &[agent("worker", "t-x", "gone since tuesday, ask sam")],
    );
    assert_eq!(row_of(&document, "x")["health"], "not_running");
    assert_eq!(
        row_of(&document, "x")["resolution"]["lifecycle"],
        Value::Null
    );
    assert!(!document.to_string().contains("tuesday"));
}

#[test]
fn missing_needs_a_complete_registry() {
    let rows = [
        binding("a", "worker", "t-gone"),
        binding("b", "legacy", ""),
        binding("c", "coord", "t-coord"),
        ended(binding("d", "worker", "t-gone"), "owner-end", Some(2_000)),
    ];
    let partial = doc(
        &rows,
        RegistryCompleteness::Partial,
        &[agent("coord", "t-coord", "stopped")],
    );
    assert_eq!(partial["bridge"]["registry_status"], "partial");
    assert_eq!(row_of(&partial, "a")["resolution"]["status"], "unknown");
    assert_eq!(row_of(&partial, "a")["health"], "unknown");
    assert_eq!(row_of(&partial, "a")["admission_route"]["kind"], "unknown");
    assert_eq!(
        row_of(&partial, "a")["admission_route"]["agent_name"],
        Value::Null
    );
    assert_eq!(row_of(&partial, "c")["resolution"]["status"], "resolved");
    assert_eq!(partial["bridge"]["target"]["health"], "not_running");
    // A corrupt record elsewhere is not proof the target was deleted.
    let partial_target = doc(
        &rows,
        RegistryCompleteness::Partial,
        &[agent("other", "t-other", "running")],
    );
    assert_eq!(partial_target["bridge"]["target"]["health"], "unknown");

    let unavailable = doc(&rows, RegistryCompleteness::Unavailable, &[]);
    assert_eq!(unavailable["bridge"]["registry_status"], "unavailable");
    assert_eq!(unavailable["bridge"]["target"]["health"], "unknown");
    for thread in ["a", "c"] {
        assert_eq!(
            row_of(&unavailable, thread)["resolution"]["status"],
            "unknown"
        );
        assert_eq!(row_of(&unavailable, thread)["health"], "unknown");
        assert_eq!(
            row_of(&unavailable, thread)["admission_route"]["kind"],
            "unknown"
        );
    }
    // An empty token needs no registry, as admission needs none
    // for it: name-only and unconfirmed even here, with no holder
    // or lifecycle claimed, routing by the stored name.
    let legacy = row_of(&unavailable, "b");
    assert_eq!(legacy["resolution"]["status"], "name_only");
    assert_eq!(legacy["resolution"]["via"], "stored_name");
    assert_eq!(legacy["resolution"]["current_agent_name"], Value::Null);
    assert_eq!(legacy["resolution"]["lifecycle"], Value::Null);
    assert_eq!(legacy["health"], "unconfirmed");
    assert_eq!(legacy["admission_route"]["kind"], "bound_agent");
    assert_eq!(legacy["admission_route"]["agent_name"], "legacy");
    // An ended row needs no registry to say ended, or where it routes.
    assert_eq!(row_of(&unavailable, "d")["health"], "ended");
    assert_eq!(
        row_of(&unavailable, "d")["admission_route"]["kind"],
        "bridge_target"
    );

    // A complete empty registry proves missing, but admission with
    // no snapshot agents keeps the stored name, so the route does too.
    let empty = ok(&rows, &[]);
    assert_eq!(empty["bridge"]["target"]["health"], "missing");
    assert_eq!(row_of(&empty, "a")["health"], "missing");
    assert_eq!(
        row_of(&empty, "a")["admission_route"]["kind"],
        "bound_agent"
    );
    assert_eq!(
        row_of(&empty, "a")["admission_route"]["agent_name"],
        "worker"
    );
    // Name-only with nobody holding the name still routes by it.
    assert_eq!(
        row_of(&empty, "b")["admission_route"]["agent_name"],
        "legacy"
    );
    assert_eq!(row_of(&empty, "b")["resolution"]["lifecycle"], Value::Null);
}

#[test]
fn current_rows_anomalies_and_closed_reason_codes() {
    let mut duplicate = binding("dup", "worker", "t-1");
    duplicate.root_message_id = "spaces/example/messages/dup2".to_owned();
    duplicate.opened_at_millis = 2_000;
    let tuple = ended(binding("tuple", "worker", "t-1"), "owner-end", Some(2_000));
    let mut strange = binding("strange", "worker", "t-1");
    strange.state = "paused".to_owned();
    let mut replaced = ended(binding("old", "worker", "t-1"), "replaced", Some(3_000));
    replaced.replaced_by = Some("spaces/example/threads/new".to_owned());
    replaced.superseded_by_thread_id = Some("spaces/example/threads/new".to_owned());
    let mut second_a = binding("a", "second", "t-1");
    second_a.opened_at_millis = 2_000;
    let mut active_b = binding("b", "worker", "t-1");
    active_b.opened_at_millis = 2_000;
    let document = ok(
        &[
            ended(binding("a", "first", "t-0"), "owner-end", Some(1_500)),
            ended(
                second_a,
                "cli-end:agent:secret-actor: operator words here",
                None,
            ),
            ended(binding("b", "first", "t-0"), "renamed", Some(1_500)),
            active_b,
            binding("dup", "worker", "t-1"),
            duplicate,
            tuple.clone(),
            tuple,
            strange,
            replaced,
        ],
        &[
            agent("coord", "t-coord", "running"),
            agent("worker", "t-1", "running"),
        ],
    );
    // Last ended in file order; a legacy row keeps its null time,
    // and the free-form reason closes to a code.
    let latest = row_of(&document, "a");
    assert_eq!(latest["stored_agent_name"], "second");
    assert_eq!(latest["ended_reason_code"], "cli_end");
    assert_eq!(latest["ended_at_millis"], Value::Null);
    assert_eq!(latest["health"], "ended");
    assert_eq!(latest["admission_route"]["kind"], "bridge_target");
    assert_eq!(row_of(&document, "b")["state"], "active", "active wins");
    assert_eq!(row_of(&document, "old")["ended_reason_code"], "replaced");
    assert_eq!(row_of(&document, "old")["ended_at_millis"], 3_000);
    assert_eq!(
        row_of(&document, "old")["superseded_by_thread_id"],
        "spaces/example/threads/new"
    );
    assert_eq!(row_of(&document, "old")["notice_pending"], true);
    let rows: Vec<_> = document["bindings"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["thread_id"].as_str().expect("thread").to_owned())
        .collect();
    assert_eq!(
        rows,
        [
            "spaces/example/threads/a",
            "spaces/example/threads/b",
            "spaces/example/threads/old"
        ],
        "an anomalous thread gets no guessed row"
    );
    let codes: Vec<_> = document["anomalies"]
        .as_array()
        .expect("anomalies")
        .iter()
        .map(|anomaly| {
            (
                anomaly["code"].as_str().expect("code").to_owned(),
                anomaly["thread_id"].as_str().expect("thread").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        codes,
        [
            (
                "duplicate_active_binding".to_owned(),
                "spaces/example/threads/dup".to_owned()
            ),
            (
                "duplicate_binding_tuple".to_owned(),
                "spaces/example/threads/tuple".to_owned()
            ),
            (
                "unknown_binding_state".to_owned(),
                "spaces/example/threads/strange".to_owned()
            ),
        ]
    );
    let printed = document.to_string();
    assert!(!printed.contains("secret-actor"), "actor leaked");
    assert!(!printed.contains("operator words"), "reason leaked");
    for (reason, code) in [
        (Some("owner-end"), "owner_end"),
        (Some("cli-end:owner-terminal"), "cli_end"),
        (Some("replaced"), "replaced"),
        (Some("renamed"), "renamed"),
        (Some("agent-stopped"), "agent_stopped"),
        (Some("rebound"), "rebound"),
        (Some("anything else at all"), "other"),
        (None, "other"),
    ] {
        assert_eq!(ended_reason_code(reason), code);
    }
}

fn request(thread: &str, phase: RequestPhase, settled: bool, admitted: u64) -> RequestFact {
    RequestFact {
        channel_id: "spaces/example".to_owned(),
        thread_id: format!("spaces/example/threads/{thread}"),
        phase,
        settled,
        admitted_at_millis: admitted,
    }
}

#[test]
fn request_terms_follow_chat_health_and_rows_need_not_sum() {
    let document = document(
        AS_OF,
        &bridge_config(),
        (
            true,
            Some(("old-coord".to_owned(), "coord".to_owned(), 42_000)),
        ),
        &[binding("a", "worker", "t-1")],
        &[
            // Exactly the stall bound: health's boundary is inclusive.
            request("a", RequestPhase::Pending, false, AS_OF - 60_000),
            request("a", RequestPhase::Submitting, false, AS_OF - 1_000),
            // Old and uncertain: undelivered and uncertain, not stalled.
            request("a", RequestPhase::DeliveryUncertain, false, 5_000),
            // Abandoned and delivered work counts in nothing.
            request("a", RequestPhase::DeliveryUncertain, true, 1_000),
            request("a", RequestPhase::Delivered, false, 2_000),
            // An unbound thread holds the oldest work of all.
            request("unbound", RequestPhase::Pending, false, 3_000),
        ],
        &registry_read(
            RegistryCompleteness::Ok,
            &[
                agent("coord", "t-coord", "running"),
                agent("worker", "t-1", "running"),
            ],
        ),
    );
    assert_eq!(document["bridge"]["requests"]["undelivered"], 4);
    assert_eq!(document["bridge"]["requests"]["stalled"], 2);
    assert_eq!(document["bridge"]["requests"]["uncertain"], 1);
    assert_eq!(
        document["bridge"]["requests"]["oldest_undelivered_at_millis"],
        3_000
    );
    assert_eq!(row_of(&document, "a")["requests"]["undelivered"], 3);
    assert_eq!(
        row_of(&document, "a")["requests"]["oldest_undelivered_at_millis"],
        5_000
    );
    assert_eq!(document["bridge"]["repoint"]["pending"], true);
    assert_eq!(
        document["bridge"]["repoint"]["last"]["from_agent"],
        "old-coord"
    );
    assert_eq!(document["bridge"]["repoint"]["last"]["to_agent"], "coord");
    assert_eq!(document["bridge"]["repoint"]["last"]["at_millis"], 42_000);
    assert_eq!(document["schema"], BINDING_HEALTH_SCHEMA);
    assert_eq!(document["as_of_millis"], AS_OF);
}

#[test]
fn revision_excludes_as_of_changes_at_the_stalled_bound_and_ids_cannot_be_forged() {
    let bindings = [binding("a", "worker", "t-1")];
    let agents = [
        agent("coord", "t-coord", "running"),
        agent("worker", "t-1", "running"),
    ];
    let first = document(
        AS_OF,
        &bridge_config(),
        (false, None),
        &bindings,
        &[],
        &registry_read(RegistryCompleteness::Ok, &agents),
    );
    let later = document(
        AS_OF + 30_000,
        &bridge_config(),
        (false, None),
        &bindings,
        &[],
        &registry_read(RegistryCompleteness::Ok, &agents),
    );
    assert_eq!(first["revision"], later["revision"]);
    assert!(first["revision"]
        .as_str()
        .expect("revision")
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64));
    let stopped = ok(
        &bindings,
        &[
            agent("coord", "t-coord", "running"),
            agent("worker", "t-1", "stopped"),
        ],
    );
    assert_ne!(first["revision"], stopped["revision"]);
    // The revision excludes `as_of_millis` itself, not the facts
    // read at that time: one waiting request keeps its revision
    // until the inclusive stalled bound, and crossing that bound
    // changes it with no durable write in between, so the next
    // check publishes the stalled fact instead of waiting for a
    // heartbeat a revision reader would skip.
    let waiting = [request("a", RequestPhase::Pending, false, AS_OF - 30_000)];
    let at = |as_of: u64| {
        document(
            as_of,
            &bridge_config(),
            (false, None),
            &bindings,
            &waiting,
            &registry_read(RegistryCompleteness::Ok, &agents),
        )
    };
    let before = at(AS_OF);
    let just_before = at(AS_OF + 29_999);
    let at_bound = at(AS_OF + 30_000);
    assert_eq!(before["bridge"]["requests"]["stalled"], 0);
    assert_eq!(before["revision"], just_before["revision"]);
    assert_eq!(at_bound["bridge"]["requests"]["stalled"], 1);
    assert_eq!(at_bound["bridge"]["requests"]["undelivered"], 1);
    assert_ne!(before["revision"], at_bound["revision"]);
    // Length prefixes: moving a separator between ids changes the id.
    let mut left = binding("a", "worker", "t-1");
    left.channel_id = "a/b".to_owned();
    left.thread_id = "c".to_owned();
    let mut right = left.clone();
    right.channel_id = "a".to_owned();
    right.thread_id = "b/c".to_owned();
    assert_ne!(binding_id(&left), binding_id(&right));
    assert_eq!(binding_id(&left), binding_id(&left.clone()));
}

fn write_record(registry: &Path, name: &str, record: Value) {
    let dir = registry.join("agents").join(name);
    fs::create_dir_all(&dir).expect("agent dir");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("private dir");
    let path = dir.join("agent.json");
    fs::write(&path, record.to_string()).expect("record");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private record");
}

fn write_agent(registry: &Path, name: &str, token: &str, lifecycle: &str) {
    write_record(
        registry,
        name,
        json!({"schema": 1, "name": name, "token": token, "harness": "claude",
               "cwd": "/tmp", "created_at": 0, "lifecycle": lifecycle, "arguments": []}),
    );
}

/// One rename alias on disk, in the shape a rename writes.
/// `expires` is unix seconds, as the record carries it; `AS_OF`
/// is 1,000 of them.
fn write_alias(registry: &Path, old: &str, new: &str, token: &str, expires: f64) -> PathBuf {
    let dir = registry.join("aliases");
    fs::create_dir_all(&dir).expect("aliases");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("private dir");
    let path = dir.join(format!("{old}.json"));
    fs::write(
        &path,
        json!({"schema": "agentctl-alias/v1", "old": old, "new": new, "token": token,
               "created": 0, "expires": expires})
        .to_string(),
    )
    .expect("alias");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private alias");
    path
}

fn target_of(document: &Value) -> &Value {
    &document["bridge"]["target"]
}

/// One bridge and registry on disk. The config target is
/// `coordinator` in `spaces/example`, as `tests::config` has it.
fn bridge(name: &str) -> (PathBuf, BridgeState, PathBuf) {
    let root = temporary(name);
    let state = BridgeState::initialize(&root, config()).expect("initialize");
    let registry = temporary(&format!("{name}-registry"));
    fs::create_dir_all(registry.join("agents")).expect("agents");
    write_agent(&registry, "coordinator", "t-coord", "running");
    write_agent(&registry, "worker", "t-worker", "running");
    (root, state, registry)
}

#[test]
fn a_live_alias_target_reads_its_record_and_a_read_prunes_nothing() {
    // #3059 chat-bridge-down-alert prerequisite, the #3057
    // vibe-talk-binding-health producer slice: `chat run` and
    // `chat health` resolve a kept old name, so binding health
    // must not call that live bridge missing.
    let (root, state, registry) = bridge("binding-health-alias");
    state
        .save_thread_bindings(&[ended(
            binding("a", "worker", "t-worker"),
            "owner-end",
            Some(2_000),
        )])
        .expect("bindings");
    fs::remove_dir_all(registry.join("agents/coordinator")).expect("renamed away");
    write_agent(&registry, "renamed-coord", "t-coord", "running");
    let alias = write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        1_001.0,
    );
    let read = |as_of: u64| {
        state
            .binding_health_document(&registry, Some(as_of))
            .expect("document")
    };
    let live = read(AS_OF);
    assert_eq!(live["bridge"]["registry_status"], "ok");
    assert_eq!(target_of(&live)["agent_name"], "coordinator");
    assert_eq!(target_of(&live)["health"], "running");
    assert_eq!(target_of(&live)["lifecycle"], "running");
    assert_eq!(
        row_of(&live, "a")["admission_route"]["kind"],
        "bridge_target"
    );
    assert_eq!(
        row_of(&live, "a")["admission_route"]["agent_name"],
        "coordinator",
        "the route stays the configured name too"
    );
    let printed = live.to_string();
    assert!(
        !printed.contains("renamed-coord"),
        "no current target name rides in v1: {printed}"
    );
    assert!(!printed.contains("t-coord"), "alias token leaked");
    // Expiry is judged at the document's own time, and the expiry
    // instant itself is expired, as the resolving walk has it.
    // That walk prunes the alias there; a health read writes
    // nothing, so the file stands byte for byte.
    let bytes = fs::read(&alias).expect("alias bytes");
    let expired = read(AS_OF + 1_000);
    assert_eq!(target_of(&expired)["health"], "missing");
    assert_eq!(target_of(&expired)["lifecycle"], Value::Null);
    assert_ne!(
        live["revision"], expired["revision"],
        "an alias expiring is a changed fact"
    );
    assert_eq!(fs::read(&alias).expect("alias stands"), bytes);
    // Not running is the aliased record's state, not missing.
    write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    write_agent(&registry, "renamed-coord", "t-coord", "stopped");
    let stopped = read(AS_OF);
    assert_eq!(target_of(&stopped)["health"], "not_running");
    assert_eq!(target_of(&stopped)["lifecycle"], "stopped");
    // A chained alias keeping one token reaches the same record.
    write_alias(&registry, "coordinator", "middle-coord", "t-coord", 2_000.0);
    write_alias(
        &registry,
        "middle-coord",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    write_agent(&registry, "renamed-coord", "t-coord", "starting");
    let chained = read(AS_OF);
    assert_eq!(target_of(&chained)["health"], "running");
    assert_eq!(target_of(&chained)["lifecycle"], "starting");
    // A registered target is never followed: its own record
    // stands, however live an alias beside it looks.
    write_agent(&registry, "coordinator", "t-reused", "stopped");
    let registered = read(AS_OF);
    assert_eq!(target_of(&registered)["health"], "not_running");
    assert_eq!(target_of(&registered)["lifecycle"], "stopped");
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn an_expired_or_broken_alias_keeps_missing_or_unknown() {
    let (root, state, registry) = bridge("binding-health-alias-broken");
    fs::remove_dir_all(registry.join("agents/coordinator")).expect("renamed away");
    // The end record answers to `t-old` as a former token only.
    write_record(
        &registry,
        "renamed-coord",
        json!({"schema": 1, "name": "renamed-coord", "token": "t-coord",
               "harness": "claude", "cwd": "/tmp", "created_at": 0,
               "lifecycle": "running", "arguments": [],
               "former_tokens": ["t-old"]}),
    );
    let read = || {
        state
            .binding_health_document(&registry, Some(AS_OF))
            .expect("document")
    };
    let health = |document: &Value| target_of(document)["health"].clone();
    // A replaced or revived generation: the alias token is not
    // the end record's current token, former or not.
    write_alias(&registry, "coordinator", "renamed-coord", "t-old", 2_000.0);
    assert_eq!(health(&read()), "missing");
    // A chain that changes generation token proves nothing.
    write_alias(&registry, "coordinator", "middle-coord", "t-coord", 2_000.0);
    write_alias(
        &registry,
        "middle-coord",
        "renamed-coord",
        "t-other",
        2_000.0,
    );
    assert_eq!(health(&read()), "missing");
    // An alias that cannot be read is broken, not a chain ending
    // at its name: the chain below reaches the renamed record,
    // and only its unreadable alias stands in the way. Alias
    // trouble is no completeness either: the records all read,
    // so the status stays ok.
    fs::remove_file(registry.join("aliases/middle-coord.json")).expect("drop middle");
    write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    let unreadable = registry.join("aliases/renamed-coord.json");
    fs::write(&unreadable, "{").expect("corrupt alias");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).expect("private");
    let corrupt = read();
    assert_eq!(corrupt["bridge"]["registry_status"], "ok");
    assert_eq!(health(&corrupt), "missing");
    fs::remove_file(&unreadable).expect("drop corrupt alias");
    // A chain ending at nobody, and one back to the target.
    write_alias(&registry, "coordinator", "absent-coord", "t-coord", 2_000.0);
    assert_eq!(health(&read()), "missing");
    write_alias(&registry, "coordinator", "middle-coord", "t-coord", 2_000.0);
    write_alias(&registry, "middle-coord", "coordinator", "t-coord", 2_000.0);
    assert_eq!(health(&read()), "missing");
    // The shared chain bound: eight alias records reach the
    // record, as the resolving walk reaches it, and nine do not.
    fs::remove_dir_all(registry.join("aliases")).expect("drop aliases");
    let mut from = "coordinator".to_owned();
    for hop in 1..=7 {
        let to = format!("hop-{hop}");
        write_alias(&registry, &from, &to, "t-coord", 2_000.0);
        from = to;
    }
    write_alias(&registry, &from, "renamed-coord", "t-coord", 2_000.0);
    assert_eq!(health(&read()), "running");
    write_alias(&registry, &from, "hop-8", "t-coord", 2_000.0);
    write_alias(&registry, "hop-8", "renamed-coord", "t-coord", 2_000.0);
    assert_eq!(health(&read()), "missing");
    // A partial read that can read the end record still proves
    // it; a corrupt record elsewhere is not a dead bridge.
    fs::remove_dir_all(registry.join("aliases")).expect("drop aliases");
    write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    write_record(&registry, "broken", json!({"schema": 1, "name": "broken"}));
    let partial = read();
    assert_eq!(partial["bridge"]["registry_status"], "partial");
    assert_eq!(health(&partial), "running");
    // Expired on that partial read is unknown, never missing,
    // and the expired file still stands byte for byte.
    let alias = write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        1_000.0,
    );
    let bytes = fs::read(&alias).expect("alias bytes");
    assert_eq!(health(&read()), "unknown");
    assert_eq!(fs::read(&alias).expect("alias stands"), bytes);
    // A partial read that cannot read the end record stays
    // unknown, however live the alias looks.
    write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    write_record(
        &registry,
        "renamed-coord",
        json!({"schema": 1, "name": "renamed-coord"}),
    );
    assert_eq!(health(&read()), "unknown");
    // A registered target whose own record did not read is not
    // followed either: unknown, never the alias record's state.
    write_agent(&registry, "renamed-coord", "t-coord", "running");
    write_record(
        &registry,
        "coordinator",
        json!({"schema": 1, "name": "coordinator"}),
    );
    let corrupt_target = read();
    assert_eq!(corrupt_target["bridge"]["registry_status"], "partial");
    assert_eq!(health(&corrupt_target), "unknown");
    // An unavailable registry reads no alias at all, with the
    // live alias and its running record still on disk.
    fs::remove_dir_all(registry.join("agents/coordinator")).expect("drop target");
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o755)).expect("loose registry");
    let unavailable = read();
    assert_eq!(unavailable["bridge"]["registry_status"], "unavailable");
    assert_eq!(health(&unavailable), "unknown");
    assert_eq!(target_of(&unavailable)["lifecycle"], Value::Null);
    assert!(alias.exists(), "no read removed the alias file");
    fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).expect("private again");
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn published_and_fresh_documents_agree_and_nothing_private_rides() {
    let (root, state, registry) = bridge("binding-health-publish");
    let keys: Vec<String> = [1, 2]
        .iter()
        .map(|&index| {
            state
                .admit_batch(&indexed_delivery(index, index))
                .expect("admission")
                .new_request_keys
                .into_iter()
                .next()
                .expect("key")
        })
        .collect();
    // Secrets in every store the snapshot reads: request text and
    // error, binding token and reason, repoint actor and keys.
    let mut first = state.read_request(&keys[0]).expect("request");
    first.message.text = "secret message words".to_owned();
    first.delivery_error = Some("secret delivery error".to_owned());
    first.admitted_at_millis = 4_000;
    write_document(&state.request_path(&keys[0]), &first).expect("rewrite request");
    let mut second = state.read_request(&keys[1]).expect("request");
    second.phase = RequestPhase::DeliveryUncertain;
    second.admitted_at_millis = 5_000;
    write_document(&state.request_path(&keys[1]), &second).expect("rewrite request");
    state
        .save_thread_bindings(&[
            binding("1", "worker", "t-worker"),
            ended(
                binding("gone", "worker", "t-worker"),
                "cli-end:agent:secret-actor: operator words",
                Some(6_000),
            ),
        ])
        .expect("bindings");
    write_document(
        &root.join("target.json"),
        &json!({
            "version": 1,
            "request": {"generation": 3, "agent_name": "worker",
                        "previous_agent": "coordinator",
                        "requested_by": "secret-requester", "requested_at_millis": 9_000},
            "applied": [
                {"generation": 1, "agent_name": "coordinator", "previous_agent": "earlier-coord",
                 "requested_by": "secret-requester", "requested_at_millis": 1_000,
                 "applied_at_millis": 2_000, "applied_by": "service",
                 "moved": [keys[0].clone()]},
                {"generation": 2, "agent_name": "worker", "previous_agent": "coordinator",
                 "requested_by": "secret-requester", "requested_at_millis": 3_000,
                 "applied_at_millis": 4_000, "applied_by": "service",
                 "refused": "secret refusal words"}
            ]
        }),
    )
    .expect("target");
    let mut publisher = BindingHealthPublisher::new(None);
    assert!(publisher
        .tick(&state, &registry, Instant::now(), Some(AS_OF), false)
        .expect("publish"));
    let published: Value =
        serde_json::from_slice(&fs::read(root.join(BINDING_HEALTH_FILE)).expect("published file"))
            .expect("JSON");
    let mut fresh = state
        .binding_health_document(&registry, Some(AS_OF + 1_000))
        .expect("fresh");
    fresh["as_of_millis"] = json!(AS_OF);
    assert_eq!(published, fresh, "one read model, apart from time");
    assert_eq!(published["bridge"]["repoint"]["pending"], true);
    assert_eq!(
        published["bridge"]["repoint"]["last"]["from_agent"], "earlier-coord",
        "a refused outcome repointed nothing"
    );
    assert_eq!(published["bridge"]["requests"]["undelivered"], 2);
    assert_eq!(published["bridge"]["requests"]["stalled"], 1);
    assert_eq!(published["bridge"]["requests"]["uncertain"], 1);
    assert_eq!(row_of(&published, "1")["requests"]["undelivered"], 1);
    let printed = fs::read_to_string(root.join(BINDING_HEALTH_FILE)).expect("file text");
    for secret in [
        "secret message words",
        "secret delivery error",
        "secret-actor",
        "operator words",
        "secret-requester",
        "secret refusal words",
        "t-worker",
        "t-coord",
        &keys[0],
        &keys[1],
        &root.display().to_string(),
        &registry.display().to_string(),
    ] {
        assert!(!printed.contains(secret), "{secret:?} leaked into the file");
    }
    // A failed read keeps the good file byte for byte.
    fs::write(root.join("thread-bindings.json"), "{").expect("corrupt bindings");
    assert!(publisher
        .tick(
            &state,
            &registry,
            Instant::now(),
            Some(AS_OF + 60_000),
            true
        )
        .is_err());
    assert_eq!(
        fs::read_to_string(root.join(BINDING_HEALTH_FILE)).expect("file stands"),
        printed
    );
    assert!(state
        .binding_health_document(&registry, Some(AS_OF))
        .is_err());
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn the_publisher_checks_changes_and_heartbeats_on_loop_progress() {
    let (root, state, registry) = bridge("binding-health-heartbeat");
    state
        .save_thread_bindings(&[binding("a", "worker", "t-worker")])
        .expect("bindings");
    let start = Instant::now();
    let mut publisher = BindingHealthPublisher::new(None);
    let file = |root: &Path| -> Value {
        serde_json::from_slice(&fs::read(root.join(BINDING_HEALTH_FILE)).expect("file"))
            .expect("JSON")
    };
    assert!(publisher
        .tick(&state, &registry, start, Some(AS_OF), false)
        .expect("first"));
    assert_eq!(file(&root)["as_of_millis"], AS_OF);
    // Inside the check interval nothing recomputes, change or not.
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(!publisher
        .tick(
            &state,
            &registry,
            start + Duration::from_secs(5),
            Some(AS_OF + 5_000),
            false
        )
        .expect("too soon"));
    assert_eq!(row_of(&file(&root), "a")["health"], "running");
    // The next check sees the other process's registry edit.
    assert!(publisher
        .tick(
            &state,
            &registry,
            start + BINDING_HEALTH_CHECK_INTERVAL,
            Some(AS_OF + 10_000),
            false
        )
        .expect("change"));
    assert_eq!(row_of(&file(&root), "a")["health"], "not_running");
    // Unchanged inside the heartbeat: checked, not rewritten.
    assert!(publisher
        .tick(
            &state,
            &registry,
            start + Duration::from_secs(20),
            Some(AS_OF + 20_000),
            false
        )
        .expect("unchanged"));
    assert_eq!(file(&root)["as_of_millis"], AS_OF + 10_000);
    // The heartbeat advances freshness without a revision change.
    let revision = file(&root)["revision"].clone();
    assert!(publisher
        .tick(
            &state,
            &registry,
            start + BINDING_HEALTH_CHECK_INTERVAL + BINDING_HEALTH_HEARTBEAT,
            Some(AS_OF + 40_000),
            false,
        )
        .expect("heartbeat"));
    assert_eq!(file(&root)["as_of_millis"], AS_OF + 40_000);
    assert_eq!(file(&root)["revision"], revision);
    // A final check long past the heartbeat writes no fresh clock
    // for an unchanged revision, and does write a changed one.
    assert!(publisher
        .tick(
            &state,
            &registry,
            start + Duration::from_secs(300),
            Some(AS_OF + 300_000),
            true,
        )
        .expect("final unchanged"));
    assert_eq!(file(&root)["as_of_millis"], AS_OF + 40_000);
    write_agent(&registry, "worker", "t-worker", "running");
    assert!(publisher
        .tick(
            &state,
            &registry,
            start + Duration::from_secs(301),
            Some(AS_OF + 301_000),
            true,
        )
        .expect("final changed"));
    assert_eq!(file(&root)["as_of_millis"], AS_OF + 301_000);
    // A busy state lock defers the loop publisher at once; it
    // never waits behind a bind or an admission batch.
    let held = state.lock_state().expect("hold state lock");
    assert!(!publisher
        .tick(
            &state,
            &registry,
            start + Duration::from_secs(400),
            Some(AS_OF + 400_000),
            true,
        )
        .expect("deferred, not blocked"));
    drop(held);
    // A complete empty registry on disk proves missing, and
    // admission's empty-snapshot route stands.
    let empty = registry.join("empty");
    fs::create_dir(&empty).expect("empty registry");
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o700)).expect("private");
    let document = state
        .binding_health_document(&empty, Some(AS_OF))
        .expect("empty");
    assert_eq!(document["bridge"]["registry_status"], "ok");
    assert_eq!(row_of(&document, "a")["health"], "missing");
    assert_eq!(
        row_of(&document, "a")["admission_route"]["kind"],
        "bound_agent"
    );
    // Unreadable former-token evidence is partial, never missing.
    write_record(
        &registry,
        "worker",
        json!({"schema": 1, "name": "worker", "token": "t-worker", "harness": "claude",
               "cwd": "/tmp", "created_at": 0, "lifecycle": "running", "arguments": [],
               "former_tokens": "not-a-list"}),
    );
    let partial = state
        .binding_health_document(&registry, Some(AS_OF))
        .expect("partial");
    assert_eq!(partial["bridge"]["registry_status"], "partial");
    assert_eq!(row_of(&partial, "a")["resolution"]["status"], "resolved");
    // A corrupt record makes the read partial; an absent registry
    // is unavailable, never an empty fleet.
    write_record(&registry, "broken", json!({"schema": 1, "name": "broken"}));
    let partial = state
        .binding_health_document(&registry, Some(AS_OF))
        .expect("partial");
    assert_eq!(partial["bridge"]["registry_status"], "partial");
    let absent = state
        .binding_health_document(&registry.join("no-such-registry"), Some(AS_OF))
        .expect("unavailable is data");
    assert_eq!(absent["bridge"]["registry_status"], "unavailable");
    assert_eq!(row_of(&absent, "a")["health"], "unknown");
    // Corrupt repoint and request records refuse the document.
    fs::write(root.join("target.json"), "{").expect("corrupt repoint");
    fs::set_permissions(root.join("target.json"), fs::Permissions::from_mode(0o600))
        .expect("private");
    assert!(state
        .binding_health_document(&registry, Some(AS_OF))
        .is_err());
    fs::remove_file(root.join("target.json")).expect("drop repoint");
    let corrupt = root
        .join("requests")
        .join(format!("{}.json", "0".repeat(64)));
    fs::write(&corrupt, "{").expect("corrupt request");
    fs::set_permissions(&corrupt, fs::Permissions::from_mode(0o600)).expect("private");
    assert!(state
        .binding_health_document(&registry, Some(AS_OF))
        .is_err());
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn endings_stamp_advisory_history_once_in_the_same_write() {
    let (root, state, registry) = bridge("binding-health-endings");
    state
        .save_thread_bindings(&[
            binding("a", "worker", "t-worker"),
            binding("b", "worker", "t-worker"),
        ])
        .expect("bindings");
    let rows = state.thread_bindings().expect("rows");
    let notice = BangPost::new(
        "00000000-0000-4000-8000-000000000001".to_owned(),
        rows[0].channel_id.clone(),
        rows[0].thread_id.clone(),
        "[agentctl] ended".to_owned(),
        &binding_notice_context(Some(&rows[0])),
    );
    assert!(state
        .end_binding(&rows[0], "cli-end:owner-terminal", notice.clone())
        .expect("end"));
    let ended_at = state.thread_bindings().expect("rows")[0]
        .ended_at_millis
        .expect("ended time stamped");
    assert!(ended_at > 0);
    assert!(!state
        .end_binding(&rows[0], "cli-end:owner-terminal", notice)
        .expect("rerun ends nothing"));
    assert_eq!(
        state.thread_bindings().expect("rows")[0].ended_at_millis,
        Some(ended_at),
        "a rerun never restamps"
    );
    // Rename end stamps too, and its deterministic rerun stands.
    let targets = [RenameBindingTarget::of(&rows[1])];
    state
        .apply_rename_bindings(
            &["t-worker".to_owned()],
            "worker",
            "renamed-worker",
            RenameBindingsAction::End,
            "0123456789abcdef0123456789abcdef",
            Some(&targets),
        )
        .expect("rename end");
    let renamed_at = state.thread_bindings().expect("rows")[1]
        .ended_at_millis
        .expect("rename time stamped");
    state
        .apply_rename_bindings(
            &["t-worker".to_owned()],
            "worker",
            "renamed-worker",
            RenameBindingsAction::End,
            "0123456789abcdef0123456789abcdef",
            Some(&targets),
        )
        .expect("rename rerun");
    assert_eq!(
        state.thread_bindings().expect("rows")[1].ended_at_millis,
        Some(renamed_at)
    );
    // Replacement keeps the superseded thread beside the notice
    // source, so clearing the source later loses no history.
    let mut rows = vec![binding("old", "worker", "t-worker")];
    end_replaced_bindings(
        &mut rows,
        &[(
            "spaces/example/threads/old".to_owned(),
            "spaces/example/messages/old".to_owned(),
            "spaces/example/threads/new".to_owned(),
            "spaces/example/messages/new".to_owned(),
            "notice body".to_owned(),
        )],
        false,
    );
    assert!(rows[0].ended_at_millis.is_some());
    assert_eq!(
        rows[0].superseded_by_thread_id.as_deref(),
        Some("spaces/example/threads/new")
    );
    rows[0].replaced_by = None;
    rows[0].replaced_notice_body = None;
    let document = ok(&rows, &[agent("worker", "t-worker", "running")]);
    assert_eq!(
        row_of(&document, "old")["superseded_by_thread_id"],
        "spaces/example/threads/new",
        "history stands after the notice"
    );
    assert_eq!(row_of(&document, "old")["notice_pending"], false);
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn a_full_request_population_fits_the_check_interval_and_a_small_file() {
    // The heartbeat bound at the retained-request caps: every
    // request a bridge may hold (`MAX_REQUESTS`), sized so their
    // records also come near the 128 MiB retained-bytes cap, plus
    // 300 registry records with 32 former tokens each, 1,000
    // current bindings, and 4,000 ended history rows. The 160 KiB
    // message-text cap cannot meet the count cap, because the
    // bytes cap binds first; history and the registry have no cap
    // of their own, so those two are a stated scale, not a worst
    // case. The delivery scan already reads this same request
    // population under the same shared state lock every 10
    // seconds. One health compute, that locked scan included,
    // must leave a real margin inside its check interval rather
    // than merely fitting it, in the release gate: measured
    // 0.21 seconds at this scale, bounded here at a fifth of the
    // interval so a compute that could dominate the loop or hold
    // exclusive writers out repeatedly does not pass.
    //
    // The margin reads this thread's CPU time, because the
    // compute is one thread reading, parsing, and hashing, so
    // its user and system CPU is its work while wall time also
    // counts how long a loaded host kept it waiting. Nightly
    // 51048364466 made that distinction decisive: the same
    // fixture took 2.47 seconds of wall on a four-CPU runner
    // carrying many unboxed steps at once. Wall time still gets
    // the whole interval as a backstop, since a CPU clock never
    // fires while a thread blocks, and a compute that started
    // waiting on something slow would hold the snapshot just as
    // surely as one that burned the interval. That timing is the
    // shipped release profile's; a debug build keeps the count,
    // rows, and file size at small text, because unoptimised
    // hashing and JSON prove nothing about the loop a bridge
    // runs. The derived file stays a display file, not a state copy.
    fn thread_cpu() -> Duration {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a valid, writable timespec for the duration of the call.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
        assert_eq!(rc, 0, "CLOCK_THREAD_CPUTIME_ID is readable");
        Duration::new(
            u64::try_from(now.tv_sec).expect("CPU seconds"),
            u32::try_from(now.tv_nsec).expect("CPU nanoseconds"),
        )
    }
    #[cfg(not(debug_assertions))]
    let (text_bytes, cpu_bound) = (60 * 1_024, BINDING_HEALTH_CHECK_INTERVAL / 5);
    #[cfg(debug_assertions)]
    let (text_bytes, cpu_bound) = (4 * 1_024, BINDING_HEALTH_CHECK_INTERVAL);
    let (root, state, registry) = bridge("binding-health-large");
    for index in 0..300 {
        let name = format!("agent-{index:03}");
        write_record(
            &registry,
            &name,
            json!({"schema": 1, "name": name, "token": format!("t-{index:03}"),
                   "harness": "claude", "cwd": "/tmp", "created_at": 0,
                   "lifecycle": "running", "arguments": [],
                   "former_tokens": (0..32).map(|n| format!("t-{index:03}-{n}"))
                       .collect::<Vec<_>>()}),
        );
    }
    let mut bindings: Vec<_> = (0..4_000)
        .map(|index| {
            let mut old = binding(&format!("thread-{}", index % 1_000), "agent-000", "t-000");
            old.root_message_id = format!("spaces/example/messages/history-{index}");
            old.opened_at_millis = 100 + u64::try_from(index).expect("index");
            ended(old, "owner-end", Some(2_000))
        })
        .collect();
    bindings.extend((0..1_000).map(|index| {
        binding(
            &format!("thread-{index}"),
            &format!("agent-{:03}", index % 300),
            &format!("t-{:03}", index % 300),
        )
    }));
    state.save_thread_bindings(&bindings).expect("bindings");
    let key = state
        .admit_batch(&indexed_delivery(1, 1))
        .expect("one real admission")
        .new_request_keys
        .into_iter()
        .next()
        .expect("key");
    let template = state.read_request(&key).expect("template request");
    let text = "x".repeat(text_bytes);
    let mut request_bytes = 0_u64;
    for index in 0..MAX_REQUESTS {
        let mut record = template.clone();
        record.message.message_id = format!("spaces/example/messages/large-{index}");
        record.message.thread_id = format!("spaces/example/threads/thread-{}", index % 1_000);
        record.message.text.clone_from(&text);
        record.admitted_at_millis = 4_000;
        record.key = message_key(&record.message).expect("key");
        record.delivery_message_id = format!("chat-{}", record.key);
        let path = state.request_path(&record.key);
        let encoded = serde_json::to_vec(&record).expect("record JSON");
        request_bytes += u64::try_from(encoded.len()).expect("record bytes");
        fs::write(&path, encoded).expect("request file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private");
    }
    // The admitted template would be the 2,049th retained request.
    fs::remove_file(state.request_path(&key)).expect("drop template");
    if !cfg!(debug_assertions) {
        assert!(
            request_bytes > MAX_REQUEST_BYTES * 9 / 10 && request_bytes <= MAX_REQUEST_BYTES,
            "fixture holds {request_bytes} of {MAX_REQUEST_BYTES} retained request bytes"
        );
    }
    let started = Instant::now();
    let cpu_started = thread_cpu();
    let document = state
        .binding_health_document(&registry, Some(AS_OF))
        .expect("large document");
    let cpu = thread_cpu() - cpu_started;
    let elapsed = started.elapsed();
    assert_eq!(document["bridge"]["requests"]["undelivered"], 2_048);
    assert_eq!(document["bindings"].as_array().expect("rows").len(), 1_000);
    eprintln!(
        "binding-health large fixture: {request_bytes} request bytes, one compute \
         {cpu:?} of CPU in {elapsed:?} of wall"
    );
    assert!(
        cpu < cpu_bound,
        "one compute took {cpu:?} of CPU ({elapsed:?} of wall), bound {cpu_bound:?} \
         inside a 10 second check interval"
    );
    assert!(
        elapsed < BINDING_HEALTH_CHECK_INTERVAL,
        "one compute blocked for {elapsed:?} of wall ({cpu:?} of CPU), the whole \
         10 second check interval"
    );
    let encoded = serde_json::to_vec_pretty(&document).expect("encoded");
    assert!(
        encoded.len() < 2 * 1_024 * 1_024,
        "published file would be {} bytes",
        encoded.len()
    );
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

#[test]
fn the_route_is_admissions_own_answer_on_a_complete_registry() {
    // No shared resolver was extracted, so tab order cannot move;
    // this differential is what keeps the narrow read honest
    // against `resolve_bound_target` itself.
    let mut early = agent("aaa", "t-aaa", "stopped");
    early.former_tokens = vec!["t-shared".to_owned()];
    let agents = vec![
        early,
        agent("coord", "t-coord", "running"),
        agent("worker", "t-1", "stopped"),
        agent("zzz", "t-shared", "running"),
    ];
    let bang_agents: Vec<bang::BangAgent> = agents
        .iter()
        .map(|agent| bang::BangAgent {
            name: agent.name.clone(),
            token: agent.token.clone(),
            lifecycle: agent.lifecycle.clone(),
            harness: "claude".to_owned(),
            model: "fixture".to_owned(),
            model_override: None,
            profile: None,
            record_role: None,
            cwd: None,
            pane_id: None,
            created_at: None,
            managed_by: None,
            managed_by_malformed: false,
            created_by: None,
            former_tokens: agent.former_tokens.clone(),
            pinned: false,
            pinned_source: "none".to_owned(),
            pinned_explicit: None,
            parent: None,
            purpose: None,
        })
        .collect();
    let bindings = [
        binding("a", "old-name", "t-1"),
        binding("b", "worker", "t-gone"),
        binding("c", "legacy", ""),
        binding("d", "whoever", "t-shared"),
    ];
    for (agents, bang_agents) in [(&agents, &bang_agents), (&Vec::new(), &Vec::new())] {
        let document = ok(&bindings, agents);
        for (index, binding) in bindings.iter().enumerate() {
            let expected = resolve_bound_target(binding, bang_agents)
                .map_or_else(|| "coord".to_owned(), |(name, _token)| name);
            let thread = ["a", "b", "c", "d"][index];
            assert_eq!(
                row_of(&document, thread)["admission_route"]["agent_name"],
                expected,
                "{thread} with {} records",
                agents.len()
            );
        }
    }
}

#[test]
fn the_schema_keys_are_frozen_and_durable_gates_route() {
    let agents = [
        agent("coord", "t-coord", "running"),
        agent("worker", "t-1", "running"),
    ];
    let document = ok(&[binding("a", "worker", "t-1")], &agents);
    fn keys(value: &Value) -> Vec<&str> {
        let mut keys: Vec<_> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }
    assert_eq!(
        keys(&document),
        [
            "anomalies",
            "as_of_millis",
            "bindings",
            "bridge",
            "revision",
            "schema"
        ]
    );
    assert_eq!(
        keys(&document["bridge"]),
        [
            "channel_ids",
            "registry_status",
            "repoint",
            "requests",
            "target"
        ]
    );
    assert_eq!(
        keys(&document["bridge"]["target"]),
        ["agent_name", "health", "lifecycle"]
    );
    assert_eq!(keys(&document["bridge"]["repoint"]), ["last", "pending"]);
    assert_eq!(
        keys(&document["bridge"]["requests"]),
        [
            "oldest_undelivered_at_millis",
            "stalled",
            "uncertain",
            "undelivered"
        ]
    );
    let row = row_of(&document, "a");
    assert_eq!(
        keys(row),
        [
            "admission_route",
            "binding_id",
            "channel_id",
            "ended_at_millis",
            "ended_reason_code",
            "generation",
            "health",
            "notice_pending",
            "opened_at_millis",
            "requests",
            "resolution",
            "root_message_id",
            "state",
            "stored_agent_name",
            "superseded_by_thread_id",
            "thread_id",
        ]
    );
    assert_eq!(
        keys(&row["resolution"]),
        ["current_agent_name", "lifecycle", "status", "via"]
    );
    assert_eq!(keys(&row["admission_route"]), ["agent_name", "kind"]);
    assert_eq!(
        keys(&row["requests"]),
        ["oldest_undelivered_at_millis", "undelivered"]
    );

    let gated = |config: &BridgeConfiguration, binding: &bang::ThreadBinding| {
        super::document(
            AS_OF,
            config,
            (false, None),
            std::slice::from_ref(binding),
            &[],
            &registry_read(RegistryCompleteness::Ok, &agents),
        )
    };
    let mut off = bridge_config();
    off.outbound_enabled = false;
    assert_eq!(
        gated(&off, &binding("a", "worker", "t-1"))["bindings"][0]["admission_route"]["kind"],
        "bridge_target",
        "outbound off never routes a binding"
    );
    let mut elsewhere = binding("a", "worker", "t-1");
    elsewhere.channel_id = "spaces/other".to_owned();
    assert_eq!(
        gated(&bridge_config(), &elsewhere)["bindings"][0]["admission_route"]["kind"],
        "unknown",
        "an unconfigured channel admits no owner message"
    );
    let mut relay = bridge_config();
    relay.relay_channels = vec![RelayChannelConfig {
        channel: "spaces/example".to_owned(),
        peer_senders: BTreeMap::new(),
        command: vec!["relay".to_owned()],
        unknown: Default::default(),
    }];
    assert_eq!(
        gated(&relay, &binding("a", "worker", "t-1"))["bindings"][0]["admission_route"]["kind"],
        "unknown",
        "a relay channel is not an owner channel"
    );
    // Old tuple damage beside a clear current row: anomaly and row.
    let tuple = ended(binding("a", "worker", "t-1"), "owner-end", Some(2_000));
    let mut current = binding("a", "worker", "t-1");
    current.opened_at_millis = 3_000;
    current.root_message_id = "spaces/example/messages/a2".to_owned();
    let document = ok(&[tuple.clone(), tuple, current], &agents);
    assert_eq!(document["bindings"].as_array().expect("rows").len(), 1);
    assert_eq!(document["anomalies"][0]["code"], "duplicate_binding_tuple");
    assert_eq!(
        keys(&document["anomalies"][0]),
        ["channel_id", "code", "thread_id"]
    );
}

#[test]
fn the_bridge_down_reader_ignores_bad_bindings_and_names_a_bad_ack() {
    // #3059: bad bindings must not hide old work, and an unreadable
    // silence file is no acknowledgement, said as a fact. Binding
    // health and the watcher read target truth from the same
    // snapshot and lifecycle rule; `chat health` may say more,
    // because it probes panes.
    let (root, state, registry) = bridge("bridge-down-reader");
    let document = state
        .binding_health_document(&registry, Some(AS_OF))
        .expect("document");
    let snapshot = crate::subagents::binding_registry_snapshot(&registry);
    let record = snapshot
        .record(&registry, "coordinator", AS_OF)
        .expect("record");
    assert_eq!(
        document["bridge"]["target"]["health"],
        lifecycle_health(&record.lifecycle)
    );
    fs::write(root.join("thread-bindings.json"), "{bad").expect("bindings");
    fs::write(root.join("owner-alarm-silence.json"), "{bad").expect("silence");
    let fact = bridge_alert_state(&root).expect("read").expect("lock free");
    assert_eq!(fact.target, "coordinator");
    assert!(fact.ack_unreadable && fact.acked_at_millis.is_none());
    assert!(!fact.runner_running);
    // The rebind assembly (#3058 chat-rebind-thread): with a live
    // alias standing, a `None` target reads the registered records
    // alone and follows nothing, a `Some` target follows it, and
    // the watcher's snapshot answers only when asked per target.
    fs::remove_dir_all(registry.join("agents/coordinator")).expect("renamed away");
    write_agent(&registry, "renamed-coord", "t-coord", "running");
    write_alias(
        &registry,
        "coordinator",
        "renamed-coord",
        "t-coord",
        2_000.0,
    );
    let alone = crate::subagents::binding_registry(&registry, None);
    assert!(
        alone.alias_target.is_none(),
        "None reads no alias, however live one stands"
    );
    assert!(alone.agents.iter().all(|agent| agent.name != "coordinator"));
    let followed = crate::subagents::binding_registry(&registry, Some(("coordinator", AS_OF)));
    assert_eq!(
        followed.alias_target.map(|agent| agent.name).as_deref(),
        Some("renamed-coord")
    );
    let snapshot = crate::subagents::binding_registry_snapshot(&registry);
    assert!(snapshot.alias_target.is_none());
    assert_eq!(
        snapshot
            .record(&registry, "coordinator", AS_OF)
            .map(|agent| agent.name)
            .as_deref(),
        Some("renamed-coord")
    );
}

/// #3060: one sink in `root` taking `kinds`, as its state
/// configures it. Delivery is not run here; the queue is read.
fn write_sink(root: &Path, kinds: Value) {
    let token = root.join("sink.token");
    fs::write(&token, "secret-token-1\n").expect("token");
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).expect("private token");
    let path = root.join(crate::chat_event_sink::SINKS_FILE);
    fs::write(
        &path,
        json!({"version": 1, "sinks": [
            {"name": "reader", "url": "https://reader.example/",
             "token_file": "sink.token", "kinds": kinds}]})
        .to_string(),
    )
    .expect("sinks");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private sinks");
}

/// The records queued for `root`'s reader, oldest first.
fn queued_wakes(root: &Path) -> Vec<Value> {
    let queue = root
        .join(crate::chat_event_sink::SINKS_DIRECTORY)
        .join("reader")
        .join("queue");
    let Ok(entries) = fs::read_dir(queue) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| serde_json::from_slice(&fs::read(path).expect("a wake")).expect("JSON"))
        .collect()
}

fn published_health(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join(BINDING_HEALTH_FILE)).expect("published"))
        .expect("JSON")
}

/// One tick `secs` of loop progress after `start`, its document
/// time moved with it.
fn tick_at(
    publisher: &mut BindingHealthPublisher,
    state: &BridgeState,
    registry: &Path,
    start: Instant,
    secs: u64,
    final_check: bool,
) -> Result<bool> {
    publisher.tick(
        state,
        registry,
        start + Duration::from_secs(secs),
        Some(AS_OF + secs * 1_000),
        final_check,
    )
}

/// #3060: the publisher alone queues a wake, once per revision
/// this process wrote that differs from its last.
#[test]
fn the_publisher_wakes_on_a_changed_revision_and_no_heartbeat() {
    let (root, state, registry) = bridge("binding-health-wake");
    // A row outside the configured channels proves the wake names
    // the document's configured list, not its rows.
    let mut outside = binding("outside", "worker", "t-worker");
    outside.channel_id = "spaces/outside".to_owned();
    state
        .save_thread_bindings(&[binding("a", "worker", "t-worker"), outside])
        .expect("bindings");
    write_sink(&root, json!(["binding.changed"]));
    let start = Instant::now();
    let mut publisher = BindingHealthPublisher::new(state.event_sink());
    assert!(tick_at(&mut publisher, &state, &registry, start, 0, false).expect("first"));
    let running = published_health(&root)["revision"].clone();
    assert_eq!(queued_wakes(&root).len(), 1, "the first write counts");
    // A heartbeat writes freshness with the same revision: no wake
    // is owed for a revision this process already wrote.
    assert!(tick_at(&mut publisher, &state, &registry, start, 30, false).expect("heartbeat"));
    assert_eq!(published_health(&root)["as_of_millis"], AS_OF + 30_000);
    assert_eq!(published_health(&root)["revision"], running);
    assert_eq!(queued_wakes(&root).len(), 1, "a heartbeat wakes nobody");
    // Another process's registry edit, noticed at the next check.
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(tick_at(&mut publisher, &state, &registry, start, 40, false).expect("change"));
    let stopped = published_health(&root)["revision"].clone();
    assert_ne!(stopped, running);
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 2);
    let wakes = &wakes[1..];
    assert_eq!(wakes[0]["schema"], crate::chat_event_sink::SCHEMA);
    assert_eq!(wakes[0]["kind"], "binding.changed");
    assert_eq!(wakes[0]["bridge"], "coordinator");
    assert_eq!(wakes[0]["channel_ids"], json!(["spaces/example"]));
    assert_eq!(wakes[0]["revision"], stopped);
    assert!(
        wakes[0]["event_id"]
            .as_str()
            .and_then(|event| event.strip_prefix("binding.changed:"))
            .is_some_and(valid_operation_uuid),
        "a fresh operation uuid: {}",
        wakes[0]
    );
    // The next heartbeat is freshness again, not a second knock.
    assert!(tick_at(&mut publisher, &state, &registry, start, 70, false).expect("heartbeat"));
    assert_eq!(published_health(&root)["as_of_millis"], AS_OF + 70_000);
    assert_eq!(queued_wakes(&root).len(), 2);
    // Facts return to the earlier revision: a change again, under
    // a fresh id, because a revision alone is never the id.
    write_agent(&registry, "worker", "t-worker", "running");
    assert!(tick_at(&mut publisher, &state, &registry, start, 80, false).expect("returned"));
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 3);
    assert_eq!(wakes[2]["revision"], running);
    // A final check follows the same rule, unchanged and changed.
    assert!(tick_at(&mut publisher, &state, &registry, start, 300, true).expect("final same"));
    assert_eq!(published_health(&root)["as_of_millis"], AS_OF + 80_000);
    assert_eq!(queued_wakes(&root).len(), 3);
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(tick_at(&mut publisher, &state, &registry, start, 301, true).expect("final changed"));
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 4);
    assert_eq!(wakes[3]["revision"], stopped);
    // The first write of a new process counts, though the file
    // standing already holds this revision: work may have changed
    // while the bridge was down, and only its own last write is
    // the compare.
    let mut restarted = BindingHealthPublisher::new(state.event_sink());
    assert!(tick_at(&mut restarted, &state, &registry, start, 400, false).expect("restarted"));
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 5);
    assert_eq!(wakes[4]["revision"], stopped);
    let ids: BTreeSet<&str> = wakes
        .iter()
        .map(|wake| wake["event_id"].as_str().expect("an id"))
        .collect();
    assert_eq!(ids.len(), 5, "one fresh id per changed write: {wakes:?}");
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

/// #3060: a failed snapshot or write advances nothing, and a
/// sink failure loses one wake and no more.
#[test]
fn a_failed_write_wakes_later_and_a_broken_sink_loses_one_wake() {
    let (root, state, registry) = bridge("binding-health-wake-failures");
    state
        .save_thread_bindings(&[binding("a", "worker", "t-worker")])
        .expect("bindings");
    write_sink(&root, json!(["binding.changed"]));
    let start = Instant::now();
    let mut publisher = BindingHealthPublisher::new(state.event_sink());
    // A failed snapshot queues nothing and advances nothing.
    fs::write(root.join("thread-bindings.json"), "{").expect("corrupt bindings");
    assert!(tick_at(&mut publisher, &state, &registry, start, 0, false).is_err());
    assert!(!root.join(BINDING_HEALTH_FILE).exists());
    assert!(queued_wakes(&root).is_empty());
    state
        .save_thread_bindings(&[binding("a", "worker", "t-worker")])
        .expect("bindings again");
    // A directory where the document belongs is a failed write,
    // not a false empty file: the same change is tried again at
    // the next check, and its wake queues then.
    fs::create_dir(root.join(BINDING_HEALTH_FILE)).expect("a directory in the way");
    assert!(tick_at(&mut publisher, &state, &registry, start, 10, false).is_err());
    assert!(queued_wakes(&root).is_empty());
    fs::remove_dir(root.join(BINDING_HEALTH_FILE)).expect("cleared");
    assert!(tick_at(&mut publisher, &state, &registry, start, 20, false).expect("written"));
    let running = published_health(&root)["revision"].clone();
    assert_eq!(queued_wakes(&root).len(), 1, "no revision had advanced");
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(tick_at(&mut publisher, &state, &registry, start, 30, false).expect("health stands"));
    let stopped = published_health(&root)["revision"].clone();
    assert_ne!(stopped, running);
    assert_eq!(queued_wakes(&root).len(), 2);
    // An enqueue failure is the same one lost wake. A file where
    // the queue belongs is refused by the sink's own directory
    // proof, logged, and never a health failure.
    let queue = root
        .join(crate::chat_event_sink::SINKS_DIRECTORY)
        .join("reader")
        .join("queue");
    fs::remove_dir_all(&queue).expect("the queue");
    fs::write(&queue, "not a queue").expect("a file in the way");
    write_agent(&registry, "worker", "t-worker", "running");
    assert!(tick_at(&mut publisher, &state, &registry, start, 41, false).expect("health stands"));
    assert_eq!(published_health(&root)["revision"], running);
    assert!(queued_wakes(&root).is_empty());
    fs::remove_file(&queue).expect("cleared");
    assert!(tick_at(&mut publisher, &state, &registry, start, 42, true).expect("final same"));
    assert!(
        queued_wakes(&root).is_empty(),
        "the revision still advanced"
    );
    // The next change wakes through the repaired sink.
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(tick_at(&mut publisher, &state, &registry, start, 52, false).expect("changed"));
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0]["revision"], stopped);
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}

/// #3060: publisher and worker share startup config, so an edit
/// alone wakes nobody and a bad edit cannot silence a running one.
#[test]
fn a_sink_config_edit_alone_wakes_nobody_until_restart() {
    let (root, state, registry) = bridge("binding-health-wake-startup-config");
    state
        .save_thread_bindings(&[binding("a", "worker", "t-worker")])
        .expect("bindings");
    write_sink(&root, json!(["message.posted"]));
    let start = Instant::now();
    let mut publisher = BindingHealthPublisher::new(state.event_sink());
    assert!(tick_at(&mut publisher, &state, &registry, start, 0, false).expect("first"));
    let running = published_health(&root)["revision"].clone();
    write_sink(&root, json!(["binding.changed"]));
    write_agent(&registry, "worker", "t-worker", "stopped");
    assert!(tick_at(&mut publisher, &state, &registry, start, 10, false).expect("changed"));
    let stopped = published_health(&root)["revision"].clone();
    assert_ne!(stopped, running);
    assert!(queued_wakes(&root).is_empty(), "an edit alone wakes nobody");
    let mut restarted = BindingHealthPublisher::new(state.event_sink());
    assert!(tick_at(&mut restarted, &state, &registry, start, 20, false).expect("restarted"));
    assert_eq!(queued_wakes(&root).len(), 1);
    assert_eq!(queued_wakes(&root)[0]["revision"], stopped);
    fs::write(root.join(crate::chat_event_sink::SINKS_FILE), "{").expect("bad edit");
    write_agent(&registry, "worker", "t-worker", "running");
    assert!(tick_at(&mut restarted, &state, &registry, start, 30, false).expect("startup stands"));
    let wakes = queued_wakes(&root);
    assert_eq!(wakes.len(), 2);
    assert_eq!(wakes[1]["revision"], running);
    fs::remove_dir_all(&root).expect("cleanup");
    fs::remove_dir_all(&registry).expect("cleanup");
}
