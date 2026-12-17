//! Inbound behaviour of the Slack subscription backend against the fake transport.

use std::thread;
use std::time::Duration;

use chat_subscription::{
    BackendConfiguration, ChannelId, ChatSubscription, ChatSubscriptionBackend, CommittableEvent,
    DeliveryBatch, InboundMessage, ProviderCursor, RejectedMessage, RejectionReason, SenderId,
    SubscribeRequest, SubscriptionError, SubscriptionItem,
};
use chat_subscription_slack::fake::{FakeStep, FakeTransport};
use chat_subscription_slack::plugin::SlackBackend;
use chat_subscription_slack::transport::{Catchup, SlackTransport};
use serde_json::{json, Map, Value};

const CHANNEL: &str = "C0C91RW5FAR";
const OWNER: &str = "U0OWNER0001";
// 2026-10-14T18:00:00Z, the fake clock's "now".
const NOW_MILLIS: u64 = 1_792_000_800_000;

fn now() -> u64 {
    NOW_MILLIS
}

fn configuration(extra: Value) -> BackendConfiguration {
    let mut data: Map<String, Value> = Map::from_iter([
        ("cli_path".to_owned(), json!("/opt/slack/bin/slack-cli")),
        ("heartbeat_interval_seconds".to_owned(), json!(1)),
    ]);
    if let Value::Object(extra) = extra {
        data.extend(extra);
    }
    BackendConfiguration::new("agentctl.slack.v1", data).expect("configuration")
}

fn request(resume: Option<&str>, extra: Value) -> SubscribeRequest {
    SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL).unwrap()],
        vec![SenderId::new(OWNER).unwrap()],
        resume.map(|cursor| ProviderCursor::new(cursor).unwrap()),
    )
    .unwrap()
    .with_backend_configuration(configuration(extra))
}

fn make_backend(fake: &FakeTransport) -> SlackBackend {
    let fake = fake.clone();
    SlackBackend::new(Box::new(move |_config| {
        Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(now)
}

fn event(sequence: u64, slack: Value) -> FakeStep {
    FakeStep::Line(
        json!({
            "seq": sequence, "ts": 1.0, "type": "message.created", "source": "slack",
            "iris_seq_id": sequence,
            "payload": {"event_type": "message.created", "container_id": CHANNEL, "slack_message": slack}
        })
        .to_string(),
    )
}

fn owner_message(sequence: u64, ts: &str, thread_ts: Option<&str>, text: &str) -> FakeStep {
    let mut slack =
        json!({"channel_id": CHANNEL, "message_ts": ts, "slack_user_id": OWNER, "text": text});
    if let Some(thread_ts) = thread_ts {
        slack["thread_ts"] = json!(thread_ts);
    }
    event(sequence, slack)
}

fn next_batch(subscription: &mut ChatSubscription) -> DeliveryBatch {
    loop {
        match subscription.next_item().expect("next item") {
            Some(SubscriptionItem::Batch(batch)) => return batch,
            Some(SubscriptionItem::Heartbeat(_)) => {}
            None => panic!("stream ended"),
        }
    }
}

fn commit_next(subscription: &mut ChatSubscription) -> DeliveryBatch {
    let batch = next_batch(subscription);
    subscription.commit_durable(&batch).expect("commit");
    batch
}

fn single_message(batch: &DeliveryBatch) -> &InboundMessage {
    match batch.events() {
        [CommittableEvent::MessageCreated(message)] => message,
        other => panic!("expected one message, found {other:?}"),
    }
}

fn single_rejection(batch: &DeliveryBatch) -> &RejectedMessage {
    match batch.events() {
        [CommittableEvent::MessageRejected(message)] => message,
        other => panic!("expected one rejection candidate, found {other:?}"),
    }
}

#[test]
fn fresh_lineage_checkpoints_then_delivers_owner_messages_and_thread_replies() {
    let fake = FakeTransport::new();
    fake.push_script(vec![
        owner_message(101, "1792000801.000100", None, "please &amp; thank you"),
        // Unallowed user IDs produce metadata candidates, never requests. The helper must
        // independently verify the exact account is human before reacting to either one.
        event(102, json!({"channel_id": CHANNEL, "message_ts": "1792000802.000100", "slack_user_id": "U0STRANGER1", "text": "hi"})),
        event(103, json!({"channel_id": CHANNEL, "message_ts": "1792000803.000100", "slack_user_id": "U0BRIDGEBOT", "bot_id": "B0BOT000001", "text": "[bot] reply"})),
        // The owner replies inside the first message's thread.
        owner_message(104, "1792000804.000100", Some("1792000801.000100"), "follow-up"),
        // An edit notice is not a request.
        event(105, json!({"channel_id": CHANNEL, "message_ts": "1792000805.000100", "slack_user_id": OWNER, "subtype": "message_changed", "text": "x"})),
        // A message older than the lineage start is not delivered.
        owner_message(106, "1792000000.000100", None, "old"),
        FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None, json!({}))).unwrap();

    let first = commit_next(&mut subscription);
    assert_eq!(first.events(), [CommittableEvent::Checkpoint]);
    assert_eq!(
        first.cursor().as_str(),
        format!("slack1:since:{NOW_MILLIS}")
    );
    assert_eq!(fake.state().opened[0].catchup, Catchup::None);
    assert_eq!(fake.state().opened[0].channel_ids, vec![CHANNEL.to_owned()]);

    let top = commit_next(&mut subscription);
    assert_eq!(top.cursor().as_str(), "slack1:seq:101");
    let message = single_message(&top);
    assert_eq!(message.channel_id().as_str(), CHANNEL);
    assert_eq!(
        message.message_id().as_str(),
        "C0C91RW5FAR/messages/1792000801.000100"
    );
    assert_eq!(
        message.thread_id().as_str(),
        "C0C91RW5FAR/threads/1792000801.000100"
    );
    assert_eq!(message.sender_id().as_str(), OWNER);
    assert_eq!(message.text(), "please & thank you");
    assert!(!message.is_thread_reply());
    assert_eq!(message.created_at(), "2026-10-14T18:00:01.000100Z");
    assert_eq!(
        message.provider_payload().unwrap().schema(),
        "agentctl.slack.message.v1"
    );

    for (expected, sender) in [
        ("slack1:seq:102", "U0STRANGER1"),
        ("slack1:seq:103", "U0BRIDGEBOT"),
    ] {
        let skipped = commit_next(&mut subscription);
        assert_eq!(skipped.cursor().as_str(), expected);
        let rejected = single_rejection(&skipped);
        assert_eq!(rejected.sender_id().as_str(), sender);
        assert_eq!(rejected.channel_id().as_str(), CHANNEL);
        assert_eq!(rejected.reason(), RejectionReason::SenderNotAllowed);
    }

    let reply = commit_next(&mut subscription);
    let message = single_message(&reply);
    assert_eq!(
        message.thread_id().as_str(),
        "C0C91RW5FAR/threads/1792000801.000100"
    );
    assert_eq!(
        message.message_id().as_str(),
        "C0C91RW5FAR/messages/1792000804.000100"
    );
    assert!(message.is_thread_reply());

    for expected in ["slack1:seq:105", "slack1:seq:106"] {
        let skipped = commit_next(&mut subscription);
        assert_eq!(skipped.cursor().as_str(), expected);
        assert_eq!(skipped.events(), [CommittableEvent::Checkpoint]);
    }
    assert!(matches!(
        subscription.next_item().unwrap(),
        Some(SubscriptionItem::Heartbeat(_))
    ));
    subscription.close().unwrap();
}

#[test]
fn restart_resumes_from_the_saved_sequence_and_skips_committed_events() {
    let fake = FakeTransport::new();
    fake.push_script(vec![
        owner_message(7, "1792000801.000100", None, "already admitted"),
        owner_message(8, "1792000802.000100", None, "new after restart"),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:7"), json!({}))).unwrap();
    let batch = commit_next(&mut subscription);
    assert_eq!(batch.cursor().as_str(), "slack1:seq:8");
    assert_eq!(single_message(&batch).text(), "new after restart");
    assert_eq!(fake.state().opened[0].catchup, Catchup::Sequence(7));
}

#[test]
fn restart_before_any_event_replays_from_the_lineage_start() {
    let fake = FakeTransport::new();
    fake.push_script(vec![owner_message(
        3,
        "1792000790.000100",
        None,
        "sent while down",
    )]);
    let mut backend = make_backend(&fake);
    let since = NOW_MILLIS - 60_000;
    let cursor = format!("slack1:since:{since}");
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some(&cursor), json!({}))).unwrap();
    let batch = commit_next(&mut subscription);
    assert_eq!(single_message(&batch).text(), "sent while down");
    assert_eq!(fake.state().opened[0].catchup, Catchup::SinceSeconds(65));
}

#[test]
fn identical_replay_after_a_host_rollback() {
    // The host rolled back its admission of sequence 9 and resumes from 8: the replayed event
    // must form a byte-identical batch.
    let script = vec![owner_message(
        9,
        "1792000801.000100",
        Some("1792000700.000100"),
        "same",
    )];
    let mut batches = Vec::new();
    for _ in 0..2 {
        let fake = FakeTransport::new();
        fake.push_script(script.clone());
        let mut backend = make_backend(&fake);
        let mut subscription =
            ChatSubscription::open(&mut backend, &request(Some("slack1:seq:8"), json!({})))
                .unwrap();
        batches.push(next_batch(&mut subscription));
    }
    assert_eq!(batches[0].cursor(), batches[1].cursor());
    assert_eq!(batches[0].events(), batches[1].events());
}

#[test]
fn provider_gaps_and_unreadable_cursors_are_reported_at_their_far_side_and_the_stream_goes_on() {
    // #2440 D6: a GAP record, a retention overflow on standard error and an unreadable saved
    // cursor are each one gap batch whose cursor is the far side, a time cursor taken when the
    // gap was seen (never the near side, which would resume into the same overflow, nor the
    // beginning of time). Once the bridge commits it, the stream goes on: nothing halts.
    let far_side = format!("slack1:since:{NOW_MILLIS}");
    for (name, first) in [
        (
            "record",
            FakeStep::Line(
                r#"{"type":"GAP","lost_from_iris_seq_id":10,"lost_to_iris_seq_id":20,"reason":"retention_overflow"}"#
                    .to_owned(),
            ),
        ),
        (
            "overflow",
            FakeStep::Stderr("Error: position 9 is no longer queued (overflow)".to_owned()),
        ),
    ] {
        let fake = FakeTransport::new();
        fake.push_script(vec![
            first,
            owner_message(25, "1792000801.000100", None, "after the gap"),
        ]);
        let mut backend = make_backend(&fake);
        let mut subscription =
            ChatSubscription::open(&mut backend, &request(Some("slack1:seq:9"), json!({})))
                .unwrap();
        let gap = commit_next(&mut subscription);
        assert!(gap.events()[0].requires_reconciliation(), "{name}");
        assert_eq!(gap.cursor().as_str(), far_side, "{name}");
        let after = commit_next(&mut subscription);
        assert_eq!(single_message(&after).text(), "after the gap", "{name}");
        assert_eq!(after.cursor().as_str(), "slack1:seq:25", "{name}");
    }

    let fake = FakeTransport::new();
    fake.push_script(vec![owner_message(
        30,
        "1792000801.000100",
        None,
        "after the unknown cursor",
    )]);
    let mut second = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut second, &request(Some("18230"), json!({}))).unwrap();
    let gap = commit_next(&mut subscription);
    assert_eq!(gap.cursor().as_str(), far_side);
    match gap.events() {
        [CommittableEvent::Gap(gap)] => {
            let reason = gap.reason().unwrap();
            assert!(reason.contains("not a Slack provider cursor"), "{reason}");
            assert!(reason.contains("not backfilled"), "{reason}");
        }
        other => panic!("expected a gap, found {other:?}"),
    }
    assert_eq!(
        single_message(&commit_next(&mut subscription)).text(),
        "after the unknown cursor"
    );
}

#[test]
fn ignored_prefixes_and_a_closed_stream() {
    let fake = FakeTransport::new();
    fake.push_script(vec![
        owner_message(11, "1792000801.000100", None, "  [coordinator] my own echo"),
        FakeStep::Close("tail exited".to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:10"),
            json!({"ignore_text_prefixes": ["[coordinator]"]}),
        ),
    )
    .unwrap();
    let batch = commit_next(&mut subscription);
    let rejected = single_rejection(&batch);
    assert_eq!(rejected.sender_id().as_str(), OWNER);
    assert_eq!(rejected.reason(), RejectionReason::IgnoredPrefix);
    assert_eq!(
        rejected.message_id().as_str(),
        format!("{CHANNEL}/messages/1792000801.000100")
    );
    match subscription.next_item() {
        Err(SubscriptionError::Backend(failure)) => {
            assert_eq!(failure.code(), "stream_closed");
            assert!(failure.retryable());
        }
        other => panic!("expected a retryable stream failure, found {other:?}"),
    }
}

#[test]
fn nobots_checkpoints_the_stream_without_a_rejection_or_an_alarm() {
    // #3171 chat-nobots-token. Each tagged post has a voice without the
    // token: the owner's becomes a request, and the stranger's and the
    // ignored prefix become textless rejections the bridge reacts to. The
    // plugin is the last place that still holds the text, so it has to be
    // the place that spares them.
    let directory = std::env::temp_dir().join(format!("slack-nobots-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let log = directory.join("plugin.log");
    let fake = FakeTransport::new();
    fake.push_script(vec![
        owner_message(11, "1792000801.000100", None, "humans only !nobots please"),
        event(12, json!({"channel_id": CHANNEL, "message_ts": "1792000802.000100", "slack_user_id": "U0STRANGER1", "text": "not for the bots !nobots"})),
        owner_message(13, "1792000803.000100", None, "[coordinator] !nobots"),
        owner_message(14, "1792000804.000100", None, "this !nobotsx delivers"),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:10"),
            json!({
                "ignore_text_prefixes": ["[coordinator]"],
                "diagnostics_log": log.to_str().unwrap(),
            }),
        ),
    )
    .unwrap();
    for sequence in 11..=13 {
        let batch = commit_next(&mut subscription);
        assert_eq!(batch.cursor().as_str(), format!("slack1:seq:{sequence}"));
        assert_eq!(batch.events(), [CommittableEvent::Checkpoint]);
    }
    assert_eq!(
        single_message(&commit_next(&mut subscription)).text(),
        "this !nobotsx delivers"
    );
    // An allowed sender's refusal is normally counted durably for the
    // bridge's alarm. A tagged message wasn't meant to be a request.
    assert!(
        !directory
            .join(chat_subscription_slack::refusals::REFUSALS_FILE)
            .exists(),
        "no refusal was counted"
    );
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(logged.contains("!nobots"), "{logged}");
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn cancellation_wakes_a_blocked_receive() {
    let fake = FakeTransport::new();
    fake.push_script(Vec::new());
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:1"),
            json!({"heartbeat_interval_seconds": 300}),
        ),
    )
    .unwrap();
    let cancellation = subscription.cancellation();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        cancellation.cancel().unwrap();
    });
    let started = std::time::Instant::now();
    assert!(subscription.next_item().is_err());
    assert!(started.elapsed() < Duration::from_secs(30));
    canceller.join().unwrap();
}

#[test]
fn configuration_is_validated() {
    let fake = FakeTransport::new();
    let mut backend = make_backend(&fake);
    // A key this plugin does not know (a newer plugin's) is ignored, not refused.
    let config = chat_subscription_slack::plugin::PluginConfig::from_request(&request(
        None,
        json!({"zz_newer": 1, "a_newer": {"x": true}}),
    ))
    .expect("unknown keys are ignored");
    assert_eq!(config.ignored_keys, ["a_newer", "zz_newer"]);
    for bad in [
        json!({"cli_path": "relative/slack"}),
        json!({"transport": "smoke-signals"}),
    ] {
        let error = backend
            .subscribe(&request(None, bad))
            .err()
            .expect("refused");
        assert_eq!(error.code(), "slack_configuration_invalid");
        assert!(!error.retryable());
    }
    let wrong_sender = SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL).unwrap()],
        vec![SenderId::new("users/123").unwrap()],
        None,
    )
    .unwrap()
    .with_backend_configuration(configuration(json!({})));
    assert!(backend.subscribe(&wrong_sender).is_err());
}

#[test]
fn authorship_is_the_sender_allowlist_not_the_bot_id() {
    // Live finding 2026-10-19: the owner's thread replies arrived through another app with
    // slack_user_id = the owner and a bot_id, and were dropped as bot-authored.
    let fake = FakeTransport::new();
    fake.push_script(vec![
        // The owner posting through a third-party app with their own user token.
        event(201, json!({"channel_id": CHANNEL, "message_ts": "1792000801.000200", "thread_ts": "1792000801.000100", "slack_user_id": OWNER, "bot_id": "B0OTHERAPP1", "app_id": "A0OTHERAPP1", "text": "github links please"})),
        // The bridge's own reply: its app's bot user, never an allowed sender.
        event(202, json!({"channel_id": CHANNEL, "message_ts": "1792000802.000200", "thread_ts": "1792000801.000100", "slack_user_id": "U0BRIDGEBOT", "bot_id": "B0OURBRIDGE", "app_id": "A0BRIDGEAPP", "text": "reply"})),
        // An unknown bot.
        event(203, json!({"channel_id": CHANNEL, "message_ts": "1792000803.000200", "bot_id": "B0STRANGERB", "text": "noise"})),
        // The owner's plain message.
        owner_message(204, "1792000804.000200", None, "plain"),
        FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None, json!({}))).unwrap();
    let first = commit_next(&mut subscription);
    assert_eq!(first.events(), [CommittableEvent::Checkpoint]);

    let via_app = commit_next(&mut subscription);
    let message = single_message(&via_app);
    assert_eq!(message.sender_id().as_str(), OWNER);
    assert_eq!(message.text(), "github links please");
    assert!(message.is_thread_reply());

    let bot_candidate = commit_next(&mut subscription);
    assert_eq!(bot_candidate.cursor().as_str(), "slack1:seq:202");
    assert_eq!(
        single_rejection(&bot_candidate).reason(),
        RejectionReason::SenderNotAllowed
    );
    assert_eq!(
        single_rejection(&bot_candidate).sender_id().as_str(),
        "U0BRIDGEBOT"
    );
    let unknown_bot = commit_next(&mut subscription);
    assert_eq!(unknown_bot.cursor().as_str(), "slack1:seq:203");
    assert_eq!(unknown_bot.events(), [CommittableEvent::Checkpoint]);

    let plain = commit_next(&mut subscription);
    assert_eq!(single_message(&plain).text(), "plain");
}

#[test]
fn eligible_rejections_preserve_exact_metadata_and_advance_the_cursor() {
    let guest = "U0GUEST001";
    let fake = FakeTransport::new();
    let mut script = Vec::new();
    for (index, subtype) in [
        None,
        Some("thread_broadcast"),
        Some("file_share"),
        Some("me_message"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut message = json!({"channel_id": CHANNEL, "message_ts": format!("179200080{}.000100", index + 1), "slack_user_id": guest, "app_id": "A0DELIVERY1", "bot_id": "B0ANNOTATE1", "text": "unallowed human, if confirmed by account lookup"});
        if let Some(subtype) = subtype {
            message["subtype"] = json!(subtype);
        }
        script.push(event(51 + index as u64, message));
    }
    script.push(owner_message(
        55,
        "1792000805.000100",
        None,
        "  &lt;ignored&gt; owner note",
    ));
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:50"),
            json!({"ignore_text_prefixes": ["<ignored>"]}),
        ),
    )
    .unwrap();
    for index in 0..5 {
        let batch = commit_next(&mut subscription);
        assert_eq!(
            batch.cursor().as_str(),
            format!("slack1:seq:{}", 51 + index)
        );
        let rejected = single_rejection(&batch);
        assert_eq!(rejected.channel_id().as_str(), CHANNEL);
        assert_eq!(
            rejected.message_id().as_str(),
            format!("{CHANNEL}/messages/179200080{}.000100", index + 1)
        );
        assert_eq!(
            rejected.sender_id().as_str(),
            if index == 4 { OWNER } else { guest }
        );
        assert_eq!(
            rejected.reason(),
            if index == 4 {
                RejectionReason::IgnoredPrefix
            } else {
                RejectionReason::SenderNotAllowed
            }
        );
    }
    assert!(fake.state().posts.is_empty());
    assert!(
        fake.state().reactions.is_empty(),
        "the subscription never writes reactions"
    );
}

#[test]
fn edits_deletes_bots_notices_and_invalid_metadata_have_no_rejection_feedback() {
    let base = json!({"channel_id": CHANNEL, "message_ts": "1792000801.000100", "slack_user_id": "U0GUEST001", "text": "not accepted"});
    let mut messages = Vec::new();
    for subtype in [
        "message_changed",
        "message_deleted",
        "channel_join",
        "channel_topic",
        "bot_message",
        "app_message",
    ] {
        let mut message = base.clone();
        message["subtype"] = json!(subtype);
        messages.push(message);
    }
    for (key, value) in [
        ("channel_id", json!("C0OTHER0001")),
        ("message_ts", json!("1792000000.000100")),
        ("message_ts", json!("not-a-timestamp")),
        ("slack_user_id", json!("not-a-user")),
        ("slack_user_id", Value::Null),
    ] {
        let mut message = base.clone();
        message[key] = value;
        messages.push(message);
    }
    let count = messages.len();
    let fake = FakeTransport::new();
    let mut script = messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| event(101 + index as u64, message))
        .collect::<Vec<_>>();
    // Even a normal-looking Slack extension on a non-message envelope is not a rejection.
    script.push(FakeStep::Line(json!({"seq": 101 + count as u64, "iris_seq_id": 101 + count as u64, "type": "conversation.updated", "payload": {"event_type": "conversation.updated", "slack_message": base}}).to_string()));
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some("slack1:since:1792000800000"), json!({})),
    )
    .unwrap();
    for index in 0..=count {
        let batch = commit_next(&mut subscription);
        assert_eq!(
            batch.cursor().as_str(),
            format!("slack1:seq:{}", 101 + index)
        );
        assert_eq!(batch.events(), [CommittableEvent::Checkpoint]);
    }
    assert!(fake.state().reactions.is_empty());
}

#[test]
fn an_allowed_senders_refused_message_is_counted_durably_and_no_one_elses() {
    // Live finding 2026-10-19: owner messages were dropped while every health signal stayed
    // green. A refused message from an allowed sender is now counted beside the diagnostics log.
    let directory = std::env::temp_dir().join(format!("slack-refusal-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let log = directory.join("plugin.log");
    let fake = FakeTransport::new();
    fake.push_script(vec![
        // The owner, with an ignored prefix: refused, counted.
        owner_message(301, "1792000901.000200", None, "[coordinator] note"),
        // The owner in a channel this bridge does not watch: refused, counted.
        event(302, json!({"channel_id": "C0OTHERCHAN", "message_ts": "1792000902.000200", "slack_user_id": OWNER, "text": "elsewhere"})),
        // Someone not allowed: refused, NOT counted.
        event(303, json!({"channel_id": CHANNEL, "message_ts": "1792000903.000200", "slack_user_id": "U0STRANGER0", "text": "hi"})),
        FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            None,
            json!({
                "ignore_text_prefixes": ["[coordinator]"],
                "diagnostics_log": log.to_str().unwrap(),
            }),
        ),
    )
    .unwrap();
    let first = commit_next(&mut subscription);
    assert_eq!(first.events(), [CommittableEvent::Checkpoint]);
    let ignored = commit_next(&mut subscription);
    assert_eq!(
        single_rejection(&ignored).reason(),
        RejectionReason::IgnoredPrefix
    );
    assert_eq!(single_rejection(&ignored).sender_id().as_str(), OWNER);
    assert_eq!(
        commit_next(&mut subscription).events(),
        [CommittableEvent::Checkpoint]
    );
    let stranger = commit_next(&mut subscription);
    assert_eq!(
        single_rejection(&stranger).reason(),
        RejectionReason::SenderNotAllowed
    );
    assert_eq!(
        single_rejection(&stranger).sender_id().as_str(),
        "U0STRANGER0"
    );
    let record: Value = serde_json::from_slice(
        &std::fs::read(directory.join(chat_subscription_slack::refusals::REFUSALS_FILE)).unwrap(),
    )
    .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(
        record["schema"],
        chat_subscription_slack::refusals::REFUSALS_SCHEMA
    );
    assert_eq!(record["count"], 2);
    assert_eq!(record["by_reason"]["ignored prefix"], 1);
    assert_eq!(record["by_reason"]["other channel"], 1);
    let recent = record["recent"].as_array().unwrap();
    assert_eq!(recent[0]["message_ts"], "1792000901.000200");
    assert_eq!(recent[1]["channel_id"], "C0OTHERCHAN");
    assert!(recent.iter().all(|refusal| refusal["user_id"] == OWNER));
}

static QUIET_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn quiet_clock() -> u64 {
    QUIET_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_tail_that_looks_like_a_crewmate_or_stays_silent_is_noted_once() {
    // #390 slack-inbound-identity: a tail run as the posting app's Crewmate subscribed and
    // received no event for hours. The diagnostics log now says so.
    let directory =
        std::env::temp_dir().join(format!("slack-identity-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let log = directory.join("plugin.log");
    let fake = FakeTransport::new();
    fake.push_script(vec![
        FakeStep::Stderr(
            "ERROR: could not obtain a credential for CREWMATE:4520000000000000".to_owned(),
        ),
        FakeStep::Stderr("Crewmate: no detail".to_owned()),
        FakeStep::Idle,
        FakeStep::Idle,
        FakeStep::Idle,
    ]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(quiet_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(None, json!({"diagnostics_log": log.to_str().unwrap()})),
    )
    .unwrap();
    commit_next(&mut subscription);
    let heartbeat = |subscription: &mut ChatSubscription| {
        assert!(matches!(
            subscription.next_item().expect("item"),
            Some(SubscriptionItem::Heartbeat(_))
        ));
    };
    // Both stderr lines are read before the first heartbeat; the warning is written once.
    heartbeat(&mut subscription);
    QUIET_CLOCK.store(
        NOW_MILLIS + 30 * 60 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    heartbeat(&mut subscription);
    heartbeat(&mut subscription);
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(text.matches("names a Crewmate").count(), 1, "{text}");
    assert!(
        text.contains("Point cli_path at a client that runs as the human member"),
        "{text}"
    );
    assert_eq!(
        text.matches("no event has arrived in the 30 minutes")
            .count(),
        1,
        "{text}"
    );
}

static BUSY_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn busy_clock() -> u64 {
    BUSY_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_stream_that_carries_events_is_never_noted_as_silent() {
    let directory = std::env::temp_dir().join(format!("slack-busy-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let log = directory.join("plugin.log");
    let fake = FakeTransport::new();
    fake.push_script(vec![
        event(
            401,
            json!({"channel_id": CHANNEL, "message_ts": "1792000951.000100", "slack_user_id": "U0STRANGER1", "text": "hi"}),
        ),
        FakeStep::Idle,
    ]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(busy_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(None, json!({"diagnostics_log": log.to_str().unwrap()})),
    )
    .unwrap();
    commit_next(&mut subscription);
    commit_next(&mut subscription);
    // A day past the subscription by the fake clock: an event was seen, so nothing is noted.
    BUSY_CLOCK.store(
        NOW_MILLIS + 24 * 60 * 60 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    assert!(matches!(
        subscription.next_item().expect("item"),
        Some(SubscriptionItem::Heartbeat(_))
    ));
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert!(!text.contains("no event has arrived"), "{text}");
}

// #399 slack-quiet-cursor: the tail filters events in the client, so in a quiet channel the
// stream's sequence moved on for hours while the cursor stood still, and a restart after more
// than the stream's retention found a gap. These scripts use the client's own standard error.

fn heartbeat_line() -> FakeStep {
    FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned())
}

fn catchup_from(start: u64) -> Vec<FakeStep> {
    vec![
        FakeStep::Stderr(format!("Catching up from {start}...")),
        FakeStep::Stderr("Fetched 0 events".to_owned()),
        FakeStep::Stderr("Catch-up complete (0 events). Switching to live streaming...".to_owned()),
    ]
}

fn subscribed_at(position: u64) -> FakeStep {
    FakeStep::Stderr(format!(
        "\u{1b}[2mSubscribe response: SubscribeResponse(seqId={position}, \
         lastIssuedSeqId={position}, syncId=702801000, requestedPositionSeqId={position})\u{1b}[0m"
    ))
}

fn checkpoint_at(batch: &DeliveryBatch, cursor: &str) {
    assert_eq!(batch.cursor().as_str(), cursor);
    assert_eq!(batch.events(), [CommittableEvent::Checkpoint]);
}

#[test]
fn a_quiet_channel_moves_the_cursor_to_the_proven_stream_position() {
    let fake = FakeTransport::new();
    let mut script = catchup_from(223_201);
    script.extend([subscribed_at(225_029), heartbeat_line()]);
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:223201"), json!({})))
            .unwrap();
    checkpoint_at(&commit_next(&mut subscription), "slack1:seq:225029");
    assert_eq!(fake.state().opened[0].catchup, Catchup::Sequence(223_201));
    subscription.close().unwrap();

    // A restart resumes from the new position: inside the retention, so no gap.
    fake.push_script(vec![owner_message(
        225_030,
        "1792000830.000100",
        None,
        "after the quiet spell",
    )]);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:225029"), json!({})))
            .unwrap();
    let batch = commit_next(&mut subscription);
    assert_eq!(batch.cursor().as_str(), "slack1:seq:225030");
    assert_eq!(single_message(&batch).text(), "after the quiet spell");
    assert_eq!(fake.state().opened[1].catchup, Catchup::Sequence(225_029));
    subscription.close().unwrap();
}

#[test]
fn an_event_racing_the_proof_is_delivered_and_never_skipped() {
    let fake = FakeTransport::new();
    // The plugin reads the client's two pipes separately: here the subscribe response is read
    // before the catch-up event the client had already written to its standard output.
    let mut script = catchup_from(100);
    script.extend([
        subscribed_at(150),
        owner_message(100, "1792000801.000100", None, "already admitted"),
        owner_message(120, "1792000802.000100", None, "caught up"),
        heartbeat_line(),
        owner_message(151, "1792000803.000100", None, "live"),
    ]);
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:100"), json!({}))).unwrap();
    let caught_up = commit_next(&mut subscription);
    assert_eq!(caught_up.cursor().as_str(), "slack1:seq:120");
    assert_eq!(single_message(&caught_up).text(), "caught up");
    checkpoint_at(&commit_next(&mut subscription), "slack1:seq:150");
    let live = commit_next(&mut subscription);
    assert_eq!(live.cursor().as_str(), "slack1:seq:151");
    assert_eq!(single_message(&live).text(), "live");
    subscription.close().unwrap();
}

#[test]
fn a_proof_behind_a_delivered_event_does_not_move_the_cursor_back() {
    let fake = FakeTransport::new();
    // The heartbeat was read first, and a live event overtook the subscribe response.
    let mut script = vec![heartbeat_line()];
    script.extend(catchup_from(100));
    script.extend([
        owner_message(160, "1792000804.000100", None, "live first"),
        subscribed_at(150),
        owner_message(161, "1792000805.000100", None, "next"),
    ]);
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:100"), json!({}))).unwrap();
    assert_eq!(
        commit_next(&mut subscription).cursor().as_str(),
        "slack1:seq:160"
    );
    assert_eq!(
        commit_next(&mut subscription).cursor().as_str(),
        "slack1:seq:161"
    );
    subscription.close().unwrap();
}

#[test]
fn an_unproven_subscribe_position_commits_nothing() {
    let fake = FakeTransport::new();
    // Catch-up ended in an error (no "Fetched" line), so the response proves nothing.
    fake.push_script(vec![
        FakeStep::Stderr("Catching up from 100...".to_owned()),
        FakeStep::Stderr("Fetch error (ServerError): unavailable.".to_owned()),
        subscribed_at(150),
        heartbeat_line(),
        owner_message(151, "1792000803.000100", None, "live"),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:100"), json!({}))).unwrap();
    assert_eq!(
        commit_next(&mut subscription).cursor().as_str(),
        "slack1:seq:151"
    );
    subscription.close().unwrap();
}

static REFRESH_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn refresh_clock() -> u64 {
    REFRESH_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_cursor_that_stays_still_reopens_the_stream_and_is_refreshed() {
    let fake = FakeTransport::new();
    // The first stream proves nothing (its tail started without these lines).
    fake.push_script(vec![FakeStep::Idle, FakeStep::Idle]);
    // The reopened stream replays everything after the committed sequence, then proves the head.
    let mut second = catchup_from(500);
    second.extend([
        owner_message(500, "1792000801.000100", None, "already admitted"),
        owner_message(600, "1792000806.000100", None, "arrived during the reopen"),
        subscribed_at(900),
        heartbeat_line(),
    ]);
    fake.push_script(second);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(refresh_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:500"),
            json!({"cursor_refresh_seconds": 600}),
        ),
    )
    .unwrap();
    let heartbeat = |subscription: &mut ChatSubscription| {
        assert!(matches!(
            subscription.next_item().expect("item"),
            Some(SubscriptionItem::Heartbeat(_))
        ));
    };
    heartbeat(&mut subscription);
    assert_eq!(fake.state().opened.len(), 1);
    REFRESH_CLOCK.store(
        NOW_MILLIS + 600 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    heartbeat(&mut subscription);
    assert_eq!(fake.state().opened.len(), 2);
    assert_eq!(fake.state().opened[1].catchup, Catchup::Sequence(500));
    let replayed = commit_next(&mut subscription);
    assert_eq!(replayed.cursor().as_str(), "slack1:seq:600");
    assert_eq!(
        single_message(&replayed).text(),
        "arrived during the reopen"
    );
    checkpoint_at(&commit_next(&mut subscription), "slack1:seq:900");
    subscription.close().unwrap();
}

static SINCE_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn since_clock() -> u64 {
    SINCE_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_time_cursor_is_not_refreshed_and_a_failed_reopen_is_retryable() {
    let fake = FakeTransport::new();
    fake.push_script(vec![FakeStep::Idle, FakeStep::Idle]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(since_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(None, json!({"cursor_refresh_seconds": 600})),
    )
    .unwrap();
    commit_next(&mut subscription);
    SINCE_CLOCK.store(
        NOW_MILLIS + 24 * 60 * 60 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    assert!(matches!(
        subscription.next_item().expect("item"),
        Some(SubscriptionItem::Heartbeat(_))
    ));
    assert_eq!(fake.state().opened.len(), 1);
    subscription.close().unwrap();

    // A sequence cursor whose reopen fails reports a retryable failure; the host reconnects
    // from the saved cursor.
    fake.push_script(vec![FakeStep::Idle]);
    fake.push_script(vec![FakeStep::OpenFails(
        chat_subscription_slack::transport::TransportError::not_applied(
            "client_unavailable",
            "the Slack client could not be started",
            true,
        ),
    )]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(since_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some("slack1:seq:7"), json!({"cursor_refresh_seconds": 600})),
    )
    .unwrap();
    SINCE_CLOCK.store(
        NOW_MILLIS + 25 * 60 * 60 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    let error = subscription.next_item().expect_err("reopen fails");
    assert!(error.to_string().contains("client_unavailable"), "{error}");
    assert_eq!(fake.state().opened.len(), 3);
}

#[test]
fn cursor_refresh_seconds_is_validated() {
    let fake = FakeTransport::new();
    for value in [json!(1), json!(599), json!(21_601), json!("600")] {
        let mut backend = make_backend(&fake);
        assert!(
            ChatSubscription::open(
                &mut backend,
                &request(None, json!({"cursor_refresh_seconds": value})),
            )
            .is_err(),
            "{value}"
        );
    }
    for value in [0, 600, 21_600] {
        fake.push_script(vec![]);
        let mut backend = make_backend(&fake);
        ChatSubscription::open(
            &mut backend,
            &request(None, json!({"cursor_refresh_seconds": value})),
        )
        .unwrap()
        .close()
        .unwrap();
    }
}

static STOP_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn stop_clock() -> u64 {
    STOP_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn a_reopen_that_proves_nothing_stops_further_reopens() {
    // Without this, each reopen would restart catch-up from the same sequence, older every
    // time, until the client reported it beyond the retention and the bridge stopped.
    let fake = FakeTransport::new();
    fake.push_script(vec![FakeStep::Idle]);
    // The reopened tail's catch-up fails, so it proves nothing.
    fake.push_script(vec![
        FakeStep::Stderr("Catching up from 500...".to_owned()),
        FakeStep::Stderr("Fetch throttled after 5 retries.".to_owned()),
        subscribed_at(900),
        heartbeat_line(),
        FakeStep::Idle,
        FakeStep::Idle,
    ]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(stop_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:500"),
            json!({"cursor_refresh_seconds": 600}),
        ),
    )
    .unwrap();
    let mut heartbeat_at = |seconds: u64| {
        STOP_CLOCK.store(
            NOW_MILLIS + seconds * 1_000,
            std::sync::atomic::Ordering::SeqCst,
        );
        assert!(matches!(
            subscription.next_item().expect("item"),
            Some(SubscriptionItem::Heartbeat(_))
        ));
        fake.state().opened.len()
    };
    assert_eq!(heartbeat_at(600), 2);
    // The reopened stream gets one full interval to prove a position, then reopening stops.
    assert_eq!(heartbeat_at(900), 2);
    assert_eq!(heartbeat_at(1_200), 2);
    assert_eq!(heartbeat_at(10_000), 2);
}

static OVERRIDE_CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(NOW_MILLIS);

fn override_clock() -> u64 {
    OVERRIDE_CLOCK.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn the_override_mode_never_reopens() {
    let fake = FakeTransport::new();
    fake.push_script(vec![FakeStep::Idle]);
    let mut backend = SlackBackend::new(Box::new({
        let fake = fake.clone();
        move |_config| Ok(Box::new(fake.clone()) as Box<dyn SlackTransport>)
    }))
    .with_clock(override_clock);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(
            Some("slack1:seq:500"),
            json!({"cursor_refresh_seconds": 600, "subscription_mode": "override"}),
        ),
    )
    .unwrap();
    OVERRIDE_CLOCK.store(
        NOW_MILLIS + 24 * 60 * 60 * 1_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    assert!(matches!(
        subscription.next_item().expect("item"),
        Some(SubscriptionItem::Heartbeat(_))
    ));
    assert_eq!(fake.state().opened.len(), 1);
}

#[test]
fn an_event_behind_a_proven_position_is_a_gap_not_a_skip() {
    // Should a proof ever be wrong, a channel event at or before it arrives later; it is
    // reported rather than silently dropped as a replay.
    let fake = FakeTransport::new();
    let mut script = catchup_from(100);
    script.extend([
        subscribed_at(150),
        heartbeat_line(),
        // A replay of an event already read is not new, and is skipped as before.
        owner_message(100, "1792000801.000100", None, "already admitted"),
        owner_message(120, "1792000802.000100", None, "behind the proof"),
    ]);
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:100"), json!({}))).unwrap();
    checkpoint_at(&commit_next(&mut subscription), "slack1:seq:150");
    let gap = next_batch(&mut subscription);
    // At its far side (#2440 D6): the bridge commits it and the stream goes on.
    assert_eq!(gap.cursor().as_str(), format!("slack1:since:{NOW_MILLIS}"));
    match gap.events() {
        [CommittableEvent::Gap(gap)] => {
            assert!(gap.reason().unwrap().contains("event 120"), "{gap:?}");
        }
        other => panic!("expected a gap, found {other:?}"),
    }
}

#[test]
fn a_dropped_line_before_the_barrier_cancels_the_proof() {
    let fake = FakeTransport::new();
    let mut script = catchup_from(100);
    script.extend([
        FakeStep::Line("{truncated".to_owned()),
        subscribed_at(150),
        heartbeat_line(),
        owner_message(151, "1792000803.000100", None, "live"),
    ]);
    fake.push_script(script);
    let mut backend = make_backend(&fake);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some("slack1:seq:100"), json!({}))).unwrap();
    assert_eq!(
        commit_next(&mut subscription).cursor().as_str(),
        "slack1:seq:151"
    );
}

/// A thread reply as the event stream carries it: the shape of the owner's reply captured on
/// 2026-10-21 (identifiers, names and text replaced), whose thread root, a message with a file,
/// the stream never carried (#415 slack-file-share-delivery).
fn captured_reply(sequence: u64, ts: &str, root: &str) -> FakeStep {
    FakeStep::Line(
        json!({
            "seq": sequence, "ts": 1.0, "type": "message.created", "source": "slack",
            "iris_seq_id": sequence, "event_ts": 1_792_637_725_398_u64,
            "payload": {
                "event_id": "evt-0001", "source": "slack", "event_type": "message.created",
                "entity_type": "message", "entity_id": format!("T0TEAM00001:{CHANNEL}:{ts}"),
                "container_type": "channel", "container_id": format!("T0TEAM00001:{CHANNEL}"),
                "actor_id": 1, "timestamp_ms": 1_792_637_725_398_u64,
                "source_timestamp_ms": 1_792_637_725_398_u64, "ingested_at_ms": 1_792_637_726_000_u64,
                "actor_name": "Owner",
                "context": {
                    "snippet": "a reply", "actor_name": "Owner",
                    "actor": {"intern_fbid": 1, "display_name": "Owner", "workplace_id": 2, "actor_type": "HUMAN"},
                    "ancestry": {
                        "container": {"entity_type": "channel", "entity_id": CHANNEL},
                        "parent": {"entity_type": "message", "entity_id": root}
                    }
                },
                "viewer_relevance": {"is_actor_self": true, "is_mentioned": false, "is_direct": false},
                "slack_message": {
                    "team_id": "T0TEAM00001", "channel_id": CHANNEL, "message_ts": ts,
                    "thread_ts": root, "slack_user_id": OWNER, "slack_event_id": "Ev0001",
                    "app_id": "A0APP000001", "text": "Maybe just re-roll if too similar?",
                    "channel_type": "channel", "blocks_json": "[]"
                }
            }
        })
        .to_string(),
    )
}

#[test]
fn a_reply_whose_thread_root_the_stream_never_carried_is_delivered_and_the_root_is_logged_once() {
    let directory =
        std::env::temp_dir().join(format!("slack-uncarried-root-test-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let log = directory.join("plugin.log");
    let fake = FakeTransport::new();
    fake.push_script(vec![
        // Carried: a top-level message; one that arrives late, older than it, and a reply in a
        // thread between the two, whose root may have come before this stream did; then (the
        // root with a file is never published) two replies in its thread, a reply in a carried
        // thread, and one in a thread older than anything this stream carried.
        owner_message(
            10,
            "1792000900.000100",
            None,
            "an earlier top-level message",
        ),
        owner_message(11, "1792000880.000010", None, "late"),
        owner_message(
            12,
            "1792000960.000700",
            Some("1792000890.000020"),
            "in a thread before",
        ),
        captured_reply(13, "1792000925.000300", "1792000909.000200"),
        captured_reply(14, "1792000930.000400", "1792000909.000200"),
        owner_message(
            15,
            "1792000940.000500",
            Some("1792000900.000100"),
            "in a carried thread",
        ),
        owner_message(
            16,
            "1792000950.000600",
            Some("1792000850.000050"),
            "in an older thread",
        ),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(None, json!({"diagnostics_log": log.to_str().unwrap()})),
    )
    .unwrap();
    for _ in 0..4 {
        commit_next(&mut subscription);
    }
    // The reply is a request as ever, routed to its thread.
    let reply = commit_next(&mut subscription);
    let message = single_message(&reply);
    assert_eq!(message.text(), "Maybe just re-roll if too similar?");
    assert_eq!(
        message.thread_id().as_str(),
        format!("{CHANNEL}/threads/1792000909.000200")
    );
    for _ in 14..=16 {
        single_message(&commit_next(&mut subscription));
    }
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(
        text.matches("whose root this stream has not carried")
            .count(),
        1,
        "{text}"
    );
    assert!(
        text.contains("event 13: thread reply 1792000925.000300 (user U0OWNER0001) is in thread 1792000909.000200"),
        "{text}"
    );
    assert!(!text.contains("thread 1792000900.000100,"), "{text}");
    assert!(!text.contains("thread 1792000850.000050"), "{text}");
    assert!(!text.contains("thread 1792000890.000020"), "{text}");
}

#[test]
fn relay_peer_and_stranger_bot_posts_are_delivered_in_the_relay_channel() {
    // A listed peer bot's bot_message post in the relay channel is delivered
    // to the bridge (which classifies it as relay, never a request). An
    // unlisted bot in that channel is also delivered, so the bridge can
    // route it to relay-in in stranger-only mode (quarantine plus alarm,
    // never delivery, never a request); unlisted bots elsewhere are not.
    let peer = "U0PEERBOT01";
    let fake = FakeTransport::new();
    fake.push_script(vec![
        event(201, json!({"channel_id": CHANNEL, "message_ts": "1792000801.000100", "slack_user_id": peer, "subtype": "bot_message", "bot_id": "B0BOT000001", "text": "relay post"})),
        event(202, json!({"channel_id": CHANNEL, "message_ts": "1792000802.000100", "slack_user_id": "U0OTHERBOT1", "subtype": "bot_message", "bot_id": "B0BOT000002", "text": "unlisted bot"})),
        owner_message(203, "1792000803.000100", None, "owner still works"),
        FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let relay_request = request(
        None,
        json!({"relay_channels": [{"channel": CHANNEL, "peer_senders": [peer]}]}),
    )
    .with_relay_senders(vec![SenderId::new(peer).unwrap()])
    .unwrap()
    .with_relay_channels(vec![chat_subscription::ChannelId::new(CHANNEL).unwrap()])
    .unwrap();
    let mut subscription = ChatSubscription::open(&mut backend, &relay_request).unwrap();
    // The lineage checkpoint(s), then the peer's relay post.
    let relay = loop {
        let batch = commit_next(&mut subscription);
        if matches!(batch.events(), [CommittableEvent::MessageCreated(_)]) {
            break batch;
        }
    };
    let message = single_message(&relay);
    assert_eq!(message.sender_id().as_str(), peer);
    assert_eq!(message.text(), "relay post");
    // The unlisted bot in the relay channel is delivered as a stranger.
    let stranger = loop {
        let batch = commit_next(&mut subscription);
        if matches!(batch.events(), [CommittableEvent::MessageCreated(_)]) {
            break batch;
        }
    };
    assert_eq!(
        single_message(&stranger).sender_id().as_str(),
        "U0OTHERBOT1"
    );
    // Then the owner's post still works.
    let owner = loop {
        let batch = commit_next(&mut subscription);
        if matches!(batch.events(), [CommittableEvent::MessageCreated(_)]) {
            break batch;
        }
    };
    assert_eq!(single_message(&owner).sender_id().as_str(), OWNER);
}

#[test]
fn relay_poll_seconds_is_absent_by_default_and_validated() {
    let absent =
        chat_subscription_slack::plugin::PluginConfig::from_request(&request(None, json!({})))
            .expect("config without relay_poll_seconds");
    assert_eq!(absent.relay_poll, None);
    let present = chat_subscription_slack::plugin::PluginConfig::from_request(&request(
        None,
        json!({"relay_poll_seconds": 30}),
    ))
    .expect("config with relay_poll_seconds");
    assert_eq!(present.relay_poll, Some(std::time::Duration::from_secs(30)));
    for bad in [
        json!({"relay_poll_seconds": 4}),
        json!({"relay_poll_seconds": 61}),
        json!({"relay_poll_seconds": "30"}),
    ] {
        let Err(error) =
            chat_subscription_slack::plugin::PluginConfig::from_request(&request(None, bad))
        else {
            panic!("configuration should be refused");
        };
        assert_eq!(error.code(), "slack_configuration_invalid");
    }
}

#[test]
fn a_long_owner_message_reaches_the_bridge_whole() {
    // #2439 chat-never-truncate (S4): an owner message over 32,000 bytes reached the bridge with
    // its tail cut. One of 100 KB, and one with every byte a JSON escape, arrive whole.
    let long: String = (0..4_000)
        .map(|n| format!("line {n:05} of a long brief\n"))
        .collect();
    assert!(long.len() > 100_000);
    let escaped = "\"\\".repeat(30_000);
    let fake = FakeTransport::new();
    fake.push_script(vec![
        owner_message(101, "1792000801.000100", None, &long),
        owner_message(102, "1792000802.000100", None, &escaped),
        FakeStep::Line(r#"{"type":"HEARTBEAT","ts":1.0}"#.to_owned()),
    ]);
    let mut backend = make_backend(&fake);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None, json!({}))).unwrap();
    let first = commit_next(&mut subscription);
    assert_eq!(first.events(), [CommittableEvent::Checkpoint]);
    let batch = commit_next(&mut subscription);
    let text = single_message(&batch).text();
    assert_eq!(text.len(), long.len(), "whole, not cut");
    assert!(!text.contains("truncated"), "no truncation marker");
    let batch = commit_next(&mut subscription);
    assert_eq!(single_message(&batch).text(), escaped);
}
