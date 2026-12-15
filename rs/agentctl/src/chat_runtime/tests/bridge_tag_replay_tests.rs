//! #2817 review: bridge-authored replies stored in a request's outbox,
//! and a wording change replayed under an operation ID the Slack helper's
//! ledger already bound to the old body.

use super::*;
use std::time::Duration;

fn stored_origin(state: &BridgeState, key: &str, ordinal: u32) -> Value {
    let document: Value =
        serde_json::from_slice(&fs::read(state.reply_path(key, ordinal)).expect("reply record"))
            .expect("JSON");
    document["origin"].clone()
}

fn admitted(state: &BridgeState, batch: &DeliveryBatch) -> String {
    state.admit_batch(batch).expect("admit").new_request_keys[0].clone()
}

fn uncertain_body() -> String {
    format!(
        "{UNCERTAIN_REPORT_PREFIX} coordinator: its delivery has been uncertain for a \
         while. Please send the request again."
    )
}

/// Store `body` as a reply with no origin field, as an previous build did.
fn legacy_reply(state: &BridgeState, key: &str, body: &str) {
    let route = state.next_reply_route(key).unwrap().expect("route");
    state.submit_reply(key, &route.identifier, body).unwrap();
    for ordinal in 1..=state.read_request(key).unwrap().reply_count {
        strip_reply_origin(state, key, ordinal);
    }
}

fn rewrite_reply(
    state: &BridgeState,
    key: &str,
    ordinal: u32,
    change: impl FnOnce(&mut ReplyRecord),
) {
    let mut reply = state.read_reply(key, ordinal).unwrap();
    change(&mut reply);
    write_document(&state.reply_path(key, ordinal), &reply).unwrap();
}

/// A reply an previous build attempted is `sending`: the send path records
/// that phase before any transport call, and no failure puts it back.
fn mark_sending(state: &BridgeState, key: &str) {
    rewrite_reply(state, key, 1, |reply| reply.phase = ReplyPhase::Sending);
}

/// A label that makes the old agent-labelled uncertain report exactly as
/// long as the tagged one, so no length conflict can tell them apart.
const EQUAL_LABEL: &str = "codex coordinator for this host";

fn equal_length_legacy(name: &str) -> (PathBuf, BridgeState, String, String) {
    let root = temporary(name);
    let mut configuration = config();
    configuration.channel_ids = vec!["C0123ABCD".to_owned()];
    configuration.agent_label = EQUAL_LABEL.to_owned();
    let state = BridgeState::initialize(&root, configuration).expect("initialize");
    let message = InboundMessage::new(
        ChannelId::new("C0123ABCD").expect("channel"),
        MessageId::new("1700000000.000100").expect("message"),
        ThreadId::new("1700000000.000100").expect("thread"),
        SenderId::new("users/owner").expect("sender"),
        "please look",
        "2026-09-21T12:00:00Z",
        false,
    )
    .expect("message");
    let batch = DeliveryBatch::new(
        EventSequence::new(1).expect("sequence"),
        ProviderCursor::new("cursor-1").expect("cursor"),
        DeliveryId::new("delivery-1").expect("delivery"),
        vec![CommittableEvent::message_created(message)],
    )
    .expect("delivery");
    let key = admitted(&state, &batch);
    let body = uncertain_body();
    assert_eq!(
        outbound_text(EQUAL_LABEL, &body).len(),
        bridge_post_text(BridgeLevel::Warning, &body).len(),
        "the fixture is the equal-length case"
    );
    legacy_reply(&state, &key, &body);
    (root, state, key, body)
}

/// The bridge's uncertain-delivery report and its `/goal` answers are
/// stored as replies, but they are not the agent's words: the durable
/// origin says so, and the wire carries the bridge tag, no agent label
/// and no late tag.
#[test]
fn uncertain_and_goal_replies_carry_the_bridge_origin_and_tag() {
    let root = temporary("uncertain-tag");
    let state = BridgeState::initialize(&root, config()).expect("initialize");
    let key = admitted(&state, &delivery(1, "cursor-1", "receipt-1"));
    backdate_uncertain(&state, &key);
    let target = FakeDelivery::default();
    *target.queue_state.lock().expect("queue state") = Some(QueueMessageState::Failed);
    deliver_request_with(&state, &target, &key, DrainOptions::default()).expect("resolve");
    assert_eq!(
        stored_origin(&state, &key, 1),
        json!("bridge_uncertain_report")
    );
    let state = state.with_late_reply_after(Some(Duration::ZERO));
    let mut transport = FakeReplyTransport::default();
    assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
    let wire = &transport.submissions[0].2;
    assert_agentctl_tagged(wire, "uncertain report", "WARNING");
    assert!(wire.contains("could not confirm"), "{wire}");
    assert!(!wire.contains("[codex coordinator]"), "{wire}");
    assert!(!wire.contains("[late reply:"), "{wire}");
    fs::remove_dir_all(root).unwrap();

    for (name, failed, origin, level, words) in [
        (
            "goal-tag",
            false,
            "bridge_goal",
            "NOTICE",
            "Typed `/goal ship it` into coordinator's composer",
        ),
        (
            "goal-tag-failed",
            true,
            "bridge_goal_failure",
            "WARNING",
            "Did not apply `/goal ship it` in coordinator",
        ),
    ] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let key = admitted(
            &state,
            &indexed_delivery_at(1, 1, "cursor-1", "/goal ship it"),
        );
        let target = FakeDelivery::default();
        if failed {
            *target.queue_state.lock().expect("queue state") = Some(QueueMessageState::Failed);
            *target.goal.lock().expect("goal") = (
                None,
                Some("prompt may have been submitted: the question was cancelled".to_owned()),
            );
        }
        deliver_request_with(&state, &target, &key, DrainOptions::default()).expect("deliver");
        assert_eq!(stored_origin(&state, &key, 1), json!(origin), "{name}");
        let state = state.with_late_reply_after(Some(Duration::ZERO));
        let mut transport = FakeReplyTransport::default();
        assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
        let wire = &transport.submissions[0].2;
        assert_agentctl_tagged(wire, name, level);
        assert!(wire.contains(words), "{wire}");
        assert!(!wire.contains("[codex coordinator]"), "{wire}");
        assert!(!wire.contains("[late reply:"), "{wire}");
        fs::remove_dir_all(root).unwrap();
    }
}

/// A record with no origin field is recognised by the old fixed text, in
/// the request it belongs to. A new agent reply with the same opening
/// carries the agent origin, so it keeps the agent label: text alone
/// never promotes a record this build stored.
#[test]
fn legacy_bridge_replies_are_recognised_and_new_spoofs_stay_the_agents() {
    let uncertain = format!(
        "{UNCERTAIN_REPORT_PREFIX} coordinator: its delivery has been uncertain for a \
         while. Please send the request again."
    );
    let retire = "[agentctl] Not delivered: this message was retired by operator at \
                  noon: stale\nIt was not typed into coordinator; send it again if it \
                  still needs an answer."
        .to_owned();
    for (name, batch, body, level) in [
        (
            "legacy-uncertain",
            delivery(1, "cursor-1", "receipt-1"),
            uncertain.clone(),
            "WARNING",
        ),
        (
            "legacy-retire-replay",
            delivery(1, "cursor-1", "receipt-1"),
            retire.clone(),
            "WARNING",
        ),
        (
            "legacy-goal",
            indexed_delivery_at(1, 1, "cursor-1", "/goal ship it"),
            "Typed `/goal ship it` into coordinator's composer, and it took the command."
                .to_owned(),
            "NOTICE",
        ),
        (
            "legacy-goal-failed",
            indexed_delivery_at(1, 1, "cursor-1", "/goal ship it"),
            "Did not apply `/goal ship it` in coordinator: cancelled".to_owned(),
            "WARNING",
        ),
    ] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let key = admitted(&state, &batch);
        let route = state.next_reply_route(&key).unwrap().expect("route");
        state.submit_reply(&key, &route.identifier, &body).unwrap();
        strip_reply_origin(&state, &key, 1);
        let mut transport = FakeReplyTransport::default();
        assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
        assert_agentctl_tagged(&transport.submissions[0].2, name, level);
        assert!(
            !transport.submissions[0].2.contains("[codex coordinator]"),
            "{name}: {}",
            transport.submissions[0].2
        );
        fs::remove_dir_all(root).unwrap();
    }

    for (name, body) in [("spoof-uncertain", uncertain), ("spoof-retire", retire)] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let key = admitted(&state, &delivery(1, "cursor-1", "receipt-1"));
        let route = state.next_reply_route(&key).unwrap().expect("route");
        state.submit_reply(&key, &route.identifier, &body).unwrap();
        assert_eq!(stored_origin(&state, &key, 1), json!("agent"), "{name}");
        let mut transport = FakeReplyTransport::default();
        assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
        assert_eq!(
            transport.submissions[0].2,
            format!("[codex coordinator] {body}"),
            "{name}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

fn bang_post(thread: &str, id: &str, body: &str) -> BangPost {
    // A post an old build queued proves no author (#3060).
    BangPost::new(
        bang::bang_operation_id("spaces/example", id),
        "spaces/example".to_owned(),
        format!("spaces/example/threads/{thread}"),
        body.to_owned(),
        &PostContext::unknown(),
    )
}

/// A bang post the old build attempted under its deterministic ID meets
/// the Slack ledger entry that attempt bound, whatever it came to. The
/// tagged body conflicts; the exact old body reconciles that entry, so
/// the queue neither stops nor posts anything twice. A post with no
/// entry still goes out tagged.
#[test]
fn a_bang_post_attempted_before_the_tag_reconciles_its_ledger_entry() {
    // Attempted and proved not applied: the entry stays, so the tagged
    // body can never post under this ID. The old body posts once, and
    // the flush goes on to the next post, tagged.
    let root = temporary("bang-ledger-not-applied");
    let state = BridgeState::initialize(&root, config()).expect("initialize");
    let old = bang_post("a", "ledger-old", "Bound to worker.");
    let fresh = bang_post("b", "ledger-fresh", "Bound to lane.");
    state.queue_bang_post(&old).unwrap();
    state.queue_bang_post(&fresh).unwrap();
    let mut transport = SlackLedgerTransport::default();
    transport.seed_not_applied(
        &old.operation_id,
        &old.channel_id,
        Some(&old.thread_id),
        &old.body,
    );
    assert_eq!(state.send_pending_bang_posts(&mut transport).unwrap(), 2);
    assert_eq!(
        transport.posts,
        [
            (false, old.body.clone(), old.operation_id.clone()),
            (
                false,
                bridge_post_text(BridgeLevel::Notice, &fresh.body),
                fresh.operation_id.clone(),
            ),
        ]
    );
    assert!(!root
        .join("bang-posts")
        .join(format!("{}.json", old.operation_id))
        .exists());
    fs::remove_dir_all(root).unwrap();

    // Landed, with the helper's receipt recorded (a crash before the
    // queue file was deleted) or unrecorded (its intent kept): the old
    // body returns or adopts that one post.
    for (name, recorded) in [
        ("bang-ledger-crash-before-delete", true),
        ("bang-ledger-landed-unrecorded", false),
    ] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let old = bang_post("a", "ledger-old", "Bound to worker.");
        state.queue_bang_post(&old).unwrap();
        let mut transport = SlackLedgerTransport::default();
        transport.seed_landed(
            &old.operation_id,
            &old.channel_id,
            Some(&old.thread_id),
            &old.body,
            recorded,
        );
        assert_eq!(
            state.send_pending_bang_posts(&mut transport).unwrap(),
            1,
            "{name}"
        );
        assert_eq!(
            transport.posts,
            [(false, old.body.clone(), old.operation_id.clone())],
            "{name}: no second post"
        );
        assert!(
            !root
                .join("bang-posts")
                .join(format!("{}.json", old.operation_id))
                .exists(),
            "{name}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

/// A retirement notice attempted before the tag: its conflict is the
/// ledger naming the old wire body, agent label and all, never a reason
/// for the top-level fallback, which would post a second copy under a
/// fresh ID.
#[test]
fn a_retire_notice_attempted_before_the_tag_never_falls_back() {
    for (name, recorded, seed) in [
        ("retire-ledger-not-applied", false, false),
        ("retire-ledger-crash-before-record", true, true),
        ("retire-ledger-landed-unrecorded", false, true),
    ] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config()).expect("initialize");
        let key = admitted(&state, &delivery(1, "cursor-1", "receipt-1"));
        let route = state.next_reply_route(&key).unwrap().expect("route");
        let stored = "[agentctl] Not delivered: this message was retired by operator \
                      at noon: stale\nIt was not typed into coordinator; send it \
                      again if it still needs an answer.";
        state.submit_reply(&key, &route.identifier, stored).unwrap();
        strip_reply_origin(&state, &key, 1);
        mark_sending(&state, &key);
        let reply = state.read_reply(&key, 1).unwrap();
        let request = state.read_request(&key).unwrap();
        let old_wire = format!("[codex coordinator] {stored}");
        let mut transport = SlackLedgerTransport::default();
        if seed {
            transport.seed_landed(
                &reply.send_request_id,
                &request.message.channel_id,
                Some(&request.message.thread_id),
                &old_wire,
                recorded,
            );
        } else {
            transport.seed_not_applied(
                &reply.send_request_id,
                &request.message.channel_id,
                Some(&request.message.thread_id),
                &old_wire,
            );
        }
        assert!(
            state.publish_one(&key, &mut transport).unwrap().is_some(),
            "{name}"
        );
        assert_eq!(
            transport.posts,
            [(false, old_wire, reply.send_request_id.clone())],
            "{name}: one threaded post, no fallback"
        );
        assert!(
            transport.attempts.iter().all(|(top, ..)| !top),
            "{name}: {:?}",
            transport.attempts
        );
        assert_eq!(state.read_reply(&key, 1).unwrap().phase, ReplyPhase::Sent);
        fs::remove_dir_all(root).unwrap();
    }
}

/// The routing feedback typed into the coordinator's pane is the bridge
/// speaking, once, at the head of the prompt.
#[test]
fn pane_routing_feedback_carries_the_bridge_tag() {
    let (state, _key, _nonce, root) = open_request("routing-tag");
    let coordinator = QueueDelivery::default();
    deliver_fence_feedback_with(
        &state,
        &coordinator,
        &["stray_1".to_owned()],
        DrainOptions::default(),
    )
    .expect("deliver");
    let submitted = coordinator.submitted.lock().expect("submitted").clone();
    assert_eq!(submitted.len(), 1);
    assert!(
        submitted[0]
            .1
            .starts_with("[agentctl chat bridge] WARNING: Chat reply routing error: "),
        "{}",
        submitted[0].1
    );
    assert_eq!(
        submitted[0].1.matches("[agentctl chat bridge]").count(),
        1,
        "{}",
        submitted[0].1
    );
    fs::remove_dir_all(root).unwrap();
}

/// A relay receipt is recorded as dispatched only after its post, so a
/// crash there replays it. Its ID names relay-in's own text in both
/// wordings, and that text reconciles an entry the old build bound.
#[test]
fn a_relay_receipt_attempted_before_the_tag_reconciles_its_ledger_entry() {
    let message = SavedMessage {
        channel_id: "relay/channel".to_owned(),
        message_id: "relay/channel/messages/1".to_owned(),
        thread_id: "relay/channel/threads/1".to_owned(),
        sender_id: "bots/peer".to_owned(),
        text: "relay post body".to_owned(),
        created_at: "2026-09-21T12:00:00Z".to_owned(),
        thread_reply: false,
        provider_payload: None,
    };
    let receipt = "agent-teams receipt: accepted";
    let operation_id = relay_receipt_operation_id(
        &message.channel_id,
        &message.thread_id,
        &message.message_id,
        receipt,
    );
    // No entry: tagged, under the untagged text's ID.
    let mut transport = SlackLedgerTransport::default();
    BridgeState::post_relay_receipt(&message, receipt, &mut transport).unwrap();
    assert_eq!(
        transport.posts,
        [(
            false,
            bridge_post_text(BridgeLevel::Notice, receipt),
            operation_id.clone(),
        )]
    );
    for (name, recorded, landed) in [
        ("not applied", false, false),
        ("landed, dispatch unrecorded", true, true),
        ("landed, receipt unrecorded", false, true),
    ] {
        let mut transport = SlackLedgerTransport::default();
        if landed {
            transport.seed_landed(
                &operation_id,
                &message.channel_id,
                Some(&message.thread_id),
                receipt,
                recorded,
            );
        } else {
            transport.seed_not_applied(
                &operation_id,
                &message.channel_id,
                Some(&message.thread_id),
                receipt,
            );
        }
        BridgeState::post_relay_receipt(&message, receipt, &mut transport)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            transport.posts,
            [(false, receipt.to_owned(), operation_id.clone())],
            "{name}: one post"
        );
    }
}

/// The Slack ledger binds a byte length, not a body, so an old body of
/// the current body's length raises no conflict to reconcile from. It
/// goes first, deterministically, and adopts its own landed post.
#[test]
fn an_equal_length_legacy_body_goes_first() {
    let mut transport = SlackLedgerTransport::default();
    transport.seed_landed("op", "spaces/example", Some("threads/a"), "abcdef", false);
    let submission = ReplySubmission {
        channel_id: "spaces/example",
        thread_id: "threads/a",
        body: "123456",
        request_id: "op",
        metadata: None,
        context: PostContext::unknown(),
    };
    let (_, sent) =
        send_with_legacy_reconciliation(&mut transport, submission, &["abcdef".to_owned()], false)
            .unwrap();
    assert_eq!(sent, "abcdef");
    assert_eq!(transport.posts.len(), 1);
}

/// A failed `/goal` was already told to the channel, and its replies are
/// closed. Past the uncertain bound the bridge records that telling
/// instead of trying to store a second report on every pass.
#[test]
fn a_failed_goal_is_not_reported_uncertain_again() {
    let root = temporary("goal-failed-uncertain");
    let state = BridgeState::initialize(&root, config()).expect("initialize");
    let key = admitted(
        &state,
        &indexed_delivery_at(1, 1, "cursor-1", "/goal ship it"),
    );
    let target = FakeDelivery::default();
    *target.queue_state.lock().expect("queue state") = Some(QueueMessageState::Failed);
    *target.goal.lock().expect("goal") = (
        None,
        Some("prompt may have been submitted: the question was cancelled".to_owned()),
    );
    deliver_request_with(&state, &target, &key, DrainOptions::default()).expect("deliver");
    assert_eq!(state.read_request(&key).unwrap().reply_count, 1);
    assert_eq!(stored_origin(&state, &key, 1), json!("bridge_goal_failure"));
    backdate_uncertain(&state, &key);
    for pass in 1..=2 {
        let result =
            deliver_request_with(&state, &target, &key, DrainOptions::default()).expect("resolve");
        assert!(
            matches!(result, CoordinatorDeliveryResult::Uncertain(_)),
            "pass {pass}: {result:?}"
        );
        let record = state.read_request(&key).unwrap();
        assert_eq!(record.phase, RequestPhase::DeliveryUncertain, "pass {pass}");
        assert_eq!(record.reply_count, 1, "pass {pass}: no second report");
        assert!(
            record.uncertain_reported_at_millis.is_some(),
            "pass {pass}: the telling is recorded"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

/// The late line an old attempt carried ages with the clock, and its
/// length changes with it: an attempt at 59 minutes bound the ledger to
/// a body one byte longer than the 2-hour wording. A completed entry
/// returns its receipt for the 59-minute length and a not-applied one
/// posts it once, threaded, where the plain and current-age bodies
/// alone would conflict and fall back to a second, top-level post.
#[test]
fn a_late_legacy_reply_reconciles_the_length_it_was_attempted_at() {
    for (name, completed) in [
        ("late-ledger-not-applied", false),
        ("late-ledger-completed", true),
    ] {
        let root = temporary(name);
        let state = BridgeState::initialize(&root, config())
            .expect("initialize")
            .with_late_reply_after(Some(Duration::from_secs(15 * 60)));
        let key = admitted(&state, &delivery(1, "cursor-1", "receipt-1"));
        let body = uncertain_body();
        legacy_reply(&state, &key, &body);
        // Written two and a half hours ago and attempted at 59 minutes,
        // with no failure recorded, as a crash after the attempt leaves it.
        rewrite_reply(&state, &key, 1, |reply| {
            reply.phase = ReplyPhase::Sending;
            reply.captured_at_millis = unix_millis().saturating_sub(150 * 60_000);
        });
        let reply = state.read_reply(&key, 1).unwrap();
        let request = state.read_request(&key).unwrap();
        let old_wire =
            format!("[codex coordinator] [late reply: written 59m ago, sent only now]\n\n{body}");
        let mut transport = SlackLedgerTransport::default();
        if completed {
            transport.seed_landed(
                &reply.send_request_id,
                &request.message.channel_id,
                Some(&request.message.thread_id),
                &old_wire,
                true,
            );
        } else {
            transport.seed_not_applied(
                &reply.send_request_id,
                &request.message.channel_id,
                Some(&request.message.thread_id),
                &old_wire,
            );
        }
        assert!(
            state.publish_one(&key, &mut transport).unwrap().is_some(),
            "{name}"
        );
        assert_eq!(
            transport.posts,
            [(false, old_wire, reply.send_request_id.clone())],
            "{name}: one threaded post, no fallback"
        );
        assert!(
            transport.attempts.iter().all(|(top, ..)| !top),
            "{name}: {:?}",
            transport.attempts
        );
        assert_eq!(state.read_reply(&key, 1).unwrap().phase, ReplyPhase::Sent);
        fs::remove_dir_all(root).unwrap();
    }
}

/// A `pending` pre-origin reply was never attempted, so no ledger entry can
/// hold its ID: its origin is backfilled as it moves to `sending`, and
/// the equal-length old wording never goes first. A reply in parts keeps
/// that origin in its later parts.
#[test]
fn a_pending_legacy_reply_posts_tagged() {
    let (root, state, key, body) = equal_length_legacy("pending-equal-length");
    assert_eq!(
        state.read_reply(&key, 1).unwrap().phase,
        ReplyPhase::Pending
    );
    let mut transport = FakeReplyTransport::default();
    assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
    assert_eq!(
        transport.submissions[0].2,
        bridge_post_text(BridgeLevel::Warning, &body)
    );
    assert_eq!(
        stored_origin(&state, &key, 1),
        json!("bridge_uncertain_report")
    );
    fs::remove_dir_all(root).unwrap();

    let root = temporary("pending-legacy-parts");
    let state = BridgeState::initialize(&root, config()).expect("initialize");
    let key = admitted(&state, &delivery(1, "cursor-1", "receipt-1"));
    let body = format!(
        "{UNCERTAIN_REPORT_PREFIX} coordinator: {}",
        "word ".repeat(7_000).trim_end()
    );
    legacy_reply(&state, &key, &body);
    assert_eq!(state.read_request(&key).unwrap().reply_count, 2);
    let mut transport = FakeReplyTransport::default();
    for ordinal in 1..=2_u32 {
        assert!(state.publish_one(&key, &mut transport).unwrap().is_some());
        assert_agentctl_tagged(
            &transport.submissions[usize::try_from(ordinal - 1).unwrap()].2,
            "legacy part",
            "WARNING",
        );
        assert_eq!(
            stored_origin(&state, &key, ordinal),
            json!("bridge_uncertain_report")
        );
    }
    fs::remove_dir_all(root).unwrap();
}

/// Refuses the first operation ID the way a metadata refusal or a gone
/// thread does, then ends the fresh ID's first send unknown, so a second
/// pass has to resume under that ID alone.
struct FreshIdTransport {
    metadata_refusal: bool,
    fresh_sends: u32,
    attempts: Vec<(bool, String, String)>,
}

impl FreshIdTransport {
    fn fresh(&mut self) -> std::result::Result<String, OutboundFailure> {
        self.fresh_sends += 1;
        if self.fresh_sends == 1 {
            return Err(OutboundFailure {
                code: "fixture_unknown".to_owned(),
                detail: "uncertain provider response".to_owned(),
                outcome: OutboundOutcome::Unknown,
                retryable: true,
            });
        }
        Ok("messages/fresh".to_owned())
    }
}

impl ReplyTransport for FreshIdTransport {
    fn send(
        &mut self,
        submission: ReplySubmission<'_>,
    ) -> std::result::Result<String, OutboundFailure> {
        self.attempts.push((
            false,
            submission.body.to_owned(),
            submission.request_id.to_owned(),
        ));
        if self.metadata_refusal && submission.metadata.is_some() {
            return Err(permanent_failure("request_invalid"));
        }
        if self.metadata_refusal {
            return self.fresh();
        }
        Err(permanent_failure("thread_gone"))
    }

    fn send_top_level(
        &mut self,
        submission: ReplySubmission<'_>,
    ) -> std::result::Result<String, OutboundFailure> {
        self.attempts.push((
            true,
            submission.body.to_owned(),
            submission.request_id.to_owned(),
        ));
        self.fresh()
    }
}

/// A plain or fallback ID this build mints has no ledger entry, so the
/// old wordings end with the refused ID: the fresh ID posts tagged in
/// the same pass and on a later one, even at the old body's length.
#[test]
fn a_fresh_plain_or_fallback_id_posts_tagged() {
    for (name, metadata_refusal, top_level) in [
        ("fresh-plain-equal-length", true, false),
        ("fresh-fallback-equal-length", false, true),
    ] {
        let (root, state, key, body) = equal_length_legacy(name);
        mark_sending(&state, &key);
        let tagged = bridge_post_text(BridgeLevel::Warning, &body);
        let mut transport = FreshIdTransport {
            metadata_refusal,
            fresh_sends: 0,
            attempts: Vec::new(),
        };
        assert!(
            state.publish_one(&key, &mut transport).is_err(),
            "{name}: the fresh send ends unknown"
        );
        assert!(
            state.publish_one(&key, &mut transport).unwrap().is_some(),
            "{name}"
        );
        assert_eq!(
            transport.attempts.len(),
            3,
            "{name}: {:?}",
            transport.attempts
        );
        // The refused ID tried the equal-length old wording first; every
        // send under the fresh ID is the tagged body.
        assert_eq!(
            transport.attempts[0].1,
            outbound_text(EQUAL_LABEL, &body),
            "{name}"
        );
        for attempt in &transport.attempts[1..] {
            assert_eq!(attempt.0, top_level, "{name}");
            assert_eq!(attempt.1, tagged, "{name}");
            assert_ne!(attempt.2, transport.attempts[0].2, "{name}");
        }
        assert_eq!(transport.attempts[1].2, transport.attempts[2].2, "{name}");
        assert_eq!(
            stored_origin(&state, &key, 1),
            json!("bridge_uncertain_report"),
            "{name}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

/// Every length the late line can take in a range, and no length it
/// cannot: a bound inside the range narrows it, and days keep growing.
#[test]
fn late_age_length_classes_cover_the_range() {
    let classes = |earliest: u64, latest: u64| {
        late_age_length_classes(earliest, latest)
            .into_iter()
            .map(|age| format_age(age, 0))
            .collect::<Vec<_>>()
    };
    let minute = 60_000;
    let day = 86_400_000;
    assert_eq!(classes(15 * minute, 150 * minute), ["2h ago", "59m ago"]);
    assert_eq!(classes(15 * minute, 20 * minute), ["20m ago"]);
    assert_eq!(classes(15 * minute, 10 * minute), Vec::<String>::new());
    assert_eq!(classes(0, 30_000), ["30s ago", "9s ago"]);
    assert_eq!(
        classes(15 * minute, 150 * day),
        ["150d ago", "99d ago", "9d ago"]
    );
    assert_eq!(classes(0, 0), ["0s ago"]);
}
