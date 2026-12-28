//! Tests of `chat deregister` (#3085 chat-bridge-deregister).
//! Fixtures are directory trees; no test sleeps or contacts a
//! provider, helper, terminal, or service manager.

use super::*;
use crate::chat_runtime::deregister::{deregister, deregistration, DeregisterOptions};

fn options(registry: &Path) -> DeregisterOptions {
    DeregisterOptions {
        registry: registry.to_path_buf(),
        bridge: Some("old".to_owned()),
        bridge_state: None,
        successor_state: None,
        archive_to: None,
        apply: false,
        expected_bridge_id: None,
        expected_state: None,
        expected_plan_sha256: None,
        reason: None,
        by: None,
        default_author: "operator".to_owned(),
        write_off_open_work: false,
        now_millis: 1_700_000_000_000,
        index: None,
    }
}

fn fixture(name: &str, adapter: &str, request: bool) -> (PathBuf, PathBuf, Option<String>) {
    let registry = temporary(name);
    let agent = registry.join("agents/lane-new");
    crate::agent::create_private_directory(&agent.join("queue"), "test queue", true, true).unwrap();
    fs::write(
        agent.join("agent.json"),
        json!({
            "name": "lane-new", "token": "t-lane",
            "lifecycle": "running", "adapter": adapter,
        })
        .to_string(),
    )
    .unwrap();
    let root = registry.join("bridges/old");
    let state = BridgeState::initialize(&root, config()).unwrap();
    let key = request.then(|| {
        let mut transport = FakeReplyTransport::default();
        let opened = state
            .open_bound_thread(
                "spaces/example",
                "lane-old",
                "t-lane",
                "users/owner",
                "please rerun the shard",
                "00000000-0000-4000-8000-000000000009",
                &[],
                &crate::chat_runtime::OpenBindPolicy {
                    allow_existing: true,
                    opened_by: Some("owner-terminal".to_owned()),
                    context: PostContext::unproved(AuthorOrigin::OpenThreadRoot),
                },
                &mut transport,
            )
            .unwrap();
        opened.request_key
    });
    drop(state);
    (registry, root, key)
}

fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Every path under `root`, with file bytes, so a dry run can be
/// held to creating nothing at all, lock files included.
fn tree(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut rows = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(place) = pending.pop() {
        let metadata = fs::symlink_metadata(&place).unwrap();
        if metadata.is_dir() {
            rows.push((place.clone(), None));
            for entry in fs::read_dir(&place).unwrap() {
                let entry = entry.unwrap();
                // Discovery may leave a socket; it is not a file a
                // plan could have written.
                if entry.file_type().unwrap().is_file() || entry.file_type().unwrap().is_dir() {
                    pending.push(entry.path());
                } else {
                    rows.push((entry.path(), None));
                }
            }
        } else {
            rows.push((place.clone(), fs::read(&place).ok()));
        }
    }
    rows.sort();
    rows
}

fn apply_options(registry: &Path, report: &Value) -> DeregisterOptions {
    DeregisterOptions {
        bridge: None,
        bridge_state: Some(PathBuf::from(report["state"].as_str().unwrap())),
        archive_to: Some(PathBuf::from(report["destination"].as_str().unwrap())),
        apply: true,
        expected_bridge_id: Some(report["bridge_id"].as_str().unwrap().to_owned()),
        expected_state: Some(format!(
            "{}:{}",
            report["plan"]["device"].as_str().unwrap(),
            report["plan"]["inode"].as_str().unwrap()
        )),
        expected_plan_sha256: Some(report["plan_sha256"].as_str().unwrap().to_owned()),
        reason: Some("replaced".to_owned()),
        write_off_open_work: true,
        ..options(registry)
    }
}

#[test]
fn deregister_dry_run_creates_nothing_and_apply_archives_silently() {
    let (registry, root, key) = fixture("deregister-apply", "native", true);
    let key = key.unwrap();
    let before = tree(&registry);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], true);
    assert_eq!(tree(&registry), before, "dry run changed the tree");
    assert!(!root.join("deregistration.json").exists());
    let text = report.to_string();
    assert!(
        !text.contains("please rerun the shard") && !text.contains("t-lane"),
        "the plan carries no message text or token: {text}"
    );

    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    assert!(!root.exists());
    assert!(destination.join("deregistration.json").is_file());
    assert!(registry
        .join(format!("agents/lane-new/queue/cancel/chat-{key}.json"))
        .is_file());
    assert_eq!(done["reason"], "replaced");
    assert_eq!(done["author"], "operator");
    assert_eq!(
        fs::read_dir(destination.join("replies")).unwrap().count(),
        0,
        "no owner reply was stored"
    );
    let (again, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{again}");
    let mut differing = apply.clone();
    differing.reason = Some("another story".to_owned());
    let archived_tree = tree(&destination);
    let (refused, code) = deregister(&differing).unwrap();
    assert_eq!(code, 75, "{refused}");
    assert_eq!(
        tree(&destination),
        archived_tree,
        "a differing apply changed it"
    );
    let archived = BridgeState::inspect(&destination).unwrap();
    assert_eq!(
        archived.status().unwrap()["deregistration"]["stage"],
        "complete"
    );
    assert!(archived.begin_mutation().is_err(), "the fence stands");
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_refuses_an_ambiguous_headless_queue_and_usage() {
    let (registry, _root, _key) = fixture("deregister-headless", "harness-wrapper", true);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(report["refused"]
        .as_str()
        .unwrap()
        .contains("ambiguous queue"));
    let mut usage = options(&registry);
    usage.reason = Some("apply only".to_owned());
    assert!(deregister(&usage).is_err());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_empty_bridge_needs_no_write_off_and_corrupt_journal_fences() {
    let (registry, root, _key) = fixture("deregister-empty", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], false);
    let mut apply = apply_options(&registry, &report);
    apply.write_off_open_work = false;
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    // A fresh bridge at the old place, then a corrupt journal.
    BridgeState::initialize(&root, config()).unwrap();
    fs::write(root.join("deregistration.json"), "{").unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert_eq!(report["stage"], "unreadable");
    assert!(BridgeState::inspect(&root)
        .unwrap()
        .begin_mutation()
        .is_err());
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_knows_the_definition_request_ledger() {
    // A bridge that admitted one definition request holds the
    // ledger directory (#3454). That isn't an unknown entry, while a
    // name nobody owns still counts as one.
    let (registry, root, _key) = fixture("deregister-definition-ledger", "native", false);
    let unknown = |report: &Value| report["plan"]["unknown_state_entries"].as_u64().unwrap();
    let (before, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{before}");
    crate::agent::create_private_directory(
        &root.join("definition-requests"),
        "chat definition request ledger",
        false,
        true,
    )
    .unwrap();
    let (with_ledger, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{with_ledger}");
    assert_eq!(unknown(&with_ledger), unknown(&before), "{with_ledger}");
    fs::write(root.join("nobody-owns-this"), "x").unwrap();
    let (with_unknown, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{with_unknown}");
    assert_eq!(
        unknown(&with_unknown),
        unknown(&before) + 1,
        "{with_unknown}"
    );
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_unknown_registry_and_archived_queues_refuse() {
    // An unreadable target derives an unknown row, never absence:
    // no tombstone would have been written, and that was exactly
    // how a pending prompt used to archive.
    let (registry, _root, _key) = fixture("deregister-unreadable-target", "native", true);
    fs::write(registry.join("agents/lane-new/agent.json"), "{").unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["plan"]["open_requests"][0]["queues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["state"] == "registry_unreadable" && row["verdict"] == "unknown"),
        "{report}"
    );
    fs::remove_dir_all(registry).unwrap();

    // An archived headless generation beside the live queue is
    // unknown too, as is a single-file archived record.
    let (registry, _root, _key) = fixture("deregister-archived-headless", "native", true);
    let archived = registry.join("archive/lane-old-t-lane");
    crate::agent::create_private_directory(&archived.join("queue"), "test queue", true, true)
        .unwrap();
    fs::write(
        archived.join("agent.json"),
        json!({
            "name": "lane-old", "token": "t-lane",
            "lifecycle": "archived", "adapter": "harness-wrapper",
        })
        .to_string(),
    )
    .unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["plan"]["open_requests"][0]["queues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["kind"] == "archived" && row["verdict"] == "unknown"),
        "{report}"
    );
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_corrupt_consulted_state_refuses_and_counters_do_not_gate() {
    let (registry, root, _key) = fixture("deregister-corrupt-notices", "native", false);
    write_private(
        &root.join("reply-notices.json"),
        &json!({"schema": "agentctl-chat-reply-notices/v1", "noticed": "junk"}).to_string(),
    );
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["refused"]
            .as_str()
            .unwrap()
            .contains("reply-notices"),
        "{report}"
    );
    fs::remove_file(root.join("reply-notices.json")).unwrap();
    write_private(
        &root.join("thread-bindings.json"),
        &json!({"bindings": [{"state": "ended"}]}).to_string(),
    );
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    fs::remove_file(root.join("thread-bindings.json")).unwrap();

    // A cumulative dropped-batch counter and a legacy silence
    // record with no schema are neither pending closures nor an
    // unreadable alarm.
    write_private(
        &root.join("reply-window-closures.json"),
        &json!({
            "schema": "agentctl-chat-reply-window-closures/v1",
            "batches": [], "dropped_batches": 3,
        })
        .to_string(),
    );
    write_private(
        &root.join("owner-alarm-silence.json"),
        &json!({"acked_at_millis": 1}).to_string(),
    );
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], false, "{report}");
    let closures = &report["plan"]["open_work"]["pending_reply_window_closures"];
    assert_eq!(closures["count"], 0);
    assert_eq!(closures["dropped_batches"], 3);
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_linked_archive_ancestor_refuses_through_an_alias() {
    let (registry, _root, _key) = fixture("deregister-linked-ancestor", "native", false);
    let parent = registry.join("dest-parent");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = registry.with_file_name(format!(
        "{}-alias",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    std::os::unix::fs::symlink(&registry, &alias).unwrap();
    let mut dry = options(&registry);
    dry.archive_to = Some(alias.join("dest-parent/old"));
    // The alias itself points at the registry, so it refuses too;
    // the direct outward case stands in its own test below.
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["refused"].as_str().unwrap().contains("is a link"),
        "{report}"
    );
    fs::remove_file(&alias).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_resumes_a_planned_crash_and_a_claims_removed_archive() {
    let (registry, root, key) = fixture("deregister-crash", "native", true);
    let _key = key.unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");

    // Stand the archive back at the old place with the journal a
    // crash after `planned` and one queue write would have left:
    // its own tombstone stands, and no row is final.
    fs::rename(&destination, &root).unwrap();
    let journal_path = root.join("deregistration.json");
    let mut journal: Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["stage"] = json!("planned");
    journal["completed_at_millis"] = Value::Null;
    for row in journal["queue_rows"].as_array_mut().unwrap() {
        if row["kind"] == "live" {
            row["final_state"] = Value::Null;
            row["final_verdict"] = Value::Null;
        }
    }
    for row in journal["claim_outcomes"].as_array_mut().unwrap() {
        row["outcome"] = Value::Null;
    }
    write_private(&journal_path, &journal.to_string());
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    let journal: Value =
        serde_json::from_slice(&fs::read(destination.join("deregistration.json")).unwrap())
            .unwrap();
    assert!(
        journal["queue_rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["kind"] == "live" && row["final_verdict"] == "may_have_been_typed" }),
        "an own tombstone is never a reconstructed not_typed: {journal}"
    );

    // A crash during completion marking: claims already gone.
    let mut journal = journal;
    journal["stage"] = json!("claims_removed");
    journal["completed_at_millis"] = Value::Null;
    write_private(
        &destination.join("deregistration.json"),
        &journal.to_string(),
    );
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    fs::remove_dir_all(registry).unwrap();
}

fn index_entry(index: &Path, state: &Path, registry: &Path) {
    fs::create_dir_all(index).unwrap();
    fs::set_permissions(index, fs::Permissions::from_mode(0o700)).unwrap();
    write_private(
        &index.join("old.json"),
        &json!({
            "schema": crate::chat_lookup::INDEX_SCHEMA,
            "state": state, "registry": registry, "updated_at_millis": 1,
        })
        .to_string(),
    );
}

fn claim_kinds(report: &Value) -> Vec<String> {
    report["plan"]["claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["kind"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn deregister_a_corrupt_chain_member_beside_a_found_target_is_unknown() {
    // The target resolves by its exact token, but the corrupt
    // successor beside it may name that token in `former_tokens`,
    // and a record that cannot be read cannot prove it does not
    // join the chain (#3085). Keyed by resolution alone, that queue
    // silently was not judged.
    let (registry, _root, _key) = fixture("deregister-corrupt-successor", "native", true);
    let successor = registry.join("agents/lane-next");
    crate::agent::create_private_directory(&successor.join("queue"), "test queue", true, true)
        .unwrap();
    fs::write(successor.join("agent.json"), "{").unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    let queues = report["plan"]["open_requests"][0]["queues"]
        .as_array()
        .unwrap();
    assert!(
        queues
            .iter()
            .any(|row| row["kind"] == "live" && row["agent"] == "lane-new"),
        "the found target still derives its queue: {report}"
    );
    assert!(
        queues
            .iter()
            .any(|row| row["state"] == "registry_unreadable" && row["verdict"] == "unknown"),
        "the corrupt chain member stays unknown: {report}"
    );
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_an_outward_pointing_archive_link_refuses() {
    // `REGISTRY/archive` pointing at another private directory is
    // the direct case (#3085): judged by where the link points, it
    // passed, and normalization resolved the destination out
    // there. An alias of a parent must not hide it either.
    let (registry, _root, _key) = fixture("deregister-outward-archive", "native", false);
    let outside = registry.with_file_name(format!(
        "{}-outside",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    fs::create_dir(&outside).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(outside.join("bridges")).unwrap();
    fs::set_permissions(outside.join("bridges"), fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&outside, registry.join("archive")).unwrap();
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["refused"].as_str().unwrap().contains("is a link"),
        "{report}"
    );
    // The same archive through a link wholly above the registry.
    let parent = registry.parent().unwrap().to_path_buf();
    let alias = parent.join(format!(
        "{}-parent-alias",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    std::os::unix::fs::symlink(&parent, &alias).unwrap();
    let mut dry = options(&registry);
    dry.archive_to = Some(
        alias
            .join(registry.file_name().unwrap())
            .join("archive/bridges/old"),
    );
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 1, "{report}");
    assert!(
        report["refused"].as_str().unwrap().contains("is a link"),
        "{report}"
    );
    assert_eq!(
        fs::read_dir(outside.join("bridges")).unwrap().count(),
        0,
        "nothing landed outside"
    );
    fs::remove_file(&alias).unwrap();
    fs::remove_dir_all(&outside).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_link_index_and_both_claims_dry_run_writes_nothing() {
    // The claim shapes beside the real registry directory (#3085):
    // each dry run proves its claims and changes no byte, lock
    // files included.
    for (label, link, indexed) in [
        ("deregister-link-claim", true, false),
        ("deregister-index-claim", false, true),
        ("deregister-both-claims", true, true),
    ] {
        let (registry, root, _key) = fixture(label, "native", false);
        let state = registry.join("state-elsewhere");
        fs::rename(&root, &state).unwrap();
        if link {
            std::os::unix::fs::symlink(&state, &root).unwrap();
        }
        let index = registry.with_file_name(format!(
            "{}-index",
            registry.file_name().unwrap().to_str().unwrap()
        ));
        let mut dry = options(&registry);
        if indexed {
            index_entry(&index, &state, &registry);
            dry.index = Some(index.clone());
        }
        if !link {
            dry.bridge = None;
            dry.bridge_state = Some(state.clone());
        }
        let before = tree(&registry);
        let index_before = indexed.then(|| tree(&index));
        let (report, code) = deregister(&dry).unwrap();
        assert_eq!(code, 0, "{label}: {report}");
        let mut expected = Vec::new();
        if indexed {
            expected.push("index".to_owned());
        }
        if link {
            expected.push("registry_link".to_owned());
        }
        assert_eq!(claim_kinds(&report), expected, "{label}: {report}");
        assert_eq!(tree(&registry), before, "{label} changed the tree");
        if let Some(index_before) = index_before {
            assert_eq!(tree(&index), index_before, "{label} changed the index");
            fs::remove_dir_all(&index).unwrap();
        }
        fs::remove_dir_all(registry).unwrap();
    }
}

#[test]
fn deregister_a_successor_covered_request_holds_no_queue_rows() {
    // One message admitted in two bridges keeps one key (#3085).
    // Named as the successor, the standing open copy covers the
    // request and protects its queue ID, so the plan derives no
    // queue for it; unnamed, the same copy protects the ID without
    // covering the work, and the write-off flag is still needed.
    let (registry, root, _key) = fixture("deregister-successor", "native", false);
    let mut configuration = config_without_reaction();
    configuration.receipt_reaction = ReactionSetting::Disabled;
    configuration.reject_reaction = ReactionSetting::Disabled;
    // The standing agent, so an unprotected request really would
    // derive a live queue and a tombstone. As `coordinator`, whom
    // the registry doesn't hold, no queue derived either way and
    // the empty-queue assertions below couldn't fail.
    configuration.agent_name = "lane-new".to_owned();
    // The fixture bridge carries the ordinary config, so both
    // bridges are made again with every reaction off: an
    // acknowledgement class would otherwise need the flag too.
    // Admission is confirmed as well, because it leaves a prepared
    // commit receipt behind, and that class needs the flag too.
    fs::remove_dir_all(&root).unwrap();
    let successor = registry.join("bridges/new");
    for state in [&root, &successor] {
        let bridge = BridgeState::initialize(state, configuration.clone()).unwrap();
        admit_confirmed(&bridge);
    }
    let mut dry = options(&registry);
    dry.successor_state = Some(successor.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    let row = &report["plan"]["open_requests"][0];
    assert_eq!(row["successor_covered"], true, "{report}");
    assert_eq!(row["queue_id_protected"], true, "{report}");
    assert_eq!(row["queues"], json!([]), "{report}");
    assert_eq!(report["requires_write_off"], false, "{report}");
    let mut apply = apply_options(&registry, &report);
    apply.successor_state = Some(successor.clone());
    apply.write_off_open_work = false;
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    assert!(successor.is_dir(), "the successor stands");
    assert!(
        !registry.join("agents/lane-new/queue/cancel").exists()
            || fs::read_dir(registry.join("agents/lane-new/queue/cancel"))
                .unwrap()
                .count()
                == 0,
        "no tombstone touched the shared queue ID"
    );
    fs::remove_dir_all(registry).unwrap();

    // Protected with no successor named: protection is not coverage.
    let (registry, root, _key) = fixture("deregister-protected", "native", false);
    fs::remove_dir_all(&root).unwrap();
    let other = registry.join("bridges/new");
    for state in [&root, &other] {
        let bridge = BridgeState::initialize(state, configuration.clone()).unwrap();
        admit_confirmed(&bridge);
    }
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let row = &report["plan"]["open_requests"][0];
    assert_eq!(row["successor_covered"], false, "{report}");
    assert_eq!(row["queue_id_protected"], true, "{report}");
    assert_eq!(row["queues"], json!([]), "{report}");
    assert_eq!(report["requires_write_off"], true, "{report}");
    let mut apply = apply_options(&registry, &report);
    apply.write_off_open_work = false;
    let (refused, code) = deregister(&apply).unwrap();
    assert_eq!(code, 1, "{refused}");
    assert!(root.is_dir() && !root.join("deregistration.json").exists());
    queue_untouched(&registry);
    apply.write_off_open_work = true;
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert!(other.is_dir());
    queue_untouched(&registry);
    fs::remove_dir_all(registry).unwrap();
}

/// Admit the shared fixture message and confirm its commit, as a
/// running bridge would once the provider accepted the cursor.
/// Admission alone leaves a prepared commit receipt, which is open
/// work of its own, so an unconfirmed fixture can't isolate the
/// class or the coverage it means to test.
fn admit_confirmed(bridge: &BridgeState) -> String {
    let admission = bridge.admit_batch(&indexed_delivery(1, 7)).unwrap();
    let key = admission.new_request_keys[0].clone();
    bridge.confirm_batch_commit(&admission).unwrap();
    key
}

fn make_directory(path: &Path, mode: u32) {
    fs::create_dir(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn no_journal(root: &Path) {
    assert!(
        root.is_dir() && !root.join("deregistration.json").exists(),
        "a refusal left a journal at {}",
        root.display()
    );
}

/// Exit 1, refused for the reason `needle` names.
fn assert_refused(report: &Value, code: i32, needle: &str, label: &str) {
    assert_eq!(code, 1, "{label}: {report}");
    let refused = report["refused"].as_str().unwrap_or_default();
    assert!(
        refused.contains(needle),
        "{label}: refused {refused:?}, not {needle:?}: {report}"
    );
}

/// Lane-new's queue starts empty, so anything in it at all is a
/// tombstone a protected queue ID shouldn't have earned.
fn queue_untouched(registry: &Path) {
    let queue = registry.join("agents/lane-new/queue");
    assert_eq!(
        fs::read_dir(&queue).unwrap().count(),
        0,
        "the shared queue ID was touched"
    );
}

fn rewrite_request(root: &Path, key: &str, change: impl FnOnce(&mut RequestRecord)) {
    let state = BridgeState::inspect(root).unwrap();
    let mut record = state.read_request(key).unwrap();
    change(&mut record);
    record.validate(key).unwrap();
    write_document(&state.request_path(key), &record).unwrap();
}

fn put(root: &Path, name: &str, value: Value) {
    write_private(&root.join(name), &value.to_string());
}

#[test]
fn deregister_a_running_or_mutating_bridge_refuses_before_a_journal() {
    // The lease is the proof production reads, so no runner process
    // is needed, and the gate holder is the mutation. Each dry run
    // and each apply refuses the same way, and the apply completes
    // once nothing holds either lock.
    let (registry, root, _key) = fixture("deregister-locks", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let dry = options(&registry);

    let lease = BridgeState::inspect(&root)
        .unwrap()
        .acquire_runner_lease()
        .unwrap();
    for (label, given) in [("running dry", &dry), ("running", &apply)] {
        let (report, code) = deregister(given).unwrap();
        assert_refused(
            &report,
            code,
            "the bridge is running (its runner lease is held); nothing was changed",
            label,
        );
        assert_eq!(report["plan"], Value::Null, "{label}: {report}");
        no_journal(&root);
    }
    drop(lease);

    let state = BridgeState::inspect(&root).unwrap();
    let gate = state.begin_mutation().unwrap();
    for (label, given) in [("mutating dry", &dry), ("mutating", &apply)] {
        let (report, code) = deregister(given).unwrap();
        assert_refused(
            &report,
            code,
            "a bridge mutation is in flight (its mutation gate is held); nothing was changed",
            label,
        );
        assert_eq!(report["plan"], Value::Null, "{label}: {report}");
        no_journal(&root);
    }
    drop(gate);
    drop(state);

    // The locks the holders and the refused applies left behind are
    // known entries, so the original digest still stands.
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_missed_pin_or_changed_plan_refuses_before_a_journal() {
    // A wrong bridge ID that still reads as one, so validation
    // doesn't turn it into a usage error first.
    let (registry, root, _key) = fixture("deregister-wrong-id", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let mut apply = apply_options(&registry, &report);
    let id = report["bridge_id"].as_str().unwrap();
    let mut wrong = id.to_owned();
    wrong.replace_range(0..1, if id.starts_with('0') { "1" } else { "0" });
    apply.expected_bridge_id = Some(wrong);
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "the bridge state is not the pinned bridge; run a new dry run",
        "wrong bridge ID",
    );
    assert_eq!(refused["plan"], Value::Null, "{refused}");
    no_journal(&root);
    assert!(
        !root.join(".run.lock").exists(),
        "the pin ran before any lock file was made"
    );
    fs::remove_dir_all(registry).unwrap();

    // A fresh bridge at the same path carries the same bridge ID,
    // because the ID hashes the path alone. Only the inode gives it
    // away, which is why the displaced directory stays alive.
    let (registry, root, _key) = fixture("deregister-replaced", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let displaced = registry.join("displaced");
    fs::rename(&root, &displaced).unwrap();
    drop(BridgeState::initialize(&root, config()).unwrap());
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "the bridge state is not the pinned bridge; run a new dry run",
        "replaced state",
    );
    assert_eq!(
        refused["bridge_id"], report["bridge_id"],
        "the ID matched; the inode didn't: {refused}"
    );
    no_journal(&root);
    no_journal(&displaced);
    assert!(
        !root.join(".run.lock").exists(),
        "the pin ran before any lock file was made"
    );
    fs::remove_dir_all(registry).unwrap();

    // A change that still builds a valid plan. Corrupt state would
    // refuse inside the plan and hide the digest comparison.
    let (registry, root, _key) = fixture("deregister-plan-changed", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], false, "{report}");
    let apply = apply_options(&registry, &report);
    put(
        &root,
        "relay-failures.json",
        json!({"failures": {"m1": {"count": 1}}}),
    );
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "the plan changed since the dry run; review this plan",
        "plan changed",
    );
    assert_eq!(
        refused["plan"]["open_work"]["relay_failures"]["count"], 1,
        "the refusal carries the new plan: {refused}"
    );
    assert_ne!(refused["plan_sha256"], report["plan_sha256"], "{refused}");
    no_journal(&root);
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_conflict_or_damaged_discovery_refuses_before_a_journal() {
    // The index stands empty for the clean plan, so the plan already
    // records it as on. One inode then gains two registries.
    let (registry, root, _key) = fixture("deregister-conflict", "native", false);
    let index = registry.with_file_name(format!(
        "{}-index",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    make_directory(&index, 0o700);
    let mut dry = options(&registry);
    dry.index = Some(index.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["plan"]["discovery"]["index_on"], true, "{report}");
    let other = temporary("deregister-conflict-other");
    index_entry(&index, &root, &other);
    let mut apply = apply_options(&registry, &report);
    apply.index = Some(index.clone());
    for (label, given) in [("conflict dry", &dry), ("conflict", &apply)] {
        let (report, code) = deregister(given).unwrap();
        assert_refused(
            &report,
            code,
            "the bridge is claimed for another registry too; nothing was changed",
            label,
        );
        assert_eq!(report["plan"], Value::Null, "{label}: {report}");
        no_journal(&root);
    }
    fs::remove_file(index.join("old.json")).unwrap();
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "the conflict was the only refusal: {done}");
    fs::remove_dir_all(&other).unwrap();
    fs::remove_dir_all(&index).unwrap();
    fs::remove_dir_all(registry).unwrap();

    // Damage beside a tombstone, standing before the dry run. The
    // plan still builds, so adding the damage afterwards would only
    // prove the digest check. The native request really does derive
    // a live queue that isn't processed, which the row below names.
    let (registry, root, _key) = fixture("deregister-damaged", "native", true);
    make_directory(&registry.join("bridges/broken"), 0o700);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_refused(
        &report,
        code,
        "discovery is damaged beside a tombstone",
        "damaged dry",
    );
    assert_eq!(
        report["plan"]["discovery"]["counts"]["state_unreadable"], 1,
        "{report}"
    );
    let queues = report["plan"]["open_requests"][0]["queues"]
        .as_array()
        .unwrap();
    assert!(
        queues
            .iter()
            .any(|row| row["kind"] == "live" && row["state"] != "processed"),
        "a tombstone really would be written: {report}"
    );
    no_journal(&root);
    let apply = apply_options(&registry, &report);
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "discovery is damaged beside a tombstone",
        "damaged",
    );
    no_journal(&root);
    fs::remove_dir_all(registry).unwrap();

    // The same damage with no tombstone to write is not a refusal,
    // even where open work needs the flag. That control is what
    // shows the tombstone is the gate.
    let (registry, root, _key) = fixture("deregister-damaged-no-queue", "native", false);
    make_directory(&registry.join("bridges/broken"), 0o700);
    put(
        &root,
        "relay-failures.json",
        json!({"failures": {"m1": {"count": 1}}}),
    );
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["plan"]["discovery"]["counts"]["state_unreadable"], 1,
        "{report}"
    );
    assert_eq!(report["requires_write_off"], true, "{report}");
    let (done, code) = deregister(&apply_options(&registry, &report)).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_a_bad_destination_refuses_before_a_journal() {
    use std::os::unix::fs::DirBuilderExt as _;

    // One clean plan, then every bad destination on a dry run and on
    // an apply. Destination proof runs before the digest check, so
    // the stale digest can't mask any of them. A linked archive
    // ancestor stands in its own tests above.
    let (registry, root, _key) = fixture("deregister-destinations", "native", false);
    let index = registry.with_file_name(format!(
        "{}-index",
        registry.file_name().unwrap().to_str().unwrap()
    ));
    make_directory(&index, 0o700);
    let private = registry.join("dest-parent");
    make_directory(&private, 0o700);
    let present = private.join("present");
    make_directory(&present, 0o700);
    let public = registry.join("public-parent");
    make_directory(&public, 0o755);
    let mut dry = options(&registry);
    dry.index = Some(index.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    let mut apply = apply_options(&registry, &report);
    apply.index = Some(index.clone());

    let location = "the archive destination may not be the source, inside it, under \
                    REGISTRY/bridges, or under the bridge index; nothing was changed";
    let mut cases = vec![
        (
            "present destination",
            present,
            "already exists; nothing was changed",
        ),
        (
            "non-private parent",
            public.join("old"),
            "is not a real private directory of this user",
        ),
        ("in the source", root.join("archive"), location),
        (
            "under bridges",
            registry.join("bridges/archive-old"),
            location,
        ),
        ("under the index", index.join("old"), location),
    ];
    // Another filesystem, where one stands. Both places get probed,
    // because the gate puts its scratch on shared memory while a
    // local run puts it under /tmp, so either one alone would skip
    // this case somewhere. Shared memory outlives a PID namespace,
    // so the parent gets a unique create-new name rather than a
    // PID-only one.
    let mut shm_parent = None;
    let elsewhere = ["/dev/shm", "/tmp"]
        .into_iter()
        .map(Path::new)
        .find(|place| {
            place.is_dir()
                && fs::metadata(place).unwrap().dev() != fs::metadata(&root).unwrap().dev()
        });
    if let Some(shm) = elsewhere {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let parent = (0_u64..)
            .find_map(|attempt| {
                let parent = shm.join(format!(
                    "agentctl-3085-{}-{unique}-{attempt}",
                    std::process::id()
                ));
                match fs::DirBuilder::new().mode(0o700).create(&parent) {
                    Ok(()) => Some(parent),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                    Err(error) => panic!("cross-filesystem parent: {error}"),
                }
            })
            .unwrap();
        cases.push((
            "cross-filesystem",
            parent.join("old"),
            "are on different filesystems; deregister is same-filesystem only",
        ));
        shm_parent = Some(parent);
    }
    let mut results = Vec::new();
    for (label, destination, needle) in &cases {
        let mut bad_dry = dry.clone();
        bad_dry.archive_to = Some(destination.clone());
        let mut bad_apply = apply.clone();
        bad_apply.archive_to = Some(destination.clone());
        results.push((
            *label,
            *needle,
            deregister(&bad_dry).unwrap(),
            deregister(&bad_apply).unwrap(),
            root.join("deregistration.json").exists(),
        ));
    }
    // Clean the cross-filesystem parent before any assertion can panic
    // and leave it standing.
    if let Some(parent) = &shm_parent {
        fs::remove_dir_all(parent).unwrap();
    }
    for (label, needle, (dry_report, dry_code), (apply_report, apply_code), journal) in &results {
        assert!(!journal, "{label}: a refusal left a journal");
        for (given, report, code) in [
            ("dry", dry_report, *dry_code),
            ("apply", apply_report, *apply_code),
        ] {
            let label = format!("{label} {given}");
            assert_refused(report, code, needle, &label);
            assert_eq!(report["plan"], Value::Null, "{label}: {report}");
            if label.starts_with("cross-filesystem") {
                assert!(
                    report["refused"].as_str().unwrap().contains("cp -a"),
                    "{label}: the refusal names the copy remedy: {report}"
                );
            }
        }
    }

    // A valid destination that isn't the planned one keeps its plan
    // and fails the digest instead, which shows the destination is
    // in the digest. The original apply still completes afterwards.
    let mut elsewhere = apply.clone();
    elsewhere.archive_to = Some(private.join("elsewhere"));
    let (refused, code) = deregister(&elsewhere).unwrap();
    assert_refused(
        &refused,
        code,
        "the plan changed since the dry run; review this plan",
        "valid alternate destination",
    );
    assert!(refused["plan"].is_object(), "{refused}");
    no_journal(&root);
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    fs::remove_dir_all(&index).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// Every class `inventory` counts, so a table row can hold the
/// others at zero instead of only naming its own.
const OPEN_CLASSES: [&str; 20] = [
    "unsent_replies",
    "acknowledgements",
    "active_thread_bindings",
    "unexpired_grants",
    "pending_receipt_reactions",
    "pending_rejection_reactions",
    "queued_bang_posts",
    "pending_reply_window_closures",
    "in_flight_reply_notices",
    "in_flight_reply_reminders",
    "owner_alarm_episode",
    "unresolved_gap",
    "boundary_mismatch",
    "admission",
    "pending_repoint",
    "pending_rebind",
    "unconfirmed_commit_receipts",
    "incomplete_retirements",
    "relay_failures",
    "relay_alarms",
];

/// One record of `label`'s class in an otherwise empty bridge, in
/// the shape its writer leaves. The readers production uses decode
/// each document whole, so these aren't one-field sketches.
fn inject_open_work(root: &Path, label: &str) {
    let k = "a".repeat(64);
    let operation = "00000000-0000-4000-8000-000000000009";
    match label {
        "reply-pending" | "reply-sending" | "reply-held" => {
            let state = BridgeState::inspect(root).unwrap();
            let mut reply = ReplyRecord::new(&k, 1, "done".to_owned()).unwrap();
            if label == "reply-sending" {
                reply.phase = ReplyPhase::Sending;
            }
            reply.validate(&k, 1).unwrap();
            write_document(&state.reply_path(&k, 1), &reply).unwrap();
            if label == "reply-held" {
                put(
                    root,
                    "held-replies.json",
                    json!({
                        "schema": "agentctl-chat-held-replies/v1",
                        "held": [{
                            "key": k, "ordinal": 1, "captured_at_millis": 1,
                            "held_at_millis": 2, "reason": "stale",
                        }],
                    }),
                );
            }
        }
        "ack-pending" | "ack-sending" => {
            // Admission on the ordinary config already leaves a real
            // acknowledgement, so the request itself is made inert
            // rather than an operation ID being invented here.
            let state = BridgeState::inspect(root).unwrap();
            let key = admit_confirmed(&state);
            drop(state);
            rewrite_request(root, &key, |record| {
                record.phase = RequestPhase::Delivered;
                record.reply_closed = true;
                if label == "ack-sending" {
                    record.ack_phase = AckPhase::Sending;
                }
            });
        }
        "active-thread-bindings" => put(
            root,
            "thread-bindings.json",
            json!({
                "schema": "agentctl-chat-bindings/v1",
                "bindings": [{
                    "channel_id": "spaces/example",
                    "thread_id": "spaces/example/threads/1",
                    "agent_name": "lane-new", "agent_token": "t-lane",
                    "root_message_id": "spaces/example/messages/1",
                    "opened_at_millis": 1, "state": "active",
                    "parent_notice_id": "chat-bind-0123456789abcdef",
                    "parent_notified": true,
                }],
            }),
        ),
        "unexpired-grants" => {
            // `options` pins the clock, so outliving it by a
            // millisecond is the whole point of the row.
            let expires = 1_700_000_000_001_u64;
            put(
                root,
                "grants.json",
                json!({
                    "version": 1,
                    "grants": [{
                        "sender_id": "users/other", "created_at_millis": 1,
                        "expires_at_millis": expires,
                    }],
                }),
            );
        }
        "pending-receipt-reactions" => {
            crate::agent::create_private_directory(
                &root.join("receipt-reactions"),
                "test receipt reactions",
                true,
                true,
            )
            .unwrap();
            put(
                root,
                &format!("receipt-reactions/{k}.json"),
                json!({
                    "schema": "agentctl-chat-receipt-reaction/v1", "key": k,
                    "channel_id": "spaces/example",
                    "message_id": "spaces/example/messages/9",
                    "emoji": "✅", "request_id": operation,
                    "recorded_at_millis": 1,
                }),
            );
        }
        "pending-rejection-reactions" => {
            // The writer, because the record's key and operation ID
            // are a digest a test shouldn't copy. Asserting the save
            // matters, since a candidate the writer skips saves
            // nothing and reports no error.
            let saves = BridgeState::inspect(root)
                .unwrap()
                .save_rejection_reactions_locked(
                    &[rejections::RejectionCandidate::new(
                        "spaces/example",
                        "spaces/example/messages/9",
                        "users/stranger",
                    )],
                    &[],
                );
            assert_eq!(saves.saved.len(), 1, "{saves:?}");
            assert!(saves.errors.is_empty() && saves.dropped == 0, "{saves:?}");
        }
        "queued-bang-posts" => put(
            root,
            &format!("bang-posts/{operation}.json"),
            json!({
                "operation_id": operation, "channel_id": "spaces/example",
                "thread_id": "spaces/example/threads/1", "body": "hi",
            }),
        ),
        "pending-reply-window-closures" => put(
            root,
            "reply-window-closures.json",
            json!({
                "schema": "agentctl-chat-reply-window-closures/v1",
                // Answered only, as the writer leaves it: nobody is
                // told, and the batch stays pending until it's logged.
                "batches": [{
                    "id": "a".repeat(32), "cause": "age", "closed_at_millis": 1,
                    "answered_closed": 1, "agent_notified": true, "owner_notified": true,
                }],
            }),
        ),
        "in-flight-reply-notices" => put(
            root,
            "reply-notices.json",
            json!({
                "schema": "agentctl-chat-reply-notices/v1",
                "started_at_millis": 1,
                "noticed": [{"key": k.clone(), "reply_id": "r1", "at_millis": 1}],
                "pending": {
                    "message_id": format!("chat-notice-{k}"),
                    "keys": [k], "prompt": "p",
                },
            }),
        ),
        "in-flight-reply-reminders" => put(
            root,
            "reply-reminders.json",
            json!({
                "schema": "agentctl-chat-reply-reminders/v1",
                "started_at_millis": 1,
                "reminded": [{"key": k.clone(), "reply_id": "r1", "at_millis": 1}],
                "pending": {
                    "message_id": format!("chat-reminder-{k}"),
                    "keys": [k], "prompt": "p",
                },
            }),
        ),
        "owner-alarm-present" => put(
            root,
            "owner-alarm.json",
            json!({
                "schema": "agentctl-chat-owner-alarm/v1",
                "episode": {"fingerprint": "x", "started_at_millis": 1},
            }),
        ),
        // Corrupt alarm state is open work, never a whole-command
        // refusal and never empty. It's written privately, so the
        // row proves the JSON rather than the permissions.
        "owner-alarm-unreadable" => write_private(&root.join("owner-alarm.json"), "{"),
        "unresolved-gap" => put(
            root,
            "gap.json",
            json!({
                "version": 1, "phase": "unresolved", "provider_sequence": 1,
                "delivery_id": "d1", "proposed_cursor": "cursor-1",
                "reasons": ["gap"], "batch_fingerprint": k, "observed_at_millis": 1,
            }),
        ),
        "boundary-mismatch" => {
            // A mismatch counts only while it still names the
            // checkpoint, so the checkpoint moves first, through the
            // typed writer that validates it.
            let state = BridgeState::inspect(root).unwrap();
            let mut checkpoint = state.read_checkpoint().unwrap();
            checkpoint.cursor = Some("cursor-1".to_owned());
            checkpoint.host_batch_sequence = 1;
            checkpoint.boundary_batch_fingerprint = Some(k.clone());
            checkpoint.boundary_event_count = 1;
            state.persist_checkpoint(&mut checkpoint).unwrap();
            drop(state);
            put(
                root,
                "boundary-mismatch.json",
                json!({
                    "version": 1, "cursor": "cursor-1", "host_batch_sequence": 1,
                    "saved_batch_fingerprint": k, "saved_event_count": 1,
                    "saved_message_count": 0,
                    "offered_batch_fingerprint": "b".repeat(64),
                    "offered_event_count": 1, "offered_checkpoint_only": false,
                    "provider_sequence": 1, "delivery_id": "d1",
                    "observed_at_millis": 1,
                }),
            );
        }
        "admission" => put(
            root,
            "admission.json",
            json!({
                "version": 1, "prior_cursor": null, "prior_host_batch_sequence": 0,
                "target_cursor": "cursor-1", "host_batch_sequence": 1,
                "provider_sequence": 1, "delivery_id": "d1", "event_count": 1,
                "batch_fingerprint": k, "requests": [], "prepared_at_millis": 1,
            }),
        ),
        "pending-repoint" => put(
            root,
            "target.json",
            json!({
                "version": 1,
                "request": {
                    "generation": 1, "agent_name": "lane-new",
                    "previous_agent": "coordinator", "requested_by": "operator",
                    "requested_at_millis": 1,
                },
            }),
        ),
        "pending-rebind" => put(
            root,
            "rebind.json",
            json!({
                "version": 1,
                "pending": {
                    "operation_id": operation,
                    "requested_at_millis": 1, "requested_by": "operator",
                    "unrestricted": false, "channel_id": "spaces/example",
                    "thread_id": "spaces/example/threads/1",
                    "root_message_id": "spaces/example/messages/1",
                    "agent_name": "lane-new", "agent_token": "t-lane",
                    "bridge_target": "coordinator", "old": null,
                },
            }),
        ),
        "unconfirmed-commit-receipts" => put(
            root,
            "commit-receipts/slot-000.json",
            json!({
                "version": 1, "phase": "prepared", "host_batch_sequence": 1,
                "provider_sequence": 1, "delivery_id": "d1", "cursor": "cursor-1",
                "event_count": 1, "batch_fingerprint": k, "prepared_at_millis": 1,
            }),
        ),
        "incomplete-retirements" => put(
            root,
            "retirements/slot-0000.json",
            json!({
                "version": 2, "phase": "prepared", "retirement_sequence": 1,
                "request_key": k.clone(), "message_fingerprint": "b".repeat(64),
                "reply_nonce": "a".repeat(22), "admitted_cursor": "cursor-1",
                "request_bytes": 1, "reply_bytes": 0, "reply_count": 0,
                "delivery_message_id": format!("chat-{k}"), "reply_chunk_count": 0,
                "reply_receipts_digest": "c".repeat(64), "prepared_at_millis": 1,
            }),
        ),
        "relay-failures" => put(
            root,
            "relay-failures.json",
            json!({"failures": {"m1": {"count": 1}}}),
        ),
        "relay-alarms" => put(
            root,
            "relay-alarms.json",
            json!({"alarms": [{
                "message_id": "m1", "channel_id": "c", "sender_id": "s",
                "detail": "d", "attempts": 1, "at_millis": 1,
            }]}),
        ),
        _ => unreachable!("{label}"),
    }
}

#[test]
fn deregister_every_other_open_class_needs_the_write_off_flag() {
    // Each class alone: the dry run still proves a plan, the apply
    // without the flag refuses before a journal, and the same apply
    // with it completes. Holding every other class at zero is what
    // makes a row prove its own class, and it's how a fixture that
    // quietly leaves a second record gets caught.
    let rows = [
        ("reply-pending", "unsent_replies"),
        ("reply-sending", "unsent_replies"),
        ("reply-held", "unsent_replies"),
        ("ack-pending", "acknowledgements"),
        ("ack-sending", "acknowledgements"),
        ("active-thread-bindings", "active_thread_bindings"),
        ("unexpired-grants", "unexpired_grants"),
        ("pending-receipt-reactions", "pending_receipt_reactions"),
        ("pending-rejection-reactions", "pending_rejection_reactions"),
        ("queued-bang-posts", "queued_bang_posts"),
        (
            "pending-reply-window-closures",
            "pending_reply_window_closures",
        ),
        ("in-flight-reply-notices", "in_flight_reply_notices"),
        ("in-flight-reply-reminders", "in_flight_reply_reminders"),
        ("owner-alarm-present", "owner_alarm_episode"),
        ("owner-alarm-unreadable", "owner_alarm_episode"),
        ("unresolved-gap", "unresolved_gap"),
        ("boundary-mismatch", "boundary_mismatch"),
        ("admission", "admission"),
        ("pending-repoint", "pending_repoint"),
        ("pending-rebind", "pending_rebind"),
        ("unconfirmed-commit-receipts", "unconfirmed_commit_receipts"),
        ("incomplete-retirements", "incomplete_retirements"),
        ("relay-failures", "relay_failures"),
        ("relay-alarms", "relay_alarms"),
    ];
    // The table covers the inventory, not merely a long list.
    let covered: BTreeSet<&str> = rows.iter().map(|(_, class)| *class).collect();
    assert_eq!(
        covered,
        OPEN_CLASSES.iter().copied().collect::<BTreeSet<_>>(),
        "a class has no row"
    );
    for (label, class) in rows {
        let (registry, root, _key) = fixture(&format!("deregister-open-{label}"), "native", false);
        inject_open_work(&root, label);
        let (report, code) = deregister(&options(&registry)).unwrap();
        assert_eq!(code, 0, "{label}: {report}");
        assert_eq!(report["requires_write_off"], true, "{label}: {report}");
        assert_eq!(
            report["plan"]["open_requests"],
            json!([]),
            "{label}: {report}"
        );
        let work = report["plan"]["open_work"].as_object().unwrap();
        assert_eq!(work.len(), OPEN_CLASSES.len(), "{label}: {report}");
        for other in OPEN_CLASSES {
            assert_eq!(
                work.get(other).unwrap()["count"],
                u64::from(other == class),
                "{label}: {other} in {report}"
            );
        }
        let row = work.get(class).unwrap();
        match label {
            "reply-pending" => {
                assert_eq!(row["pending"], 1, "{report}");
                assert_eq!(row["held"], 0, "{report}");
                assert_eq!(row["sending"], 0, "{report}");
                assert_eq!(row["sending_may_have_been_posted"], false, "{report}");
            }
            "reply-sending" => {
                assert_eq!(row["pending"], 0, "{report}");
                assert_eq!(row["sending"], 1, "{report}");
                assert_eq!(row["sending_may_have_been_posted"], true, "{report}");
            }
            "reply-held" => {
                assert_eq!(row["pending"], 1, "{report}");
                assert_eq!(row["held"], 1, "{report}");
                assert_eq!(row["sending"], 0, "{report}");
            }
            "ack-pending" => {
                assert_eq!(row["pending"], 1, "{report}");
                assert_eq!(row["sending"], 0, "{report}");
            }
            "ack-sending" => {
                assert_eq!(row["pending"], 0, "{report}");
                assert_eq!(row["sending"], 1, "{report}");
            }
            "owner-alarm-present" => assert_eq!(row["state"], "present", "{report}"),
            "owner-alarm-unreadable" => assert_eq!(row["state"], "unreadable", "{report}"),
            "pending-reply-window-closures" => {
                assert_eq!(row["dropped_batches"], 0, "{report}");
            }
            _ => {}
        }
        let mut apply = apply_options(&registry, &report);
        let destination = apply.archive_to.clone().unwrap();
        apply.write_off_open_work = false;
        let (refused, code) = deregister(&apply).unwrap();
        assert_refused(
            &refused,
            code,
            "open work needs --write-off-open-work",
            label,
        );
        no_journal(&root);
        apply.write_off_open_work = true;
        let (done, code) = deregister(&apply).unwrap();
        assert_eq!(code, 0, "{label}: {done}");
        assert_eq!(done["stage"], "complete", "{label}: {done}");
        assert!(!root.exists() && destination.join("deregistration.json").is_file());
        fs::remove_dir_all(registry).unwrap();
    }
}

/// The pair fixtures' config: every reaction off, and lane-new
/// named, so the request would really tombstone a live queue
/// without protection.
fn lane_configuration() -> BridgeConfiguration {
    let mut configuration = config_without_reaction();
    configuration.receipt_reaction = ReactionSetting::Disabled;
    configuration.reject_reaction = ReactionSetting::Disabled;
    configuration.agent_name = "lane-new".to_owned();
    configuration
}

/// One message admitted and confirmed in two bridges, which keeps
/// one key and one queue ID between them.
fn pair(name: &str) -> (PathBuf, PathBuf, PathBuf, String) {
    let (registry, root, _key) = fixture(name, "native", false);
    fs::remove_dir_all(&root).unwrap();
    let successor = registry.join("bridges/new");
    let mut keys = Vec::new();
    for state in [&root, &successor] {
        let bridge = BridgeState::initialize(state, lane_configuration()).unwrap();
        keys.push(admit_confirmed(&bridge));
    }
    assert_eq!(keys[0], keys[1], "one message, one key");
    (registry, root, successor, keys.remove(0))
}

/// A sent reply in the successor, whose copy is delivered and
/// unclosed. A delivered request with a sent reply isn't open
/// there, so coverage can only come from the reply itself.
fn cover_by_sent_reply(successor: &Path, key: &str) {
    rewrite_request(successor, key, |record| {
        record.phase = RequestPhase::Delivered;
    });
    let state = BridgeState::inspect(successor).unwrap();
    let mut reply = ReplyRecord::new(key, 1, "done".to_owned()).unwrap();
    reply.phase = ReplyPhase::Sent;
    reply.provider_message_id = Some("spaces/example/messages/reply-1".to_owned());
    reply.sent_at_millis = Some(reply.captured_at_millis);
    reply.validate(key, 1).unwrap();
    write_document(&state.reply_path(key, 1), &reply).unwrap();
}

#[test]
fn deregister_a_sent_reply_covers_and_another_class_still_needs_the_flag() {
    // The control first: the same request with nobody else holding
    // its key derives one live queue and earns a real tombstone.
    // Without it, an empty queue below could mean a broken target
    // rather than protection.
    let (registry, root, _key) = fixture("deregister-solo-lane", "native", false);
    fs::remove_dir_all(&root).unwrap();
    let key = {
        let bridge = BridgeState::initialize(&root, lane_configuration()).unwrap();
        admit_confirmed(&bridge)
    };
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let row = &report["plan"]["open_requests"][0];
    assert_eq!(row["target_agent"], "lane-new", "{report}");
    assert_eq!(row["successor_covered"], false, "{report}");
    assert_eq!(row["queue_id_protected"], false, "{report}");
    let queues = row["queues"].as_array().unwrap();
    assert_eq!(queues.len(), 1, "{report}");
    assert_eq!(queues[0]["kind"], "live", "{report}");
    assert_eq!(queues[0]["agent"], "lane-new", "{report}");
    assert_eq!(queues[0]["state"], "absent", "{report}");
    assert_eq!(queues[0]["verdict"], "not_typed", "{report}");
    let (done, code) = deregister(&apply_options(&registry, &report)).unwrap();
    assert_eq!(code, 0, "{done}");
    assert!(
        registry
            .join(format!("agents/lane-new/queue/cancel/chat-{key}.json"))
            .is_file(),
        "the unprotected queue ID really was tombstoned"
    );
    fs::remove_dir_all(registry).unwrap();

    // Covered by a sent reply, and nothing else open, so the bridge
    // archives without the flag.
    let (registry, root, successor, key) = pair("deregister-sent-reply");
    cover_by_sent_reply(&successor, &key);
    let mut dry = options(&registry);
    dry.successor_state = Some(successor.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    let row = &report["plan"]["open_requests"][0];
    assert_eq!(row["target_agent"], "lane-new", "{report}");
    assert_eq!(row["successor_covered"], true, "{report}");
    assert_eq!(row["queue_id_protected"], true, "{report}");
    assert_eq!(row["queues"], json!([]), "{report}");
    for class in OPEN_CLASSES {
        assert_eq!(
            report["plan"]["open_work"][class]["count"], 0,
            "{class} in {report}"
        );
    }
    assert_eq!(report["requires_write_off"], false, "{report}");
    let mut apply = apply_options(&registry, &report);
    apply.successor_state = Some(successor.clone());
    apply.write_off_open_work = false;
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    assert!(!root.exists() && successor.is_dir());
    queue_untouched(&registry);
    fs::remove_dir_all(registry).unwrap();

    // A successor covers a request only. Another open class beside
    // the covered request still needs the flag.
    let (registry, root, successor, key) = pair("deregister-covered-beside");
    cover_by_sent_reply(&successor, &key);
    put(
        &root,
        "relay-failures.json",
        json!({"failures": {"m1": {"count": 1}}}),
    );
    let mut dry = options(&registry);
    dry.successor_state = Some(successor.clone());
    let (report, code) = deregister(&dry).unwrap();
    assert_eq!(code, 0, "{report}");
    let row = &report["plan"]["open_requests"][0];
    assert_eq!(row["successor_covered"], true, "{report}");
    assert_eq!(row["queues"], json!([]), "{report}");
    assert_eq!(report["plan"]["open_work"]["relay_failures"]["count"], 1);
    assert_eq!(report["requires_write_off"], true, "{report}");
    let mut apply = apply_options(&registry, &report);
    apply.successor_state = Some(successor);
    apply.write_off_open_work = false;
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "open work needs --write-off-open-work",
        "covered beside relay failures",
    );
    no_journal(&root);
    queue_untouched(&registry);
    apply.write_off_open_work = true;
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    queue_untouched(&registry);
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_settled_and_closed_copies_protect_without_covering() {
    // Protection alone isn't coverage. The named successor holds
    // the key, so no queue is derived and the ID stays untouched,
    // but neither copy is open or answered there, so the flag is
    // still needed. The solo control above is what shows the empty
    // queue means protection rather than a target nobody holds. The
    // unnamed row stands in the successor test above.
    for label in ["settled", "closed-unanswered"] {
        let (registry, root, successor, key) = pair(&format!("deregister-{label}"));
        rewrite_request(&successor, &key, |record| {
            record.phase = RequestPhase::Delivered;
            if label == "settled" {
                // The validator ties the kind to the phase and the
                // time to admission, whose stamp is real time rather
                // than the pinned clock.
                record.settlement = Some(RequestSettlement {
                    kind: SettlementKind::Delivered,
                    by: "operator".to_owned(),
                    at_millis: record.admitted_at_millis,
                    reason: None,
                    unknown: Default::default(),
                });
            } else {
                record.reply_closed = true;
            }
        });
        let mut dry = options(&registry);
        dry.successor_state = Some(successor.clone());
        let (report, code) = deregister(&dry).unwrap();
        assert_eq!(code, 0, "{label}: {report}");
        let row = &report["plan"]["open_requests"][0];
        assert_eq!(row["target_agent"], "lane-new", "{label}: {report}");
        assert_eq!(row["successor_covered"], false, "{label}: {report}");
        assert_eq!(row["queue_id_protected"], true, "{label}: {report}");
        assert_eq!(row["queues"], json!([]), "{label}: {report}");
        assert_eq!(report["requires_write_off"], true, "{label}: {report}");

        let mut apply = apply_options(&registry, &report);
        apply.successor_state = Some(successor.clone());
        apply.write_off_open_work = false;
        let (refused, code) = deregister(&apply).unwrap();
        assert_refused(
            &refused,
            code,
            "open work needs --write-off-open-work",
            label,
        );
        no_journal(&root);
        queue_untouched(&registry);
        apply.write_off_open_work = true;
        let (done, code) = deregister(&apply).unwrap();
        assert_eq!(code, 0, "{label}: {done}");
        assert_eq!(done["stage"], "complete", "{label}: {done}");
        assert!(!root.exists() && successor.is_dir(), "{label}");
        queue_untouched(&registry);
        fs::remove_dir_all(registry).unwrap();
    }
}

#[test]
fn deregister_an_unrequired_write_off_flag_is_journaled_and_matched() {
    // The flag is accepted where nothing requires it, waives no
    // other refusal, and is journaled as given, so a resume has to
    // repeat it exactly.
    let (registry, root, _key) = fixture("deregister-unrequired-flag", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["requires_write_off"], false, "{report}");
    let apply = apply_options(&registry, &report);
    assert!(apply.write_off_open_work);
    let destination = apply.archive_to.clone().unwrap();

    // Both parents privately, or the retry below would refuse on
    // privacy rather than complete.
    make_directory(destination.parent().unwrap().parent().unwrap(), 0o700);
    make_directory(destination.parent().unwrap(), 0o700);
    make_directory(&destination, 0o700);
    let (refused, code) = deregister(&apply).unwrap();
    assert_refused(
        &refused,
        code,
        "already exists; nothing was changed",
        "the flag waives nothing",
    );
    no_journal(&root);
    fs::remove_dir(&destination).unwrap();

    // The parents apply needed anyway don't change the digest.
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    assert_eq!(
        done["requires_write_off"], false,
        "the report keeps the plan's answer, not the flag's: {done}"
    );
    let journal_path = destination.join("deregistration.json");
    let mut journal: Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    assert_eq!(journal["write_off_open_work"], true, "{journal}");
    assert_eq!(journal["requires_write_off"], false, "{journal}");

    // A crash during completion marking, then a resume that drops
    // the flag. The match runs before the locks, so it changes
    // nothing at all.
    journal["stage"] = json!("claims_removed");
    journal["completed_at_millis"] = Value::Null;
    write_private(&journal_path, &journal.to_string());
    let before = tree(&destination);
    let mut dropped = apply.clone();
    dropped.write_off_open_work = false;
    let (refused, code) = deregister(&dropped).unwrap();
    assert_eq!(code, 75, "{refused}");
    assert!(
        refused["refused"]
            .as_str()
            .unwrap()
            .contains("this apply differs from the journal; rerun the original apply command"),
        "{refused}"
    );
    assert_eq!(tree(&destination), before, "a differing resume changed it");

    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["stage"], "complete");
    assert_eq!(done["requires_write_off"], false, "{done}");
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn deregister_future_and_copied_journals_are_unchecked_and_fenced() {
    // A corrupt journal stands in its own test above. These three
    // parse and carry a matching plan digest, so only the schema,
    // the inode, or the place refuses each of them.
    let (registry, root, _key) = fixture("deregister-journal-shapes", "native", false);
    let (report, code) = deregister(&options(&registry)).unwrap();
    assert_eq!(code, 0, "{report}");
    let apply = apply_options(&registry, &report);
    let destination = apply.archive_to.clone().unwrap();
    let (done, code) = deregister(&apply).unwrap();
    assert_eq!(code, 0, "{done}");
    let journal_path = destination.join("deregistration.json");
    let untouched = fs::read_to_string(&journal_path).unwrap();

    // Future: only the schema changes, and it sits outside the
    // plan, so the digest still matches. The archive has no claim
    // after apply, so it gets claimed again or discovery can't see
    // it at all.
    let mut journal: Value = serde_json::from_str(&untouched).unwrap();
    journal["schema"] = json!("agentctl-chat-deregistration/v2");
    write_private(&journal_path, &journal.to_string());
    std::os::unix::fs::symlink(&destination, registry.join("bridges/future")).unwrap();
    // Copied to a fresh bridge at the old place, where the place
    // matches and only the inode doesn't, and to another bridge,
    // where neither does.
    drop(BridgeState::initialize(&root, config()).unwrap());
    write_private(&root.join("deregistration.json"), &untouched);
    let elsewhere = registry.join("bridges/new");
    drop(BridgeState::initialize(&elsewhere, config()).unwrap());
    write_private(&elsewhere.join("deregistration.json"), &untouched);

    let places = [("future", destination), ("old", root), ("new", elsewhere)];
    let discovery = crate::chat_lookup::discovery_for_registry_with_index(&registry, None);
    assert!(
        discovery.candidates.is_empty(),
        "no journal-bearing state is a candidate: {:?}",
        discovery.candidates
    );
    assert_eq!(
        discovery.evidence.len(),
        places.len(),
        "{:?}",
        discovery.evidence
    );
    for (entry, place) in &places {
        let canonical = fs::canonicalize(place).unwrap();
        assert!(
            discovery.unchecked.contains(&canonical),
            "{entry} isn't unchecked: {:?}",
            discovery.unchecked
        );
        let evidence = discovery
            .evidence
            .iter()
            .find(|row| row.entry_name.as_deref() == Some(*entry))
            .unwrap_or_else(|| panic!("{entry} has no evidence: {:?}", discovery.evidence));
        assert_eq!(evidence.code, "deregistration_unreadable", "{entry}");
        assert_eq!(evidence.scope, "own", "{entry}");
        assert_eq!(evidence.path, canonical, "{entry}");
        assert_eq!(
            evidence.deregistration_stage.as_deref(),
            Some("unreadable"),
            "{entry}"
        );

        assert_eq!(
            deregistration(place).code(),
            Some("deregistration_unreadable"),
            "{entry}"
        );
        let state = BridgeState::inspect(place).unwrap();
        assert_eq!(
            state.status().unwrap()["deregistration"]["stage"],
            "unreadable",
            "{entry}"
        );
        let health = crate::chat_service::health::journal_health(
            place,
            &registry,
            crate::chat_service::health::HealthOptions {
                stale_after: Duration::from_secs(300),
            },
        )
        .unwrap();
        assert_eq!((health.verdict, health.exit_code()), ("down", 1), "{entry}");
        assert_eq!(health.document["deregistration"]["stage"], "unreadable");
        // The fence reads journal presence rather than a decoded
        // journal, so it holds for every shape.
        let error = state.begin_mutation().err().unwrap();
        assert!(
            error.to_string().contains("holds a deregistration journal"),
            "{entry}: {error}"
        );
    }
    fs::remove_dir_all(registry).unwrap();
}
