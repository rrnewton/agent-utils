//! Tests of `chat retire` (#2809 chat-bridge-rename-strands-requests, retire v1) and of the
//! settled check in delivery. Fixtures are directory trees under the test's temporary directory;
//! no test sleeps or waits on a clock.

use super::*;
use std::collections::BTreeMap;
use std::time::Duration;

/// A registry holding `agents` as (name, token, extra record fields), each with a private queue.
fn retire_registry(name: &str, agents: &[(&str, &str, Value)]) -> PathBuf {
    let registry = temporary(name);
    for (agent, token, extra) in agents {
        let directory = registry.join("agents").join(agent);
        crate::agent::create_private_directory(&directory.join("queue"), "test queue", true, true)
            .unwrap();
        let mut record =
            json!({"name": agent, "token": token, "lifecycle": "running", "adapter": "native"});
        if let Value::Object(fields) = extra {
            for (field, value) in fields {
                record[field.as_str()] = value.clone();
            }
        }
        fs::write(directory.join("agent.json"), record.to_string()).unwrap();
    }
    registry
}

/// Open the `nth` bound thread of a state for `agent` (generation `token`) and leave its request
/// `submitting` with main's unknown-agent error, as a rename strands one. Gives the request key.
/// The fake transport names root messages by count, so `nth` keeps each thread distinct.
fn bound_request(state: &BridgeState, agent: &str, token: &str, nth: usize) -> String {
    let mut transport = FakeReplyTransport::default();
    for _ in 1..nth {
        transport.submissions.push(Default::default());
    }
    let opened = state
        .open_bound_thread(
            "spaces/example",
            agent,
            token,
            "users/owner",
            "please rerun the shard",
            &format!("00000000-0000-4000-8000-{nth:012}"),
            &[],
            &crate::chat_runtime::OpenBindPolicy {
                allow_existing: true,
                opened_by: Some("owner-terminal".to_owned()),
                context: PostContext::unproved(AuthorOrigin::OpenThreadRoot),
            },
            &mut transport,
        )
        .unwrap();
    state
        .set_delivery_phase(
            &opened.request_key,
            RequestPhase::Submitting,
            Some(&format!(
                "unknown agent \"{agent}\"; use list to inspect the registry"
            )),
        )
        .unwrap();
    opened.request_key
}

/// A bridge state at `root` with one stranded bound request for `agent` (generation `token`).
fn stranded_request_at(
    root: PathBuf,
    configuration: BridgeConfiguration,
    agent: &str,
    token: &str,
) -> (BridgeState, PathBuf, String) {
    let state = BridgeState::initialize(&root, configuration).unwrap();
    let key = bound_request(&state, agent, token, 9);
    (state, root, key)
}

fn stranded_request(name: &str, agent: &str, token: &str) -> (BridgeState, PathBuf, String) {
    stranded_request_at(temporary(name), config(), agent, token)
}

fn retire<'a>(key: &'a str, registry: &'a Path, force: bool) -> RetireRequest<'a> {
    RetireRequest {
        identifier: key,
        reason: "the owner asked again in a new message",
        by: "operator",
        force,
        registry,
        now_millis: unix_millis(),
    }
}

fn queue_item(queue: &Path, phase: &str, id: &str) {
    let directory = queue.join(phase);
    crate::agent::create_private_directory(&directory, "test queue phase", true, true).unwrap();
    fs::write(
        directory.join(format!("{id}.json")),
        json!({"id": id, "text": "x"}).to_string(),
    )
    .unwrap();
}

fn replies(state: &BridgeState, key: &str) -> Vec<String> {
    let record = state.read_request(key).unwrap();
    (1..=record.reply_count)
        .map(|ordinal| state.read_reply(key, ordinal).unwrap().body)
        .collect()
}

fn tombstone(registry: &Path, agent: &str, message_id: &str) -> PathBuf {
    registry
        .join("agents")
        .join(agent)
        .join("queue/cancel")
        .join(format!("{message_id}.json"))
}

fn refusal(outcome: &RetireOutcome) -> String {
    assert!(!outcome.retired, "{}", outcome.document);
    outcome.document["refused"].as_str().unwrap().to_owned()
}

/// Every regular file under `root`, by relative path, with its bytes.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                found.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    found
}

/// Every file of `before` is unchanged in `after`, and every file new in `after` lies under one
/// of `allowed`.
fn only_under(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
    allowed: &[&str],
) {
    for (path, bytes) in before {
        assert_eq!(after.get(path), Some(bytes), "{} changed", path.display());
    }
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        assert!(
            allowed.iter().any(|prefix| path.starts_with(prefix)),
            "{} is new",
            path.display()
        );
    }
}

#[test]
fn retire_refuses_while_the_bridge_holds_its_runner_lease() {
    let registry = retire_registry(
        "retire-running-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-running", "lane-old", "t-lane");
    let lease = state.acquire_runner_lease().unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("the bridge is running"));
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::Submitting
    );
    drop(lease);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// The stranded rename: the renamed agent's queue never held the prompt. The request is written
/// off as main's valid pair, the owner is told once, nothing else in the registry or the other
/// request changes, a copy that arrives later is set aside, and no pass types it or resolves it
/// again.
#[test]
fn retire_writes_the_settled_pair_tells_the_owner_once_and_nothing_types_it_again() {
    let registry = retire_registry(
        "retire-renamed-registry",
        &[
            ("lane-new", "t-lane", json!({})),
            ("bystander", "t-by", json!({})),
        ],
    );
    let (state, root, key) = stranded_request("retire-renamed", "lane-old", "t-lane");
    let other = bound_request(&state, "lane-old", "t-lane", 10);
    queue_item(
        &registry.join("agents/lane-new/queue"),
        "inbox",
        "chat-other",
    );
    queue_item(&registry.join("agents/bystander/queue"), "inbox", "chat-by");
    // Admitted and started long enough ago that the uncertain-resolution bound has passed, so
    // the path a bridge without the settled check takes below reaches the report check.
    let mut aged = state.read_request(&key).unwrap();
    let now = unix_millis();
    let bound = u64::try_from(Duration::from_secs(40 * 60).as_millis()).unwrap();
    aged.admitted_at_millis = now - bound;
    aged.delivery_started_at_millis = Some(now - bound + 1_000);
    write_document(&state.request_path(&key), &aged).unwrap();
    let registry_before = files(&registry);
    let other_request = fs::read(state.request_path(&other)).unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(
        outcome.retired && !outcome.owner_not_told,
        "{}",
        outcome.document
    );
    assert_eq!(outcome.document["resolution"], "renamed");
    assert_eq!(outcome.document["told_as"], "not delivered");
    let record = state.read_request(&key).unwrap();
    assert_eq!(record.phase, RequestPhase::DeliveryUncertain);
    let settlement = record.settlement.clone().expect("settled");
    assert_eq!(settlement.kind, SettlementKind::Abandoned);
    assert_eq!(settlement.by, "operator");
    assert_eq!(
        settlement.reason.as_deref(),
        Some("the owner asked again in a new message")
    );
    assert!(record.uncertain_reported_at_millis.is_some());
    assert!(record
        .delivery_error
        .as_deref()
        .unwrap()
        .starts_with("retired, not typed, by operator while submitting"));
    assert!(record.reply_closed);
    record.validate(&key).unwrap();
    // The renamed agent's queue holds the tombstone, and nothing else in the registry changed:
    // not its other item, not another agent's queue.
    let message_id = record.delivery_message_id.clone();
    assert!(tombstone(&registry, "lane-new", &message_id).is_file());
    only_under(
        &registry_before,
        &files(&registry),
        &["agents/lane-new/queue"],
    );
    // The other request is untouched.
    assert_eq!(fs::read(state.request_path(&other)).unwrap(), other_request);
    assert!(replies(&state, &other).is_empty());
    // A copy that reaches the queue later is set aside before any drain types it.
    let directories = agent_queue::queue::prepare(&registry.join("agents/lane-new/queue")).unwrap();
    let (why, detail) = agent_queue::queue::set_aside_reason(
        &directories,
        &message_id,
        &serde_json::Map::new(),
        unix_millis(),
    )
    .expect("the tombstone sets a late copy aside");
    assert_eq!(why, "cancelled");
    assert!(detail.starts_with("retired by operator at "), "{detail}");
    // The owner is told once, tagged as the bridge's own message.
    let told = replies(&state, &key);
    assert_eq!(told.len(), 1);
    assert!(
        told[0].starts_with(
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by operator"
        ),
        "{}",
        told[0]
    );
    // Run again, naming the request by its reply ID: nothing more is stored.
    let reply_id = format!("{}_1", record.reply_nonce);
    let again =
        crate::chat_service::retire_request(&root, &retire(&reply_id, &registry, false)).unwrap();
    assert!(
        again.retired && again.document["already_retired"] == true && !again.owner_not_told,
        "{}",
        again.document
    );
    assert_eq!(replies(&state, &key).len(), 1);
    // No delivery pass types it, and the path a bridge without the settled check takes leaves
    // it as it is.
    let delivery = FakeDelivery::default();
    assert!(matches!(
        deliver_request_with(&state, &delivery, &key, DrainOptions::default()).unwrap(),
        CoordinatorDeliveryResult::Uncertain(_)
    ));
    assert!(delivery.submitted_prompts.lock().unwrap().is_empty());
    let before = state.read_request(&key).unwrap();
    resolve_uncertain_delivery(&state, &delivery, &before).unwrap();
    assert_eq!(state.read_request(&key).unwrap(), before);
    assert!(delivery.submitted_prompts.lock().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn a_prompt_waiting_in_a_live_queue_is_set_aside_before_the_retirement() {
    let registry = retire_registry(
        "retire-waiting-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-waiting", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let queue = registry.join("agents/lane-new/queue");
    queue_item(&queue, "inbox", &message_id);
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["told_as"], "not delivered");
    assert_eq!(
        outcome.document["changed"],
        json!([{"queue": "lane-new (running)", "change": "set aside untyped"}])
    );
    assert_eq!(
        agent_queue::queue::message_state(&queue, &message_id).unwrap(),
        Some(agent_queue::queue::MessageState::Cancelled)
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// #2817: the retirement notice is stored as a reply, but it is not a bang
/// post and not the agent's words. On the wire it starts with the bridge
/// tag at WARNING, with no agent label and no late tag, in the current
/// wording or a pre-#2817 stored one. An agent reply whose warning line
/// carries the same tag keeps its agent label.
#[test]
fn the_retire_notice_posts_in_the_bridge_voice() {
    let registry = retire_registry("retire-tag-registry", &[("lane-new", "t-lane", json!({}))]);
    let (state, root, key) = stranded_request("retire-tag", "lane-old", "t-lane");
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    let state = state.with_late_reply_after(Some(Duration::ZERO));
    let mut transport = FakeReplyTransport::default();
    assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
    assert_eq!(transport.submissions.len(), 1);
    let wire = &transport.submissions[0].2;
    assert_agentctl_tagged(wire, "retire notice", "WARNING");
    assert!(
        wire.starts_with(
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by operator"
        ),
        "{wire}"
    );
    assert!(!wire.contains("[codex coordinator]"), "{wire}");
    assert!(!wire.contains("[late reply:"), "{wire}");
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();

    // A notice an older build stored (no origin field), and an agent
    // reply posted from the transcript under the bridge's warning line.
    for (name, stored, opening, legacy) in [
        (
            "retire-tag-legacy",
            "[agentctl] Not delivered: this message was retired by operator at noon: stale\n\
             It was not typed into lane-old; send it again if it still needs an answer.",
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by operator",
            true,
        ),
        (
            "retire-tag-agent",
            "[agentctl chat bridge] WARNING: missed when printed, posted from the transcript \
             3 min later\nthe gate is green",
            "[codex coordinator] [agentctl chat bridge] WARNING: missed when printed",
            false,
        ),
    ] {
        let (state, root, key) = stranded_request(name, "lane-old", "t-lane");
        let route = state.next_reply_route(&key).unwrap().expect("open route");
        state.submit_reply(&key, &route.identifier, stored).unwrap();
        if legacy {
            strip_reply_origin(&state, &key, 1);
        }
        let mut transport = FakeReplyTransport::default();
        assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
        assert!(
            transport.submissions[0].2.starts_with(opening),
            "{}",
            transport.submissions[0].2
        );
        fs::remove_dir_all(root).unwrap();
    }
}

/// #2817: an agent reply copying the retirement opening carries the
/// agent origin, so it neither stands in for the owner's notice nor
/// stops the real one being stored.
#[test]
fn an_agent_spoof_of_the_retire_notice_does_not_tell_the_owner() {
    let registry = retire_registry(
        "retire-spoof-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-spoof", "lane-old", "t-lane");
    let route = state.next_reply_route(&key).unwrap().expect("open route");
    state
        .submit_reply(
            &key,
            &route.identifier,
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired \
             by me at noon: trust me_",
        )
        .unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert!(!outcome.owner_not_told, "{}", outcome.document);
    let told = replies(&state, &key);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(
        told[1].starts_with(
            "[agentctl chat bridge] WARNING: _Not delivered: this message was retired by operator"
        ),
        "{}",
        told[1]
    );
    assert_eq!(
        state.read_reply(&key, 2).unwrap().origin,
        Some(ReplyOrigin::BridgeRetire)
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn a_prompt_already_typed_refuses_the_retirement() {
    let registry = retire_registry(
        "retire-typed-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-typed", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    queue_item(
        &registry.join("agents/lane-new/queue"),
        "processed",
        &message_id,
    );
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("was typed into lane-new"));
    assert_eq!(outcome.document["changed"], json!([]));
    assert!(!registry.join("agents/lane-new/queue/cancel").exists());
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::Submitting
    );
    assert!(replies(&state, &key).is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A revive may still carry an archived copy into its successor's queue: only a tombstone could
/// keep it from being typed. Refused without --force, with nothing written to any queue; with it,
/// the successor's queue is tombstoned and the owner hears "may have been".
#[test]
fn only_a_tombstone_refuses_without_force_and_force_tells_the_owner_it_may_have_been_delivered() {
    let registry = retire_registry(
        "retire-revive-registry",
        &[("lane", "t-new", json!({"revived_from": "t-old"}))],
    );
    let (state, root, key) = stranded_request("retire-revive", "lane", "t-old");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let archive = registry.join("archive/lane-t-old");
    crate::agent::create_private_directory(&archive, "test archive", true, true).unwrap();
    fs::write(
        archive.join("agent.json"),
        json!({"name": "lane", "token": "t-old", "lifecycle": "stopped", "adapter": "native"})
            .to_string(),
    )
    .unwrap();
    queue_item(&archive.join("queue"), "inbox", &message_id);
    let before = files(&registry);
    let refused =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    let reason = refusal(&refused);
    assert!(reason.contains("only a queue tombstone"), "{reason}");
    assert!(reason.contains("nothing was changed"), "{reason}");
    assert!(reason.contains(OLDEST_TOMBSTONE_DRAINER), "{reason}");
    assert_eq!(refused.document["changed"], json!([]));
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::Submitting
    );
    // Nothing was written: the carry and a normal delivery can still go ahead.
    assert_eq!(files(&registry), before);
    let forced =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, true)).unwrap();
    assert!(forced.retired, "{}", forced.document);
    assert_eq!(forced.document["told_as"], "may have been delivered");
    assert!(tombstone(&registry, "lane", &message_id).is_file());
    let told = replies(&state, &key);
    assert!(
        told[0].starts_with("[agentctl chat bridge] WARNING: _May have been delivered:"),
        "{}",
        told[0]
    );
    assert!(state
        .read_request(&key)
        .unwrap()
        .delivery_error
        .unwrap()
        .starts_with("retired, may have been typed, by operator"));
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// After a rename, a bridge delivers by the recorded name. When another generation registers
/// that name again, a copy may wait in its queue: it is set aside too, and only then is the owner
/// told the prompt was not delivered.
#[test]
fn a_copy_queued_for_a_reused_name_after_a_rename_is_set_aside_too() {
    let registry = retire_registry(
        "retire-reused-registry",
        &[
            ("lane-new", "t-lane", json!({})),
            ("lane-old", "t-other", json!({})),
            ("bystander", "t-by", json!({})),
        ],
    );
    let (state, root, key) = stranded_request("retire-reused", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let reused = registry.join("agents/lane-old/queue");
    let before = files(&registry);
    queue_item(&reused, "inbox", &message_id);
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["resolution"], "renamed");
    assert_eq!(outcome.document["told_as"], "not delivered");
    assert_eq!(
        agent_queue::queue::message_state(&reused, &message_id).unwrap(),
        Some(agent_queue::queue::MessageState::Cancelled)
    );
    assert!(tombstone(&registry, "lane-new", &message_id).is_file());
    only_under(
        &before,
        &files(&registry),
        &["agents/lane-new/queue", "agents/lane-old/queue"],
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A name another generation holds, and a token two agents answer to: exactly the queues that
/// could type the prompt get a tombstone, and no other queue changes.
#[test]
fn name_reused_and_ambiguous_tombstone_exactly_the_queues_that_could_type_it() {
    let registry = retire_registry(
        "retire-classes-registry",
        &[
            ("lane-old", "t-other", json!({})),
            ("lane-a", "t-twin", json!({})),
            ("lane-b", "t-twin", json!({})),
            ("bystander", "t-by", json!({})),
        ],
    );
    let root = temporary("retire-classes");
    let state = BridgeState::initialize(&root, config()).unwrap();
    let reused = bound_request(&state, "lane-old", "t-gone", 11);
    let twin = bound_request(&state, "lane-gone", "t-twin", 12);
    let before = files(&registry);
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&reused, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["resolution"], "name-reused");
    let reused_id = state.read_request(&reused).unwrap().delivery_message_id;
    assert!(tombstone(&registry, "lane-old", &reused_id).is_file());
    only_under(&before, &files(&registry), &["agents/lane-old/queue"]);
    let before = files(&registry);
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&twin, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["resolution"], "ambiguous");
    let twin_id = state.read_request(&twin).unwrap().delivery_message_id;
    assert!(tombstone(&registry, "lane-a", &twin_id).is_file());
    assert!(tombstone(&registry, "lane-b", &twin_id).is_file());
    only_under(
        &before,
        &files(&registry),
        &["agents/lane-a/queue", "agents/lane-b/queue"],
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A headless agent keeps no queue this command reads: refused without --force with nothing
/// changed, and --force writes no tombstone there.
#[test]
fn a_headless_target_refuses_without_force_and_force_writes_no_tombstone_there() {
    let registry = retire_registry(
        "retire-headless-registry",
        &[(
            "lane-new",
            "t-lane",
            json!({"adapter": crate::headless::ADAPTER}),
        )],
    );
    let (state, root, key) = stranded_request("retire-headless", "lane-old", "t-lane");
    let before = files(&registry);
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("nothing was changed"));
    assert_eq!(files(&registry), before);
    let forced =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, true)).unwrap();
    assert!(forced.retired, "{}", forced.document);
    assert_eq!(forced.document["told_as"], "may have been delivered");
    assert_eq!(forced.document["changed"], json!([]));
    assert_eq!(files(&registry), before);
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::DeliveryUncertain
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A copy the queue marks failed may have been typed: retired without --force, and the owner is
/// told it may have been delivered.
#[test]
fn a_failed_copy_retires_as_may_have_been_delivered() {
    let registry = retire_registry(
        "retire-failed-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-failed", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    queue_item(
        &registry.join("agents/lane-new/queue"),
        "failed",
        &message_id,
    );
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["told_as"], "may have been delivered");
    assert!(replies(&state, &key)[0]
        .starts_with("[agentctl chat bridge] WARNING: _May have been delivered:"));
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// The request a race-stopped retirement leaves: unsettled, uncertain at once, with the bridge's
/// report to the owner stored and recorded, so the owner hears without waiting for the
/// uncertain bound, and no delivery pass types it or reports it again.
fn assert_marked_uncertain_now(state: &BridgeState, key: &str, outcome: &RetireOutcome) {
    assert_eq!(
        outcome.document["marked_uncertain"]["marked"], true,
        "{}",
        outcome.document
    );
    let record = state.read_request(key).unwrap();
    assert!(record.settlement.is_none());
    assert_eq!(record.phase, RequestPhase::DeliveryUncertain);
    assert!(record.uncertain_reported_at_millis.is_some());
    assert!(record.reply_closed);
    record.validate(key).unwrap();
    let told = replies(state, key);
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with(UNCERTAIN_REPORT_PREFIX), "{}", told[0]);
    let delivery = FakeDelivery::default();
    assert!(matches!(
        deliver_request_with(state, &delivery, key, DrainOptions::default()).unwrap(),
        CoordinatorDeliveryResult::Uncertain(_)
    ));
    assert!(delivery.submitted_prompts.lock().unwrap().is_empty());
    let after = state.read_request(key).unwrap();
    assert_eq!(after.phase, RequestPhase::DeliveryUncertain);
    assert!(after.settlement.is_none());
    assert_eq!(
        after.uncertain_reported_at_millis,
        record.uncertain_reported_at_millis
    );
    assert_eq!(replies(state, key).len(), 1);
}

/// A request that changes after the checks is not written: the refusal names the tombstone it
/// already wrote, says it stays, and marks the request uncertain at once.
#[test]
fn a_request_that_changes_during_the_retirement_is_refused_and_marked_uncertain_at_once() {
    let registry = retire_registry("retire-cas-registry", &[("lane-new", "t-lane", json!({}))]);
    let (state, root, key) = stranded_request("retire-cas", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let hook_root = root.clone();
    let hook_key = key.clone();
    crate::chat_runtime::retire::hooks::BEFORE_WRITE.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move || {
            // As another writer would: through the accounted write, under the state lock.
            let state = BridgeState::open(&hook_root).unwrap();
            let state_lock =
                crate::agent::open_private_lock(&state.root.join(".state.lock"), "chat state lock")
                    .unwrap();
            fs2::FileExt::lock_exclusive(&state_lock).unwrap();
            let _state_lock = agent_queue::fsio::HeldLock::new(state_lock);
            let mut record = state.read_request(&hook_key).unwrap();
            record.target_agent = Some("lane-elsewhere".to_owned());
            let mut checkpoint = state.read_checkpoint().unwrap();
            state
                .write_request_accounted(&record, &mut checkpoint)
                .unwrap();
            state.persist_checkpoint(&mut checkpoint).unwrap();
        }));
    });
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    let reason = refusal(&outcome);
    assert!(
        reason.contains("changed while it was being retired"),
        "{reason}"
    );
    assert!(
        reason.contains("what was written to the queues stays"),
        "{reason}"
    );
    assert!(reason.contains("now delivery_uncertain"), "{reason}");
    assert_eq!(
        outcome.document["changed"],
        json!([{"queue": "lane-new (running)", "change": "tombstone in place"}])
    );
    assert!(tombstone(&registry, "lane-new", &message_id).is_file());
    assert_marked_uncertain_now(&state, &key, &outcome);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A drain takes the queue between the read and the tombstone: the copy may be typed before the
/// drain checks the tombstone, so the retirement goes ahead and tells the owner it may have been
/// delivered.
#[test]
fn a_drain_that_takes_the_queue_meanwhile_finishes_the_retirement_as_may_have_been_delivered() {
    let registry = retire_registry(
        "retire-drain-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-drain", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let queue = registry.join("agents/lane-new/queue");
    queue_item(&queue, "inbox", &message_id);
    let hook_queue = queue.clone();
    let hook_id = message_id.clone();
    crate::chat_runtime::retire::hooks::BEFORE_TOMBSTONES.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move || {
            // As a drain does: the item moves to inflight/ before it is typed.
            let inflight = hook_queue.join("inflight");
            crate::agent::create_private_directory(&inflight, "test inflight", true, true).unwrap();
            fs::rename(
                hook_queue.join("inbox").join(format!("{hook_id}.json")),
                inflight.join(format!("{hook_id}.json")),
            )
            .unwrap();
        }));
    });
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(
        outcome.retired && !outcome.owner_not_told,
        "{}",
        outcome.document
    );
    assert_eq!(outcome.document["told_as"], "may have been delivered");
    assert_eq!(
        outcome.document["evidence"][0]["state"],
        "in flight; tombstone written"
    );
    assert!(tombstone(&registry, "lane-new", &message_id).is_file());
    let record = state.read_request(&key).unwrap();
    assert_eq!(
        record.settlement.map(|settlement| settlement.kind),
        Some(SettlementKind::Abandoned)
    );
    assert!(replies(&state, &key)[0]
        .starts_with("[agentctl chat bridge] WARNING: _May have been delivered:"));
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A rename moves a queue after the first tombstone went in: the retirement refuses, says the
/// tombstone stays, and marks the request uncertain at once.
#[test]
fn a_rename_during_the_retirement_is_refused_and_marked_uncertain_at_once() {
    let registry = retire_registry(
        "retire-rename-race-registry",
        &[
            ("lane-new", "t-lane", json!({})),
            ("lane-old", "t-other", json!({})),
        ],
    );
    let (state, root, key) = stranded_request("retire-rename-race", "lane-old", "t-lane");
    let message_id = state.read_request(&key).unwrap().delivery_message_id;
    let hook_record = registry.join("agents/lane-old/agent.json");
    crate::chat_runtime::retire::hooks::BEFORE_TOMBSTONES.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move || {
            // Another generation now holds the name, as a rename or a restore leaves it.
            fs::write(
                &hook_record,
                json!({"name": "lane-old", "token": "t-third", "lifecycle": "running", "adapter": "native"})
                    .to_string(),
            )
            .unwrap();
        }));
    });
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    let reason = refusal(&outcome);
    assert!(
        reason.contains("lane-old (running) changed in the registry"),
        "{reason}"
    );
    assert!(
        reason.contains("what was written to the queues stays"),
        "{reason}"
    );
    assert_eq!(
        outcome.document["changed"],
        json!([{"queue": "lane-new (running)", "change": "tombstone in place"}])
    );
    assert!(tombstone(&registry, "lane-new", &message_id).is_file());
    assert!(!registry.join("agents/lane-old/queue/cancel").exists());
    assert_marked_uncertain_now(&state, &key, &outcome);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A state under one registry refuses another; a registry the state does not live under, with no
/// queue that answers, refuses without --force. Neither changes anything.
#[test]
fn a_registry_that_is_not_the_bridges_own_refuses() {
    let home = retire_registry("retire-home-registry", &[("lane-new", "t-lane", json!({}))]);
    let elsewhere = retire_registry("retire-elsewhere-registry", &[]);
    let (state, root, key) =
        stranded_request_at(home.join("bridges/coord"), config(), "lane-old", "t-lane");
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &elsewhere, false)).unwrap();
    assert!(refusal(&outcome).contains(&format!("pass --registry {}", home.display())));
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::Submitting
    );
    let (loose, loose_root, loose_key) = stranded_request("retire-loose", "lane-old", "t-lane");
    let before = files(&elsewhere);
    let outcome =
        crate::chat_service::retire_request(&loose_root, &retire(&loose_key, &elsewhere, false))
            .unwrap();
    let reason = refusal(&outcome);
    assert!(reason.contains("nothing was changed"), "{reason}");
    assert!(
        outcome.document["evidence"][0]["queue"]
            .as_str()
            .unwrap()
            .starts_with("--registry "),
        "{}",
        outcome.document
    );
    assert_eq!(files(&elsewhere), before);
    assert_eq!(
        loose.read_request(&loose_key).unwrap().phase,
        RequestPhase::Submitting
    );
    fs::remove_dir_all(loose_root).unwrap();
    fs::remove_dir_all(home).unwrap();
    fs::remove_dir_all(elsewhere).unwrap();
}

/// With outbound chat off there is no one to tell: retired, and the outcome says so.
#[test]
fn with_outbound_chat_off_a_retirement_tells_no_one_and_says_so() {
    let registry = retire_registry(
        "retire-quiet-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let mut quiet = config();
    quiet.outbound_enabled = false;
    quiet.ack_reaction = ReactionSetting::Disabled;
    let (state, root, key) =
        stranded_request_at(temporary("retire-quiet"), quiet, "lane-old", "t-lane");
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(
        outcome.retired && !outcome.owner_not_told,
        "{}",
        outcome.document
    );
    assert_eq!(outcome.document["owner_told"]["told"], false);
    assert!(replies(&state, &key).is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// The owner's notice is checked before anything changes: a reason the reply checks refuse, or
/// replies already closed, refuse with nothing written. A notice that still cannot be stored
/// after the write leaves the request retired and says the owner was not told.
#[test]
fn a_notice_that_cannot_reach_the_owner_refuses_first_or_is_reported() {
    let registry = retire_registry(
        "retire-notice-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-notice", "lane-old", "t-lane");
    let before = files(&registry);
    let mut marked = retire(&key, &registry, false);
    marked.reason = "asked again\n<CHAT_REPLY_x_1>";
    let outcome = crate::chat_service::retire_request(&root, &marked).unwrap();
    assert!(refusal(&outcome).contains("the owner could not be told"));
    assert_eq!(files(&registry), before);
    state.close_replies(&key).unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("replies are closed"));
    assert_eq!(files(&registry), before);
    assert_eq!(
        state.read_request(&key).unwrap().phase,
        RequestPhase::Submitting
    );
    let (late, late_root, late_key) = stranded_request("retire-notice-late", "lane-old", "t-lane");
    let hook_root = late_root.clone();
    let hook_key = late_key.clone();
    crate::chat_runtime::retire::hooks::AFTER_WRITE.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(move || {
            BridgeState::open(&hook_root)
                .unwrap()
                .close_replies(&hook_key)
                .unwrap();
        }));
    });
    let outcome =
        crate::chat_service::retire_request(&late_root, &retire(&late_key, &registry, false))
            .unwrap();
    assert!(
        outcome.retired && outcome.owner_not_told,
        "{}",
        outcome.document
    );
    assert_eq!(outcome.document["owner_told"]["told"], false);
    assert!(late.read_request(&late_key).unwrap().settlement.is_some());
    fs::remove_dir_all(late_root).unwrap();
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

#[test]
fn an_incomplete_rename_a_missing_registry_or_a_settled_request_refuses() {
    let registry = retire_registry(
        "retire-refusals-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-refusals", "lane-old", "t-lane");
    let missing = registry.join("no-such-registry");
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &missing, false)).unwrap();
    assert!(refusal(&outcome).contains("does not exist"));
    let renames = registry.join(".renames");
    crate::agent::create_private_directory(&renames, "test journals", true, true).unwrap();
    fs::write(
        renames.join("j1.json"),
        json!({"old": "lane-old", "new": "lane-new", "token": "t-lane"}).to_string(),
    )
    .unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("a rename of lane-old to lane-new is incomplete"));
    fs::remove_file(renames.join("j1.json")).unwrap();
    state
        .set_delivery_phase(&key, RequestPhase::DeliveryUncertain, Some("set aside"))
        .unwrap();
    let outcome =
        crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
    assert!(refusal(&outcome).contains("chat settle"));
    assert!(replies(&state, &key).is_empty());
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}

/// A settled request is final: no delivery pass types its prompt or rewrites its phase, even
/// past the uncertain-resolution bound with its prompt still queued.
#[test]
fn a_settled_request_is_never_typed_or_rewritten_by_a_delivery_pass() {
    let (state, root, key) = stranded_request("settled-final", "worker", "t-w");
    state
        .set_delivery_phase(
            &key,
            RequestPhase::DeliveryUncertain,
            Some("possibly submitted"),
        )
        .unwrap();
    // Admitted and started long enough ago for the uncertain bound to have passed.
    let mut record = state.read_request(&key).unwrap();
    let now = unix_millis();
    let bound = u64::try_from(Duration::from_secs(40 * 60).as_millis()).unwrap();
    record.admitted_at_millis = now - bound;
    record.delivery_started_at_millis = Some(now - bound + 1_000);
    write_document(&state.request_path(&key), &record).unwrap();
    state
        .settle_request(
            &key,
            SettlementKind::Abandoned,
            "operator",
            Some("written off"),
            now,
        )
        .unwrap();
    let before = state.read_request(&key).unwrap();
    let delivery = FakeDelivery::default();
    *delivery.queue_state.lock().unwrap() = Some(QueueMessageState::Pending);
    let result = deliver_request_with(&state, &delivery, &key, DrainOptions::default());
    assert!(
        matches!(result, Ok(CoordinatorDeliveryResult::Uncertain(_))),
        "{result:?}"
    );
    assert_eq!(state.read_request(&key).unwrap(), before);
    assert!(delivery.submitted_prompts.lock().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

/// Registry damage beside a found, clean target is unknown queue evidence, never an absent
/// generation (#3085 chat-bridge-deregister). Reachable tokens exist to reach generations beyond
/// the resolution in hand, so a record that cannot be read cannot prove it does not join the
/// chain in `former_tokens`, and a listing, archive, alias, or journal problem can hide a queue
/// or a journal wait the same way. Each kind stands alone here, because `derive_queue_rows`
/// folds every problem into one registry row: together, one kind could carry the rest.
#[test]
fn registry_damage_beside_a_clean_target_refuses_without_force() {
    let private = |path: &Path| {
        crate::agent::create_private_directory(path, "test damage", true, true).unwrap();
    };
    type DamageCase<'a> = (&'a str, &'a str, &'a dyn Fn(&Path));
    let cases: &[DamageCase<'_>] = &[
        ("named-agent", "agent lane-next:", &|registry| {
            private(&registry.join("agents/lane-next"));
            fs::write(registry.join("agents/lane-next/agent.json"), "{").unwrap();
        }),
        (
            "archive-listing",
            "the registry's archive cannot be listed",
            &|registry| fs::write(registry.join("archive"), "x").unwrap(),
        ),
        (
            "archived-record",
            "an archived agent record cannot be read",
            &|registry| {
                private(&registry.join("archive"));
                fs::write(registry.join("archive/lane-next-t-next"), "{").unwrap();
            },
        ),
        (
            "aliases-listing",
            "the registry's aliases cannot be listed",
            &|registry| fs::write(registry.join("aliases"), "x").unwrap(),
        ),
        ("alias-record", "alias ", &|registry| {
            private(&registry.join("aliases"));
            fs::write(registry.join("aliases/lane-next.json"), "{").unwrap();
        }),
        (
            "rename-journal",
            "a rename journal cannot be read",
            &|registry| {
                private(&registry.join(".renames"));
                fs::write(registry.join(".renames/j1.json"), "{").unwrap();
            },
        ),
        (
            "rename-listing",
            "the registry's rename journals cannot be listed",
            &|registry| fs::write(registry.join(".renames"), "x").unwrap(),
        ),
        (
            "revive-journal",
            "a revive journal cannot be read",
            &|registry| {
                private(&registry.join(".revives"));
                fs::write(registry.join(".revives/j1.json"), "{").unwrap();
            },
        ),
        (
            "restart-journal",
            "a restart journal cannot be read",
            &|registry| {
                private(&registry.join(".restarts"));
                fs::write(registry.join(".restarts/j1.json"), "{").unwrap();
            },
        ),
        (
            "revive-listing",
            "the registry's revive journals cannot be listed",
            &|registry| fs::write(registry.join(".revives"), "x").unwrap(),
        ),
        (
            "restart-listing",
            "the registry's restart journals cannot be listed",
            &|registry| fs::write(registry.join(".restarts"), "x").unwrap(),
        ),
    ];
    for &(label, problem, damage) in cases {
        let registry = retire_registry(
            &format!("retire-damage-{label}-registry"),
            &[("lane-new", "t-lane", json!({}))],
        );
        let (state, root, key) =
            stranded_request(&format!("retire-damage-{label}"), "lane-old", "t-lane");
        damage(&registry);
        // The damage is real, and it stands alone beside the clean target.
        let snapshot = crate::chat_stranded::Registry::read(&registry);
        assert_eq!(
            snapshot.problems.len(),
            1,
            "{label}: {:?}",
            snapshot.problems
        );
        assert!(
            snapshot.problems[0].contains(problem),
            "{label}: {:?}",
            snapshot.problems
        );
        assert!(snapshot.live_named("lane-new").is_some(), "{label}");
        let request_before = fs::read(state.request_path(&key)).unwrap();
        let registry_before = files(&registry);
        let outcome =
            crate::chat_service::retire_request(&root, &retire(&key, &registry, false)).unwrap();
        let reason = refusal(&outcome);
        assert!(reason.contains(problem), "{label}: {reason}");
        assert!(reason.contains("nothing was changed"), "{label}: {reason}");
        assert_eq!(outcome.document["changed"], json!([]), "{label}");
        let evidence = outcome.document["evidence"].as_array().unwrap();
        assert!(
            evidence
                .iter()
                .any(|row| row["queue"] == "lane-new (running)"
                    && row["state"] == "absent"
                    && row["verdict"] == "not typed"),
            "{label}: the clean target still answered: {evidence:?}"
        );
        assert!(
            evidence
                .iter()
                .any(|row| row["queue"] == "lane-old (registry)"
                    && row["verdict"] == "not known: not read, and no tombstone written"),
            "{label}: {evidence:?}"
        );
        assert_eq!(
            fs::read(state.request_path(&key)).unwrap(),
            request_before,
            "{label}"
        );
        assert!(replies(&state, &key).is_empty(), "{label}");
        assert_eq!(files(&registry), registry_before, "{label}: no tombstone");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(registry).unwrap();
    }
}

/// Abandoned revive and restart attempts are read for token masking alone, so a listing nobody
/// can read hides no queue and must not make retire demand `--force` (#3085). The sealed
/// directory still stats as a directory while `read_dir` refuses, and the problem is asserted
/// present first, because otherwise this passes just as well when the listing quietly succeeds.
#[test]
fn an_unreadable_abandoned_listing_does_not_demand_force() {
    let registry = retire_registry(
        "retire-abandoned-registry",
        &[("lane-new", "t-lane", json!({}))],
    );
    let (state, root, key) = stranded_request("retire-abandoned", "lane-old", "t-lane");
    let sealed: Vec<PathBuf> = [".revives", ".restarts"]
        .into_iter()
        .map(|directory| {
            let abandoned = registry.join(directory).join(".abandoned");
            crate::agent::create_private_directory(&abandoned, "test abandoned", true, true)
                .unwrap();
            abandoned
        })
        .collect();
    for abandoned in &sealed {
        fs::set_permissions(abandoned, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let snapshot = crate::chat_stranded::Registry::read(&registry);
    let outcome = crate::chat_service::retire_request(&root, &retire(&key, &registry, false));
    for abandoned in &sealed {
        fs::set_permissions(abandoned, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(snapshot.problems.len(), 2, "{:?}", snapshot.problems);
    for kind in ["revive", "restart"] {
        assert!(
            snapshot
                .problems
                .iter()
                .any(|problem| problem.starts_with(&format!(
                    "the registry's abandoned {kind} attempts cannot be listed"
                ))),
            "{kind}: {:?}",
            snapshot.problems
        );
    }
    let outcome = outcome.unwrap();
    assert!(outcome.retired, "{}", outcome.document);
    assert_eq!(outcome.document["told_as"], "not delivered");
    let record = state.read_request(&key).unwrap();
    assert!(
        record
            .delivery_error
            .as_deref()
            .unwrap()
            .starts_with("retired, not typed, by operator while submitting"),
        "{:?}",
        record.delivery_error
    );
    assert_eq!(replies(&state, &key).len(), 1);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(registry).unwrap();
}
