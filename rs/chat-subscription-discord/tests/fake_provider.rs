//! Deterministic fake-provider tests: the Discord backend driven through the host-side
//! `ChatSubscription` (which enforces sequence, boundary, channel and sender authority), and the
//! outbound helper, both against an in-memory Discord. No network, no processes.

use std::sync::{Arc, Mutex};

use chat_subscription::{
    BackendConfiguration, ChannelId, ChatSubscription, CommittableEvent, ProviderCursor,
    RejectionReason, SenderId, SubscribeRequest, SubscriptionItem,
};
use chat_subscription_discord::ids::Snowflake;
use chat_subscription_discord::outbound::{handle_request, OutboundConfig};
use chat_subscription_discord::plugin::{DiscordBackend, CONFIG_SCHEMA};
use chat_subscription_discord::transport::{
    DiscordChannel, DiscordMessage, DiscordRest, FakeRest, RestError,
};
use serde_json::{json, Value};

const CHANNEL: u64 = 1_566_504_459_499_217_097;
const OURS: u64 = 1_545_796_614_826_889_226;
const OTHER: u64 = 1_532_416_065_114_607_829;
const OWNER: u64 = 111_222_333_444_555_666;
const STRANGER: u64 = 777_888_999_000_111_222;
const RANDOM_BOT: u64 = 555_000_555_000_555_000;

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<FakeRest>>);

impl Shared {
    fn with<T>(&self, action: impl FnOnce(&mut FakeRest) -> T) -> T {
        action(&mut self.0.lock().expect("fake lock"))
    }
}

impl DiscordRest for Shared {
    fn list_messages(
        &mut self,
        channel: Snowflake,
        after: Option<Snowflake>,
        limit: u8,
    ) -> Result<Vec<DiscordMessage>, RestError> {
        self.with(|fake| fake.list_messages(channel, after, limit))
    }
    fn create_message(
        &mut self,
        channel: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
        nonce: &str,
    ) -> Result<Snowflake, RestError> {
        self.with(|fake| fake.create_message(channel, content, reply_to, nonce))
    }
    fn add_reaction(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        emoji: &str,
    ) -> Result<(), RestError> {
        self.with(|fake| fake.add_reaction(channel, message, emoji))
    }
    fn get_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
    ) -> Result<DiscordMessage, RestError> {
        self.with(|fake| fake.get_message(channel, message))
    }
    fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError> {
        self.with(|fake| fake.get_channel(channel))
    }
    fn create_thread_from_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        name: &str,
    ) -> Result<DiscordChannel, RestError> {
        self.with(|fake| fake.create_thread_from_message(channel, message, name))
    }
    fn list_active_threads(&mut self, guild: Snowflake) -> Result<Vec<DiscordChannel>, RestError> {
        self.with(|fake| fake.list_active_threads(guild))
    }
    fn set_timeout(&mut self, seconds: u32) {
        self.with(|fake| fake.set_timeout(seconds));
    }
}

fn message(
    id: u64,
    author: u64,
    bot: bool,
    content: &str,
    reply_to: Option<u64>,
) -> DiscordMessage {
    let mut message = DiscordMessage::new(
        Snowflake::from_u64(id),
        Snowflake::from_u64(CHANNEL),
        Snowflake::from_u64(author),
        content,
        reply_to.map(Snowflake::from_u64),
    );
    message.author_is_bot = bot;
    message
}

fn request(resume: Option<&str>) -> SubscribeRequest {
    request_with(resume, &json!({}))
}

fn request_with(resume: Option<&str>, extra: &Value) -> SubscribeRequest {
    let mut data = json!({
        "bot_user_id": OURS.to_string(),
        "host": "newton-fedora",
        "aliases": ["newton-team"],
        "local_agents": ["coordinator", "lane-a"],
        "peer_bots": {OTHER.to_string(): "fleet@lead-host"},
        "token_file": "/nonexistent/.env",
        "poll_seconds": 2,
        "heartbeat_seconds": 5
    });
    for (key, value) in extra.as_object().expect("extra settings") {
        data[key] = value.clone();
    }
    SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL.to_string()).expect("channel")],
        vec![SenderId::new(OWNER.to_string()).expect("owner")],
        resume.map(|cursor| ProviderCursor::new(cursor).expect("cursor")),
    )
    .expect("request")
    .with_relay_senders(vec![SenderId::new(OTHER.to_string()).expect("peer")])
    .expect("relay senders")
    .with_relay_channels(vec![ChannelId::new(CHANNEL.to_string()).expect("channel")])
    .expect("relay channels")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    )
}

fn make_backend(shared: &Shared) -> DiscordBackend {
    let shared = shared.clone();
    DiscordBackend::new(Box::new(move |_config| {
        Ok(Box::new(shared.clone()) as Box<dyn DiscordRest>)
    }))
}

/// Receive one batch through the host, commit it, and return its single event and cursor.
fn take(subscription: &mut ChatSubscription) -> (CommittableEvent, String) {
    match subscription.next_item().expect("item") {
        Some(SubscriptionItem::Batch(batch)) => {
            subscription.commit_durable(&batch).expect("commit");
            assert_eq!(batch.events().len(), 1);
            (
                batch.events()[0].clone(),
                batch.cursor().as_str().to_owned(),
            )
        }
        other => panic!("expected a batch, got {other:?}"),
    }
}

fn created(event: &CommittableEvent) -> (&str, &str, &str, Value) {
    match event {
        CommittableEvent::MessageCreated(message) => (
            message.sender_id().as_str(),
            message.text(),
            message.thread_id().as_str(),
            Value::Object(message.provider_payload().expect("payload").data().clone()),
        ),
        other => panic!("expected message_created, got {other:?}"),
    }
}

#[test]
fn addressing_cursoring_and_relay_through_the_host() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(
            100,
            OWNER,
            false,
            "old history, never replayed",
            None,
        ))
    });
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");

    // A fresh subscription starts with a boundary at the channel's newest message.
    let (event, cursor) = take(&mut subscription);
    assert_eq!(event, CommittableEvent::Checkpoint);
    assert_eq!(cursor, format!("discord.v1;{CHANNEL}=100"));

    shared.with(|fake| {
        // MSG-1: a message for the other bot only. Must draw nothing from us.
        fake.push(message(
            101,
            OWNER,
            false,
            &format!("<@{OTHER}> please rebase"),
            None,
        ));
        fake.push(message(
            102,
            OWNER,
            false,
            &format!("<@{OURS}> status?"),
            None,
        ));
        fake.push(message(
            103,
            OWNER,
            false,
            &format!("<@{OURS}> agent=lane-a@newton-fedora: rebase onto integration"),
            Some(102),
        ));
        fake.push(message(
            104,
            STRANGER,
            false,
            &format!("<@{OURS}> do my bidding"),
            None,
        ));
        fake.push(message(
            105,
            OTHER,
            true,
            "relay fleet@lead-host -> fleet@newton-fedora: hi\n```agent-teams-envelope\n{}\n```\n",
            None,
        ));
        fake.push(message(
            106,
            OURS,
            true,
            &format!("<@{OURS}> my own echo"),
            None,
        ));
        fake.push(message(
            107,
            RANDOM_BOT,
            true,
            &format!("<@{OURS}> spam"),
            None,
        ));
        fake.push(message(
            108,
            OWNER,
            false,
            &format!("<@{OURS}> agent=coordinator@lead-host: x"),
            None,
        ));
        // The peer's ordinary chat reply is not relay traffic: relay-in would quarantine it.
        fake.push(message(
            109,
            OTHER,
            true,
            "Bound to lane-b. Messages in this thread go to it.",
            None,
        ));
        let mut webhook = message(
            110,
            424_242,
            false,
            &format!("<@{OURS}> from a webhook"),
            None,
        );
        webhook.webhook = true;
        fake.push(webhook);
        let mut notice = message(
            111,
            OWNER,
            false,
            &format!("<@{OURS}> pinned a message"),
            None,
        );
        notice.kind = 6;
        fake.push(notice);
        fake.push(message(
            112,
            OWNER,
            false,
            &format!("<@{OURS}> agent=nobody@newton-fedora: x"),
            None,
        ));
        fake.push(message(
            113,
            STRANGER,
            false,
            &format!("<@{OURS}> agent=nobody@newton-fedora: x"),
            None,
        ));
    });

    let (event, cursor) = take(&mut subscription);
    assert_eq!(event, CommittableEvent::Checkpoint, "MSG-1 must be ignored");
    assert_eq!(cursor, format!("discord.v1;{CHANNEL}=101"));

    let (event, _) = take(&mut subscription);
    let (sender, text, thread, payload) = created(&event);
    assert_eq!(sender, OWNER.to_string());
    assert_eq!(text, "status?");
    assert_eq!(thread, format!("{CHANNEL}/threads/102"));
    assert_eq!(
        payload["dedupe_key"],
        json!(format!("discord:{CHANNEL}:102@newton-fedora"))
    );
    assert_eq!(payload["target"]["kind"], json!("bridge"));

    let (event, _) = take(&mut subscription);
    let (_, text, thread, payload) = created(&event);
    assert_eq!(text, "!@lane-a rebase onto integration");
    assert_eq!(
        thread,
        format!("{CHANNEL}/threads/102"),
        "a reply joins its root's thread"
    );
    assert_eq!(payload["target"]["agent"], json!("lane-a"));

    let (event, _) = take(&mut subscription);
    match event {
        CommittableEvent::MessageRejected(rejected) => {
            assert_eq!(rejected.sender_id().as_str(), STRANGER.to_string());
            assert_eq!(rejected.reason(), RejectionReason::SenderNotAllowed);
        }
        other => panic!("expected a rejection, got {other:?}"),
    }

    let (event, _) = take(&mut subscription);
    let (sender, text, _, payload) = created(&event);
    assert_eq!(
        sender,
        OTHER.to_string(),
        "relay posts keep the peer's stable id"
    );
    assert!(
        text.contains("```agent-teams-envelope"),
        "relay text is unchanged"
    );
    assert_eq!(payload["origin"]["kind"], json!("peer_bot"));
    assert_eq!(payload["target"], Value::Null);

    for expected in [106, 107] {
        let (event, cursor) = take(&mut subscription);
        assert_eq!(event, CommittableEvent::Checkpoint, "message {expected}");
        assert_eq!(cursor, format!("discord.v1;{CHANNEL}={expected}"));
    }
    // An owner's refused target gets feedback: another host when only this bot was addressed
    // (108), an agent this host does not have (112). A stranger's refused target is a sender
    // rejection (113): authorization comes first.
    for (expected, sender, reason) in [
        (108, OWNER, RejectionReason::TargetRefused),
        (109, 0, RejectionReason::TargetRefused),
        (110, 0, RejectionReason::TargetRefused),
        (111, 0, RejectionReason::TargetRefused),
        (112, OWNER, RejectionReason::TargetRefused),
        (113, STRANGER, RejectionReason::SenderNotAllowed),
    ] {
        let (event, cursor) = take(&mut subscription);
        assert_eq!(cursor, format!("discord.v1;{CHANNEL}={expected}"));
        if sender == 0 {
            assert_eq!(event, CommittableEvent::Checkpoint, "message {expected}");
            continue;
        }
        match event {
            CommittableEvent::MessageRejected(rejected) => {
                assert_eq!(rejected.sender_id().as_str(), sender.to_string());
                assert_eq!(rejected.reason(), reason, "message {expected}");
            }
            other => panic!("message {expected}: expected a rejection, got {other:?}"),
        }
    }
    subscription.close().expect("close");
    assert!(shared.with(|fake| fake.posts.is_empty() && fake.reactions.is_empty()));

    // Resuming from the committed cursor delivers only what is new: nothing is replayed.
    shared.with(|fake| fake.push(message(114, OWNER, false, "@newton-team: next", None)));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=113"))),
    )
    .expect("resume");
    let (event, cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "next");
    assert_eq!(cursor, format!("discord.v1;{CHANNEL}=114"));
    subscription.close().expect("close");
}

#[test]
fn nobots_checkpoints_every_verdict_but_the_peer_bots_relay_post() {
    // #3171 chat-nobots-token. A rejection carries no text, so the bridge
    // couldn't spare a tagged stranger or a refused target its reaction if
    // the plugin didn't judge the post as written.
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(100, OWNER, false, "history", None)));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);

    shared.with(|fake| {
        fake.push(message(
            101,
            OWNER,
            false,
            &format!("<@{OURS}> humans only !nobots"),
            None,
        ));
        fake.push(message(
            102,
            STRANGER,
            false,
            &format!("<@{OURS}> not for the bots !nobots"),
            None,
        ));
        fake.push(message(
            103,
            OWNER,
            false,
            &format!("<@{OURS}> agent=nobody@newton-fedora: !nobots"),
            None,
        ));
        fake.push(message(
            104,
            OTHER,
            true,
            "relay fleet@lead-host -> fleet@newton-fedora: quoting !nobots as prose\n```agent-teams-envelope\n{}\n```\n",
            None,
        ));
        fake.push(message(
            105,
            OWNER,
            false,
            &format!("<@{OURS}> this !nobotsx delivers"),
            None,
        ));
    });

    for expected in [101, 102, 103] {
        let (event, cursor) = take(&mut subscription);
        assert_eq!(event, CommittableEvent::Checkpoint, "message {expected}");
        assert_eq!(cursor, format!("discord.v1;{CHANNEL}={expected}"));
    }
    let (event, _) = take(&mut subscription);
    let (sender, text, _, payload) = created(&event);
    assert_eq!(sender, OTHER.to_string(), "the peer's mail still arrives");
    assert!(text.contains("quoting !nobots as prose"), "{text}");
    assert_eq!(payload["origin"]["kind"], json!("peer_bot"));
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).1, "this !nobotsx delivers");
    subscription.close().expect("close");
    assert!(shared.with(|fake| fake.posts.is_empty() && fake.reactions.is_empty()));
}

#[test]
fn a_backlog_over_one_page_is_delivered_in_order_with_one_list_call_per_page() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(1_000, OWNER, false, "history", None)));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    assert_eq!(
        shared.with(|fake| fake.list_calls),
        1,
        "the boundary is one call"
    );
    shared.with(|fake| {
        for n in 1..=150 {
            fake.push(message(
                1_000 + n,
                OWNER,
                false,
                &format!("<@{OURS}> item {n}"),
                None,
            ));
        }
    });
    for n in 1..=150 {
        let (event, cursor) = take(&mut subscription);
        assert_eq!(created(&event).1, format!("item {n}"));
        assert_eq!(cursor, format!("discord.v1;{CHANNEL}={}", 1_000 + n));
    }
    assert_eq!(
        shared.with(|fake| fake.list_calls),
        3,
        "one list call per page of 100, however many posts it returns"
    );
    subscription.close().expect("close");
}

#[test]
fn a_restart_mid_thread_keeps_the_reply_chain_on_its_root() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(100, OWNER, false, "history", None)));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");
    take(&mut subscription);
    shared.with(|fake| {
        fake.push(message(
            200,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
        fake.push(message(201, OURS, true, "reply from this bot", Some(200)));
    });
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).2, format!("{CHANNEL}/threads/200"));
    let (_, cursor) = take(&mut subscription);
    subscription.close().expect("close");

    // A fresh process has no root memory; the owner answers the bot's reply.
    shared.with(|fake| {
        fake.push(message(
            202,
            OWNER,
            false,
            &format!("<@{OURS}> follow-up"),
            Some(201),
        ))
    });
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some(&cursor))).expect("resume");
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).2,
        format!("{CHANNEL}/threads/200"),
        "the root is read back from Discord, not taken to be the direct parent"
    );
    subscription.close().expect("close");
}

#[test]
fn a_failed_root_lookup_is_not_remembered() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(
            300,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
        fake.push(message(301, OURS, true, "bot reply", Some(300)));
    });
    // Resume past both, as a restarted process would: no root memory.
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=301"))),
    )
    .expect("resume");
    shared.with(|fake| {
        fake.push(message(
            302,
            OWNER,
            false,
            &format!("<@{OURS}> one"),
            Some(301),
        ));
        fake.push(message(
            303,
            OWNER,
            false,
            &format!("<@{OURS}> two"),
            Some(302),
        ));
    });
    // The root lookup for 302 fails transiently (a server error reading 301).
    shared.with(|fake| fake.fail_get.push_back(RestError::from_status(502, "{}")));
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).2,
        format!("{CHANNEL}/threads/301"),
        "the best guess for this one post"
    );
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).2,
        format!("{CHANNEL}/threads/300"),
        "the failed guess was not remembered, so the next reply finds the real root"
    );
    subscription.close().expect("close");
}

#[test]
fn a_deleted_parent_is_a_settled_root_and_is_read_once() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(500, OWNER, false, "history", None)));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=500"))),
    )
    .expect("resume");
    // 501 was deleted before this process saw it; 502 replies to it, 503 to 502.
    shared.with(|fake| {
        fake.push(message(
            502,
            OWNER,
            false,
            &format!("<@{OURS}> one"),
            Some(501),
        ));
        fake.push(message(
            503,
            OWNER,
            false,
            &format!("<@{OURS}> two"),
            Some(502),
        ));
    });
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).2, format!("{CHANNEL}/threads/501"));
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).2, format!("{CHANNEL}/threads/501"));
    assert_eq!(
        shared.with(|fake| fake.calls),
        3,
        "one list call, one channel read for its guild, and one read of the deleted parent; \
         the answer is remembered and no guild means no thread listing"
    );
    subscription.close().expect("close");
}

#[test]
fn an_unparsable_message_and_a_rate_limited_baseline_do_not_end_the_subscription() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(100, OWNER, false, "history", None));
        fake.fail_next.push_back(RestError::from_status(
            429,
            r#"{"retry_after": 0.1, "global": false}"#,
        ));
    });
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");
    let (event, cursor) = take(&mut subscription);
    assert_eq!(event, CommittableEvent::Checkpoint, "the baseline retried");
    assert_eq!(cursor, format!("discord.v1;{CHANNEL}=100"));
    assert_eq!(shared.with(|fake| fake.list_calls), 2);
    shared.with(|fake| {
        let mut broken = message(101, OWNER, false, &format!("<@{OURS}> lost"), None);
        broken.kind = chat_subscription_discord::transport::UNPARSABLE_MESSAGE_TYPE;
        fake.push(broken);
        fake.push(message(102, OWNER, false, &format!("<@{OURS}> next"), None));
    });
    let (event, cursor) = take(&mut subscription);
    assert_eq!(event, CommittableEvent::Checkpoint, "skipped, not fatal");
    assert_eq!(
        cursor,
        format!("discord.v1;{CHANNEL}=101"),
        "the cursor moves past it"
    );
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).1, "next");
    subscription.close().expect("close");
}

fn outbound_config() -> OutboundConfig {
    OutboundConfig::parse(&[
        format!("--channel={CHANNEL}"),
        "--token-file=/nonexistent/.env".to_owned(),
    ])
    .expect("config")
}

fn run(shared: &Shared, request: &Value) -> Value {
    run_with(shared, request, &outbound_config())
}

fn run_with(shared: &Shared, request: &Value, config: &OutboundConfig) -> Value {
    let config = config.clone();
    let shared = shared.clone();
    let mut build = move || Ok(Box::new(shared.clone()) as Box<dyn DiscordRest>);
    let response = handle_request(request.to_string().as_bytes(), Ok(&config), &mut build);
    serde_json::from_slice(&response).expect("response is JSON")
}

#[test]
fn outbound_posts_replies_in_the_thread_and_reactions() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(102, OWNER, false, "status?", None)));
    let response = run(
        &shared,
        &json!({"version": 1, "id": "11111111-2222-3333-4444-555555555555", "action": "send",
                "channel_id": CHANNEL.to_string(),
                "thread_id": format!("{CHANNEL}/threads/102"),
                "text": format!("ACK newton-fedora/lane-a <@{OTHER}> @everyone")}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    let post = shared.with(|fake| fake.posts[0].clone());
    assert_eq!(
        post.channel,
        Snowflake::from_u64(102),
        "inside the native thread the root opened, not a reply chain in the channel"
    );
    assert_eq!(
        post.reply_to, None,
        "the root does not sit inside its own thread"
    );
    assert!(post.content.starts_with("ACK newton-fedora/lane-a"));
    assert!(chat_subscription_discord::addressing::mention_ids(&post.content).is_empty());
    assert_eq!(post.nonce.len(), 25);

    let response = run(
        &shared,
        &json!({"version": 1, "id": "r1", "action": "ensure_reaction",
                "channel_id": CHANNEL.to_string(),
                "message_id": format!("{CHANNEL}/messages/102"), "emoji": "✅"}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(shared.with(|fake| fake.reactions.len()), 1);
}

#[test]
fn outbound_refuses_without_contacting_discord() {
    let shared = Shared::default();
    let too_long = format!("tag\n```agent-teams-envelope\n{}\n```\n", "x".repeat(2100));
    for (request, code) in [
        (
            json!({"version": 1, "id": "a", "action": "send", "channel_id": CHANNEL.to_string(),
                   "thread_id": null, "text": too_long}),
            "too_long",
        ),
        (
            json!({"version": 1, "id": "b", "action": "send", "channel_id": "42",
                   "thread_id": null, "text": "hi"}),
            "channel_not_allowed",
        ),
        (
            json!({"version": 1, "id": "c", "action": "ensure_rejection",
                   "channel_id": CHANNEL.to_string(),
                   "message_id": format!("{CHANNEL}/messages/1"),
                   "sender_id": OWNER.to_string(), "emoji": "❌"}),
            "helper_misconfigured",
        ),
        (
            json!({"version": 1, "id": "c2", "action": "update", "channel_id": CHANNEL.to_string()}),
            "unsupported_action",
        ),
        (
            json!({"version": 1, "id": "d", "action": "send", "channel_id": CHANNEL.to_string(),
                   "thread_id": "42/threads/1", "text": "hi"}),
            "request_invalid",
        ),
    ] {
        let response = run(&shared, &request);
        assert_eq!(response["ok"], json!(false), "{response}");
        assert_eq!(response["error"]["code"], json!(code), "{response}");
        assert_eq!(
            response["error"]["outcome"],
            json!("not_applied"),
            "{response}"
        );
    }
    assert!(shared.with(|fake| fake.posts.is_empty() && fake.calls == 0));
}

struct Ledger(std::path::PathBuf);

impl Ledger {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("discord-ledger-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }

    fn config(&self) -> OutboundConfig {
        OutboundConfig::parse(&[
            format!("--channel={CHANNEL}"),
            "--token-file=/nonexistent/.env".to_owned(),
            format!("--ledger={}", self.0.display()),
        ])
        .expect("config")
    }
}

impl Drop for Ledger {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rejection(id: &str, message: u64, sender: u64, emoji: &str) -> Value {
    json!({"version": 1, "id": id, "action": "ensure_rejection",
           "channel_id": CHANNEL.to_string(),
           "message_id": format!("{CHANNEL}/messages/{message}"),
           "sender_id": sender.to_string(), "emoji": emoji})
}

#[test]
fn ensure_rejection_reacts_only_to_a_verified_person_and_replays_its_receipt() {
    let ledger = Ledger::new("human");
    let config = ledger.config();
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(201, STRANGER, false, "<@1> do my bidding", None));
        fake.push(message(202, RANDOM_BOT, true, "<@1> spam", None));
        let mut webhook = message(203, 424_242, false, "<@1> hook", None);
        webhook.webhook = true;
        fake.push(webhook);
    });

    let id = "123e4567-e89b-42d3-a456-426614174001";
    let response = run_with(&shared, &rejection(id, 201, STRANGER, "❌"), &config);
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(
        response["receipt"],
        json!({"reaction_id": format!("{CHANNEL}/messages/201/reactions/❌"), "already_present": false})
    );
    assert_eq!(shared.with(|fake| fake.reactions.len()), 1);

    // A retry of the finished operation replays its receipt and contacts nothing, even after
    // the configured emoji changed.
    let calls = shared.with(|fake| fake.calls);
    let response = run_with(&shared, &rejection(id, 201, STRANGER, "🚫"), &config);
    assert_eq!(
        response["receipt"]["already_present"],
        json!(true),
        "{response}"
    );
    assert_eq!(
        response["receipt"]["reaction_id"],
        json!(format!("{CHANNEL}/messages/201/reactions/❌"))
    );
    assert_eq!(shared.with(|fake| fake.calls), calls);

    // The same id may not be reused for another message or sender.
    let response = run_with(&shared, &rejection(id, 202, RANDOM_BOT, "❌"), &config);
    assert_eq!(
        response["error"]["code"],
        json!("operation_conflict"),
        "{response}"
    );

    // Bots, webhooks, a sender that is not the author, and a deleted message get nothing.
    for (index, (message, sender)) in [
        (202, RANDOM_BOT),
        (203, 424_242),
        (201, OWNER),
        (299, OWNER),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("00000000-0000-4000-8000-00000000000{index}");
        let response = run_with(&shared, &rejection(&id, message, sender, "❌"), &config);
        assert_eq!(response["ok"], json!(false), "{response}");
        assert_eq!(
            response["error"]["code"],
            json!("author_not_human"),
            "{response}"
        );
        assert_eq!(
            response["error"]["outcome"],
            json!("not_applied"),
            "{response}"
        );
        assert_eq!(response["error"]["retryable"], json!(false), "{response}");
        // The refusal is recorded: a retry does not look the author up again.
        let calls = shared.with(|fake| fake.calls);
        let again = run_with(&shared, &rejection(&id, message, sender, "❌"), &config);
        assert_eq!(again["error"]["code"], json!("author_not_human"), "{again}");
        assert_eq!(shared.with(|fake| fake.calls), calls);
    }
    assert_eq!(shared.with(|fake| fake.reactions.len()), 1);
}

#[test]
fn an_interrupted_rejection_reports_unknown_and_keeps_its_first_emoji() {
    let ledger = Ledger::new("uncertain");
    let config = ledger.config();
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(301, STRANGER, false, "hello", None)));
    let id = "123e4567-e89b-42d3-a456-426614174002";
    // The author check passes, then the reaction call fails with a server error: it may have
    // been applied.
    struct FailReaction(Shared);
    impl DiscordRest for FailReaction {
        fn list_messages(
            &mut self,
            channel: Snowflake,
            after: Option<Snowflake>,
            limit: u8,
        ) -> Result<Vec<DiscordMessage>, RestError> {
            self.0.list_messages(channel, after, limit)
        }
        fn create_message(
            &mut self,
            channel: Snowflake,
            content: &str,
            reply_to: Option<Snowflake>,
            nonce: &str,
        ) -> Result<Snowflake, RestError> {
            self.0.create_message(channel, content, reply_to, nonce)
        }
        fn add_reaction(
            &mut self,
            _channel: Snowflake,
            _message: Snowflake,
            _emoji: &str,
        ) -> Result<(), RestError> {
            Err(RestError::from_status(502, "{}"))
        }
        fn get_message(
            &mut self,
            channel: Snowflake,
            message: Snowflake,
        ) -> Result<DiscordMessage, RestError> {
            self.0.get_message(channel, message)
        }
        fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError> {
            self.0.get_channel(channel)
        }
        fn create_thread_from_message(
            &mut self,
            channel: Snowflake,
            message: Snowflake,
            name: &str,
        ) -> Result<DiscordChannel, RestError> {
            self.0.create_thread_from_message(channel, message, name)
        }
        fn list_active_threads(
            &mut self,
            guild: Snowflake,
        ) -> Result<Vec<DiscordChannel>, RestError> {
            self.0.list_active_threads(guild)
        }
    }
    let inner = shared.clone();
    let mut build = move || Ok(Box::new(FailReaction(inner.clone())) as Box<dyn DiscordRest>);
    let response = handle_request(
        rejection(id, 301, STRANGER, "❌").to_string().as_bytes(),
        Ok(&config),
        &mut build,
    );
    let response: Value = serde_json::from_slice(&response).expect("json");
    assert_eq!(response["error"]["outcome"], json!("unknown"), "{response}");

    // The message is then deleted; the retry cannot verify the author, and because the first
    // attempt may have reacted, the outcome stays unknown rather than not_applied.
    shared.with(|fake| fake.channels.clear());
    let response = run_with(&shared, &rejection(id, 301, STRANGER, "🚫"), &config);
    assert_eq!(
        response["error"]["code"],
        json!("author_not_human"),
        "{response}"
    );
    assert_eq!(response["error"]["outcome"], json!("unknown"), "{response}");

    // Restored, the retry completes with the FIRST emoji, not the newly configured one.
    shared.with(|fake| fake.push(message(301, STRANGER, false, "hello", None)));
    let response = run_with(&shared, &rejection(id, 301, STRANGER, "🚫"), &config);
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(
        shared.with(|fake| fake.reactions.clone()),
        [(
            Snowflake::from_u64(CHANNEL),
            Snowflake::from_u64(301),
            "❌".to_owned()
        )]
    );
}

#[test]
fn outbound_waits_out_a_short_rate_limit_and_reports_a_long_one() {
    let shared = Shared::default();
    let send = |id: &str| {
        json!({"version": 1, "id": id, "action": "send", "channel_id": CHANNEL.to_string(),
               "thread_id": null, "text": "hi"})
    };
    shared.with(|fake| {
        fake.fail_next.push_back(RestError::from_status(
            429,
            r#"{"message": "You are being rate limited.", "retry_after": 0.02, "global": false}"#,
        ))
    });
    let response = run(&shared, &send("short-wait"));
    assert_eq!(response["ok"], json!(true), "{response}");
    let posts = shared.with(|fake| fake.posts.clone());
    assert_eq!(posts.len(), 1, "posted once, after the wait");
    assert_eq!(
        posts[0].nonce,
        chat_subscription_discord::outbound::nonce("short-wait", 0)
    );

    shared.with(|fake| {
        fake.fail_next.push_back(RestError::from_status(
            429,
            r#"{"retry_after": 60, "global": true}"#,
        ))
    });
    let response = run(&shared, &send("long-wait"));
    assert_eq!(
        response["error"]["code"],
        json!("rate_limited"),
        "{response}"
    );
    assert_eq!(
        response["error"]["outcome"],
        json!("not_applied"),
        "{response}"
    );
    assert_eq!(response["error"]["retryable"], json!(true), "{response}");
    assert_eq!(shared.with(|fake| fake.posts.len()), 1);
}

fn ack_config() -> OutboundConfig {
    OutboundConfig::parse(&[
        format!("--channel={CHANNEL}"),
        "--token-file=/nonexistent/.env".to_owned(),
        "--ack-host=newton-fedora".to_owned(),
        format!("--ack-bot-user-id={OURS}"),
        "--ack-alias=newton-team".to_owned(),
        "--ack-bridge-agent=coordinator".to_owned(),
    ])
    .expect("config")
}

fn react(id: &str, message: u64, emoji: &str) -> Value {
    json!({"version": 1, "id": id, "action": "ensure_reaction",
           "channel_id": CHANNEL.to_string(),
           "message_id": format!("{CHANNEL}/messages/{message}"), "emoji": emoji})
}

#[test]
fn the_ack_line_follows_the_bridge_acknowledgement_and_names_host_and_agent() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(
            401,
            OWNER,
            false,
            &format!("<@{OURS}> status?"),
            None,
        ));
        fake.push(message(
            402,
            OWNER,
            false,
            &format!("<@{OURS}> agent=lane-a@newton-fedora: rebase"),
            None,
        ));
        fake.push(message(
            403,
            OWNER,
            false,
            &format!("<@{OURS}> and this"),
            Some(401),
        ));
        fake.push(message(
            404,
            OTHER,
            true,
            "```agent-teams-envelope\n{}\n```",
            None,
        ));
    });
    let config = ack_config();
    for (index, target) in [401, 402, 403, 404].into_iter().enumerate() {
        let response = run_with(
            &shared,
            &react(&format!("ack-{index}"), target, "👀"),
            &config,
        );
        assert_eq!(response["ok"], json!(true), "{response}");
    }
    // The receipt reaction is not the acknowledgement: no line.
    run_with(&shared, &react("receipt", 401, "✅"), &config);
    let posts = shared.with(|fake| fake.posts.clone());
    let lines: Vec<(&str, Option<u64>, &str)> = posts
        .iter()
        .map(|post| {
            (
                post.content.as_str(),
                post.reply_to.map(Snowflake::get),
                post.nonce.as_str(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            (
                "ACK newton-fedora/coordinator: received",
                Some(401),
                "ack401"
            ),
            ("ACK newton-fedora/lane-a: received", Some(402), "ack402"),
            ("ACK newton-fedora: received", Some(403), "ack403"),
        ],
        "one line per acknowledged owner request; none for a relay post or a receipt"
    );
    assert_eq!(shared.with(|fake| fake.reactions.len()), 5);

    // Each ACK call is bounded by the 8 s budget, and the reaction gets its own timeout back.
    let timeouts = shared.with(|fake| fake.timeouts.clone());
    assert!(!timeouts.is_empty());
    assert!(
        timeouts
            .iter()
            .all(|seconds| *seconds <= 8 || *seconds == 20),
        "an ACK call within its 8 s budget, the reaction at its own timeout: {timeouts:?}"
    );
    assert!(
        timeouts
            .windows(2)
            .any(|pair| pair[0] <= 8 && pair[1] == 20),
        "the helper's own --timeout-seconds (default 20) is restored for the reaction: {timeouts:?}"
    );
    // The bridge re-runs the acknowledgement (a lost response, long after the nonce window):
    // the reaction is already there, so no second line, and the receipt says so.
    let before = shared.with(|fake| fake.posts.len());
    let response = run_with(&shared, &react("ack-0-again", 401, "👀"), &config);
    assert_eq!(
        response["receipt"]["already_present"],
        json!(true),
        "{response}"
    );
    assert_eq!(
        shared.with(|fake| fake.posts.len()),
        before,
        "no duplicate ACK line"
    );

    // Without --ack-host no line is ever posted, and a failed line never fails the reaction.
    let before = shared.with(|fake| fake.posts.len());
    run(&shared, &react("plain", 401, "👀"));
    assert_eq!(shared.with(|fake| fake.posts.len()), before);
    // The request cannot be read back (deleted): the line is skipped, the reaction succeeds.
    let response = run_with(&shared, &react("gone", 499, "👀"), &config);
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(shared.with(|fake| fake.posts.len()), before);
}

#[test]
fn a_long_reply_with_an_ordinary_fence_is_posted_in_balanced_parts() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(7, OWNER, false, "patch?", None)));
    let code: String = (0..150).map(|n| format!("let v{n} = {n};\n")).collect();
    let text = format!("Patch:\n```rust\n{code}```\nDone.\n");
    let response = run(
        &shared,
        &json!({"version": 1, "id": "11111111-2222-3333-4444-666666666666", "action": "send",
                "channel_id": CHANNEL.to_string(), "thread_id": format!("{CHANNEL}/threads/7"),
                "text": text}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    let posts = shared.with(|fake| fake.posts.clone());
    assert!(posts.len() > 1);
    for post in &posts {
        assert!(post.content.chars().count() <= 2000);
        assert_eq!(
            post.content.matches("```").count() % 2,
            0,
            "{}",
            post.content
        );
    }
    // The thread is created once and every part posts inside it; later parts reply to
    // the first part.
    assert_eq!(shared.with(|fake| fake.call_count("create-thread")), 1);
    assert!(posts
        .iter()
        .all(|post| post.channel == Snowflake::from_u64(7)));
    assert_eq!(posts[0].reply_to, None);
    assert!(posts[1..]
        .iter()
        .all(|post| post.reply_to == Some(Snowflake::from_u64(1_000_001))));
    assert!(posts[1].content.starts_with("```rust\n"));
}

#[test]
fn the_shipped_example_configures_both_the_plugin_and_the_helper() {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/bridge-newton-fedora.json"),
    )
    .expect("example")
    .replace("<OWNER_CHANNEL_ID>", "1600000000000000001")
    .replace("<OWNER_DISCORD_USER_ID>", "111222333444555666")
    .replace("<PEER_HOST>", "peer-host")
    .replace("<TOKEN_FILE>", "/nonexistent/discord.env");
    let example: Value = serde_json::from_str(&text).expect("json");
    let backend = &example["backend_configuration"];
    let configuration = BackendConfiguration::new(
        backend["schema"].as_str().expect("schema"),
        backend["data"].as_object().cloned().expect("data"),
    )
    .expect("configuration");
    chat_subscription_discord::plugin::DiscordConfig::from_backend_configuration(&configuration)
        .expect("the plugin accepts the example");
    let arguments: Vec<String> = example["outbound_command"]["arguments"]
        .as_array()
        .expect("arguments")
        .iter()
        .map(|argument| argument.as_str().expect("string").to_owned())
        .collect();
    let helper = OutboundConfig::parse(&arguments).expect("the helper accepts the example");
    assert!(helper.ack.is_some() && helper.ledger.is_some());
    assert_eq!(helper.channels.len(), 2, "owner channel and relay channel");
}

const LISTEN: u64 = 1_545_796_158_423_826_452;
const VOICE_BOT: u64 = 1_400_000_000_000_000_001;
const WEBHOOK: u64 = 1_400_000_000_000_000_002;

fn listen_message(id: u64, author: u64, bot: bool, content: &str) -> DiscordMessage {
    let mut message = DiscordMessage::new(
        Snowflake::from_u64(id),
        Snowflake::from_u64(LISTEN),
        Snowflake::from_u64(author),
        content,
        None,
    );
    message.author_is_bot = bot;
    message
}

/// A subscription to the listen channel alone, with the owner, a voice-relay bot and a webhook
/// as allowed senders, and `extra` merged into the backend settings.
fn listen_request(extra: &Value) -> SubscribeRequest {
    let mut data = json!({
        "bot_user_id": OURS.to_string(),
        "host": "newton-fedora",
        "peer_bots": {OTHER.to_string(): "fleet@lead-host"},
        "token_file": "/nonexistent/.env",
        "poll_seconds": 2,
        "heartbeat_seconds": 5,
        "listen_channels": [LISTEN.to_string()]
    });
    for (key, value) in extra.as_object().expect("extra settings") {
        data[key] = value.clone();
    }
    SubscribeRequest::new(
        vec![ChannelId::new(LISTEN.to_string()).expect("channel")],
        [OWNER, VOICE_BOT, WEBHOOK]
            .iter()
            .map(|id| SenderId::new(id.to_string()).expect("sender"))
            .collect(),
        None,
    )
    .expect("request")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    )
}

#[test]
fn a_listen_channel_leaves_a_tagged_post_alone() {
    // #3171: nothing in a listen channel needs a mention, which is exactly
    // where a person needs a way to talk past the bots.
    let shared = Shared::default();
    shared.with(|fake| fake.push(listen_message(2_000, OWNER, false, "history")));
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &listen_request(&json!({}))).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| {
        fake.push(listen_message(2_001, OWNER, false, "humans only !nobots"));
        fake.push(listen_message(2_002, OWNER, false, "plain words"));
    });
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    assert_eq!(created(&take(&mut subscription).0).1, "plain words");
    subscription.close().expect("close");
}

#[test]
fn a_listen_channel_delivers_every_admitted_post_without_a_mention() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(listen_message(2_000, OWNER, false, "history")));
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &listen_request(&json!({}))).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| {
        // The three kinds the owner asked for: a person, a bot, and a webhook, none mentioning us.
        fake.push(listen_message(
            2_001,
            OWNER,
            false,
            "plain words, no mention",
        ));
        fake.push(listen_message(
            2_002,
            VOICE_BOT,
            true,
            "relayed from the voice bot",
        ));
        let mut hook = listen_message(2_003, WEBHOOK, true, "posted by a webhook");
        hook.webhook = true;
        fake.push(hook);
        // Never delivered: this host's own post, unaddressed chatter from senders the bridge
        // would refuse, and a peer bot outside a relay channel.
        fake.push(listen_message(2_004, OURS, true, "our own reply"));
        fake.push(listen_message(
            2_005,
            STRANGER,
            false,
            "a stranger chatting",
        ));
        fake.push(listen_message(
            2_006,
            RANDOM_BOT,
            true,
            "an unlisted bot chatting",
        ));
        fake.push(listen_message(2_007, OTHER, true, "the peer bot chatting"));
        // A stranger who addresses this bot is still visibly refused.
        fake.push(listen_message(
            2_008,
            STRANGER,
            false,
            &format!("<@{OURS}> hi"),
        ));
        // Addressing still works in a listen channel, and a reply joins its root's thread.
        let mut reply = listen_message(
            2_009,
            OWNER,
            false,
            &format!("<@{OURS}> agent=lane-a@newton-fedora: take this one"),
        );
        reply.reply_to = Some(Snowflake::from_u64(2_001));
        fake.push(reply);
    });

    let mut seen = Vec::new();
    for _ in 2_001..=2_009 {
        let (event, cursor) = take(&mut subscription);
        seen.push((event, cursor));
    }
    let expect_created = |index: usize, sender: u64, text: &str| {
        let (event, cursor) = &seen[index];
        let (got_sender, got_text, thread, payload) = created(event);
        assert_eq!(got_sender, sender.to_string(), "sender of post {index}");
        assert_eq!(got_text, text, "text of post {index}");
        assert_eq!(
            cursor,
            &format!("discord.v1;{LISTEN}={}", 2_001 + index as u64)
        );
        (thread.to_owned(), payload)
    };
    let (thread, payload) = expect_created(0, OWNER, "plain words, no mention");
    assert_eq!(thread, format!("{LISTEN}/threads/2001"));
    assert_eq!(payload["target"]["kind"], json!("bridge"));
    expect_created(1, VOICE_BOT, "relayed from the voice bot");
    expect_created(2, WEBHOOK, "posted by a webhook");
    for (index, (event, _)) in seen.iter().enumerate().take(7).skip(3) {
        assert_eq!(
            event,
            &CommittableEvent::Checkpoint,
            "post {index} is never delivered"
        );
    }
    match &seen[7].0 {
        CommittableEvent::MessageRejected(rejected) => {
            assert_eq!(rejected.sender_id().as_str(), STRANGER.to_string());
            assert_eq!(rejected.reason(), RejectionReason::SenderNotAllowed);
        }
        other => panic!("expected a rejection, got {other:?}"),
    }
    let (thread, payload) = expect_created(8, OWNER, "!@lane-a take this one");
    assert_eq!(
        thread,
        format!("{LISTEN}/threads/2001"),
        "a reply joins its root"
    );
    assert_eq!(payload["target"]["agent"], json!("lane-a"));
    subscription.close().expect("close");
}

#[test]
fn the_same_posts_outside_a_listen_channel_need_a_mention() {
    // Negative control for the test above: without `listen_channels`, unaddressed posts and
    // bot posts are checkpoints.
    let shared = Shared::default();
    shared.with(|fake| fake.push(listen_message(2_000, OWNER, false, "history")));
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &listen_request(&json!({"listen_channels": []})),
    )
    .expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| {
        fake.push(listen_message(
            2_001,
            OWNER,
            false,
            "plain words, no mention",
        ));
        // An unlisted bot is ignored even when it mentions us (an allowed one is heard: see
        // `an_allowed_bot_is_heard_outside_a_listen_channel_only_when_it_addresses_us`).
        fake.push(listen_message(
            2_002,
            RANDOM_BOT,
            true,
            &format!("<@{OURS}> from a bot"),
        ));
    });
    for _ in 0..2 {
        assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    }
    subscription.close().expect("close");
}

#[test]
fn a_listen_channel_must_be_subscribed_and_never_a_relay_channel() {
    let shared = Shared::default();
    let mut backend = make_backend(&shared);
    let unsubscribed = listen_request(&json!({"listen_channels": [CHANNEL.to_string()]}));
    assert!(ChatSubscription::open(&mut backend, &unsubscribed).is_err());
    let mut backend = make_backend(&shared);
    let overlapping = listen_request(&json!({
        "relay_channels": [{"channel": LISTEN.to_string(), "peer_senders": [OTHER.to_string()]}]
    }));
    assert!(ChatSubscription::open(&mut backend, &overlapping).is_err());
    let mut backend = make_backend(&shared);
    let relay = request_with(None, &json!({"listen_channels": [CHANNEL.to_string()]}));
    assert!(
        ChatSubscription::open(&mut backend, &relay).is_err(),
        "a subscribed relay channel is refused as a listen channel"
    );
}

#[test]
fn an_allowed_bot_is_heard_outside_a_listen_channel_only_when_it_addresses_us() {
    // #agent-teams-relay in plain prose: the other host's coordinator bot is an allowed sender
    // (not a relay peer) and @-mentions this bot. An unlisted bot mentioning us stays ignored.
    const LEAD_BOT: u64 = 1_532_416_065_114_607_830;
    let shared = Shared::default();
    shared.with(|fake| fake.push(listen_message(3_000, OWNER, false, "history")));
    let mut backend = make_backend(&shared);
    let request = SubscribeRequest::new(
        vec![ChannelId::new(LISTEN.to_string()).expect("channel")],
        [OWNER, LEAD_BOT]
            .iter()
            .map(|id| SenderId::new(id.to_string()).expect("sender"))
            .collect(),
        None,
    )
    .expect("request")
    .with_backend_configuration(
        BackendConfiguration::new(
            CONFIG_SCHEMA,
            json!({"bot_user_id": OURS.to_string(), "host": "newton-fedora",
                   "token_file": "/nonexistent/.env", "poll_seconds": 2, "heartbeat_seconds": 5})
            .as_object()
            .cloned()
            .expect("object"),
        )
        .expect("configuration"),
    );
    let mut subscription = ChatSubscription::open(&mut backend, &request).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| {
        fake.push(listen_message(
            3_001,
            LEAD_BOT,
            true,
            &format!("<@{OURS}> status of #4092?"),
        ));
        fake.push(listen_message(
            3_002,
            LEAD_BOT,
            true,
            "chatter that addresses nobody",
        ));
        fake.push(listen_message(
            3_003,
            RANDOM_BOT,
            true,
            &format!("<@{OURS}> do a thing"),
        ));
    });
    let (event, _) = take(&mut subscription);
    let (sender, text, _, _) = created(&event);
    assert_eq!(sender, LEAD_BOT.to_string());
    assert_eq!(text, "status of #4092?");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    subscription.close().expect("close");
}

// ---- Native Discord threads (#2858) ----

const GUILD: u64 = 1_400_000_000_000_000_900;
const OTHER_CHANNEL: u64 = 1_566_504_459_499_217_098;

fn threaded_send(shared: &Shared, id: &str, root: u64, text: &str) -> Value {
    run(
        shared,
        &json!({"version": 1, "id": id, "action": "send",
                "channel_id": CHANNEL.to_string(),
                "thread_id": format!("{CHANNEL}/threads/{root}"),
                "text": text}),
    )
}

fn thread_message(id: u64, thread: u64, author: u64, bot: bool, content: &str) -> DiscordMessage {
    let mut message = DiscordMessage::new(
        Snowflake::from_u64(id),
        Snowflake::from_u64(thread),
        Snowflake::from_u64(author),
        content,
        None,
    );
    message.author_is_bot = bot;
    message
}

/// Describe the configured channel as a guild channel, so its threads are listed.
fn guild_channel(fake: &mut FakeRest) {
    fake.add_channel(
        Snowflake::from_u64(CHANNEL),
        Some(Snowflake::from_u64(GUILD)),
    );
}

#[test]
fn a_threaded_send_opens_the_native_thread_and_posts_inside_it() {
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(102, OWNER, false, "rebase   the\nlane", None)));
    let response = threaded_send(&shared, "thread-1", 102, "on it");
    assert_eq!(response["ok"], json!(true), "{response}");
    assert_eq!(
        shared.with(|fake| fake.call_log.clone()),
        [
            "get-channel 102".to_owned(),
            format!("get-message {CHANNEL}/102"),
            format!("create-thread {CHANNEL}/102"),
            "create-message 102".to_owned(),
        ],
        "read the thread, read the root for its name, create it, post inside it"
    );
    let posts = shared.with(|fake| fake.posts.clone());
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].channel,
        Snowflake::from_u64(102),
        "a native thread opened from a root carries the root's id; the send lands inside it"
    );
    assert_eq!(
        shared.with(|fake| fake.channel_info[&Snowflake::from_u64(102)].name.clone()),
        Some("rebase the lane".to_owned()),
        "named from the root's text"
    );
    assert_eq!(
        response["receipt"]["message_id"],
        json!("102/messages/1000001"),
        "the receipt names the thread the post sits in"
    );

    // A second send reads the thread and posts; nothing is created again.
    let response = threaded_send(&shared, "thread-2", 102, "still on it");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 1);
        assert_eq!(
            fake.call_log[4..],
            [
                "get-channel 102".to_owned(),
                "create-message 102".to_owned()
            ]
        );
        assert_eq!(fake.posts.len(), 2);
    });
}

#[test]
fn a_thread_creation_race_reuses_the_thread_and_posts_once() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(102, OWNER, false, "rebase", None));
        fake.fail_create_thread.push_back(RestError::from_status(
            400,
            r#"{"message": "A thread has already been created for this message", "code": 160004}"#,
        ));
    });
    let response = threaded_send(&shared, "race", 102, "on it");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 1);
        assert_eq!(
            fake.call_count("get-channel 102"),
            2,
            "read again after the race"
        );
        assert_eq!(fake.posts.len(), 1, "exactly one post");
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(102));
    });
}

#[test]
fn a_permission_refusal_posts_in_the_channel_with_the_note_then_recovers() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(102, OWNER, false, "rebase", None));
        fake.fail_create_thread.push_back(RestError::from_status(
            403,
            r#"{"message": "Missing Permissions", "code": 50013}"#,
        ));
    });
    let response = threaded_send(&shared, "denied", 102, "on it");
    assert_eq!(
        response["ok"],
        json!(true),
        "no message is lost: {response}"
    );
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 1);
        assert_eq!(fake.posts.len(), 1, "exactly once, in the channel");
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(CHANNEL));
        assert_eq!(fake.posts[0].reply_to, Some(Snowflake::from_u64(102)));
        assert_eq!(
            fake.posts[0].content,
            format!(
                "{}\non it",
                chat_subscription_discord::outbound::THREAD_PERMISSION_NOTE
            ),
            "the fallback is announced in the posted text, never silent"
        );
    });
    assert_eq!(
        chat_subscription_discord::outbound::THREAD_PERMISSION_NOTE,
        "[agentctl chat bridge] WARNING: _could not open a thread here (missing permission); \
         posted in the channel_"
    );

    // The permission granted, the next threaded send opens the thread: no repair by hand.
    let response = threaded_send(&shared, "granted", 102, "now threaded");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 2);
        assert_eq!(fake.posts[1].channel, Snowflake::from_u64(102));
        assert_eq!(fake.posts[1].content, "now threaded");
    });
}

#[test]
fn a_gone_root_and_a_thread_the_bot_may_not_send_in_still_post_in_the_channel() {
    // A root deleted before its thread was opened: the reply chain this replaces posted
    // in the channel, so the threaded send must not start dropping replies.
    let shared = Shared::default();
    let response = threaded_send(&shared, "gone", 501, "still here");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 0);
        assert_eq!(fake.posts.len(), 1);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(CHANNEL));
        assert_eq!(fake.posts[0].reply_to, Some(Snowflake::from_u64(501)));
        assert!(fake.posts[0]
            .content
            .starts_with(chat_subscription_discord::outbound::THREAD_ROOT_GONE_NOTE));
    });

    // A thread somebody else opened, which the bot may not send in: nothing has landed
    // when the first part is refused, so the channel fallback duplicates nothing.
    let shared = Shared::default();
    shared.with(|fake| {
        guild_channel(fake);
        fake.push(message(102, OWNER, false, "rebase", None));
        fake.add_thread(Snowflake::from_u64(102), Snowflake::from_u64(CHANNEL));
        fake.fail_create_message.push_back(RestError::from_status(
            403,
            r#"{"message": "Missing Permissions", "code": 50013}"#,
        ));
    });
    let response = threaded_send(&shared, "cannot-send", 102, "on it");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.posts.len(), 1);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(CHANNEL));
        assert!(fake.posts[0]
            .content
            .starts_with(chat_subscription_discord::outbound::THREAD_PERMISSION_NOTE));
    });
}

#[test]
fn a_relay_receipt_lands_in_the_thread_byte_identical_and_its_note_follows_alone() {
    let receipt = "relay receipt\n```agent-teams-receipt\n{\"id\":\"r1\",\"ok\":true}\n```\n";
    let shared = Shared::default();
    shared.with(|fake| fake.push(message(105, OTHER, true, "envelope", None)));
    let response = threaded_send(&shared, "receipt", 105, receipt);
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.call_count("create-thread"), 1);
        assert_eq!(fake.posts.len(), 1);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(105));
        assert_eq!(
            fake.posts[0].content, receipt,
            "the envelope byte-identical"
        );
    });

    // Refused the thread, the envelope still posts untouched and the note follows as
    // its own post.
    let shared = Shared::default();
    shared.with(|fake| {
        fake.push(message(105, OTHER, true, "envelope", None));
        fake.fail_create_thread.push_back(RestError::from_status(
            403,
            r#"{"message": "Missing Permissions", "code": 50013}"#,
        ));
    });
    let response = threaded_send(&shared, "receipt-denied", 105, receipt);
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(fake.posts.len(), 2);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(CHANNEL));
        assert_eq!(fake.posts[0].reply_to, Some(Snowflake::from_u64(105)));
        assert_eq!(fake.posts[0].content, receipt, "untouched");
        assert_eq!(
            fake.posts[1].content,
            chat_subscription_discord::outbound::THREAD_PERMISSION_NOTE
        );
        assert_eq!(fake.posts[1].reply_to, Some(Snowflake::from_u64(1_000_001)));
    });
}

#[test]
fn the_ack_line_and_its_reaction_post_inside_the_requests_thread() {
    let shared = Shared::default();
    shared.with(|fake| {
        guild_channel(fake);
        fake.push(message(102, OWNER, false, "rebase", None));
        fake.add_thread(Snowflake::from_u64(102), Snowflake::from_u64(CHANNEL));
        fake.push(thread_message(
            300,
            102,
            OWNER,
            false,
            &format!("<@{OURS}> and then?"),
        ));
        // A thread of another channel, to be refused below.
        fake.add_channel(
            Snowflake::from_u64(OTHER_CHANNEL),
            Some(Snowflake::from_u64(GUILD)),
        );
        fake.add_thread(Snowflake::from_u64(900), Snowflake::from_u64(OTHER_CHANNEL));
        fake.push(thread_message(
            950,
            900,
            OWNER,
            false,
            &format!("<@{OURS}> x"),
        ));
    });
    let config = ack_config();
    let response = run_with(
        &shared,
        &json!({"version": 1, "id": "ack-thread", "action": "ensure_reaction",
                "channel_id": CHANNEL.to_string(),
                "message_id": "102/messages/300", "emoji": "👀"}),
        &config,
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(
            fake.reactions,
            [(
                Snowflake::from_u64(102),
                Snowflake::from_u64(300),
                "👀".to_owned()
            )],
            "the reaction is addressed to the thread, never its parent"
        );
        assert_eq!(fake.posts.len(), 1);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(102));
        assert_eq!(fake.posts[0].reply_to, Some(Snowflake::from_u64(300)));
        assert_eq!(
            fake.posts[0].content, "ACK newton-fedora: received",
            "host only, as in a reply chain: the bridge may route it to a bound agent"
        );
    });

    // A message identifier naming another channel's thread is refused before any write.
    let response = run_with(
        &shared,
        &json!({"version": 1, "id": "foreign", "action": "ensure_reaction",
                "channel_id": CHANNEL.to_string(),
                "message_id": "900/messages/950", "emoji": "👀"}),
        &config,
    );
    assert_eq!(
        response["error"]["code"],
        json!("thread_not_in_channel"),
        "{response}"
    );
    assert_eq!(shared.with(|fake| fake.reactions.len()), 1);
}

#[test]
fn a_native_thread_message_is_the_same_bridge_thread_as_its_reply_chain() {
    let shared = Shared::default();
    shared.with(|fake| {
        guild_channel(fake);
        fake.add_channel(
            Snowflake::from_u64(OTHER_CHANNEL),
            Some(Snowflake::from_u64(GUILD)),
        );
        fake.push(message(
            200,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
        fake.push(message(
            202,
            OWNER,
            false,
            &format!("<@{OURS}> chained"),
            Some(200),
        ));
        fake.add_thread(Snowflake::from_u64(200), Snowflake::from_u64(CHANNEL));
        fake.push(thread_message(
            203,
            200,
            OWNER,
            false,
            &format!("<@{OURS}> native"),
        ));
        // Relay classification and addressing are the channel's, unchanged in a thread.
        fake.push(thread_message(
            204,
            200,
            OTHER,
            true,
            "relay\n```agent-teams-envelope\n{}\n```\n",
        ));
        fake.push(thread_message(205, 200, OWNER, false, "chatter for nobody"));
        // A thread of a channel the bridge is not configured for is never read.
        fake.add_thread(Snowflake::from_u64(900), Snowflake::from_u64(OTHER_CHANNEL));
        fake.push(thread_message(
            950,
            900,
            OWNER,
            false,
            &format!("<@{OURS}> elsewhere"),
        ));
    });
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=150"))),
    )
    .expect("resume");

    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).2, format!("{CHANNEL}/threads/200"));
    let (event, _) = take(&mut subscription);
    let (_, text, chained, _) = created(&event);
    assert_eq!(text, "chained");
    let (event, _) = take(&mut subscription);
    let (_, text, native, _) = created(&event);
    assert_eq!(
        text, "native",
        "exactly one event for the native-thread message"
    );
    assert_eq!(
        native, chained,
        "the two forms yield the same thread identity"
    );
    match &event {
        CommittableEvent::MessageCreated(message) => {
            assert_eq!(message.channel_id().as_str(), CHANNEL.to_string());
            assert_eq!(
                message.message_id().as_str(),
                "200/messages/203",
                "named by the thread it sits in, where its reaction must go"
            );
            assert!(message.is_thread_reply());
        }
        other => panic!("expected message_created, got {other:?}"),
    }
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).0,
        OTHER.to_string(),
        "a relay envelope in a thread"
    );
    let (event, cursor) = take(&mut subscription);
    assert_eq!(
        event,
        CommittableEvent::Checkpoint,
        "unaddressed chatter, as in the channel"
    );
    assert_eq!(cursor, format!("discord.v1;200=205,{CHANNEL}=202"));
    shared.with(|fake| {
        assert_eq!(fake.call_count("list-active-threads"), 1, "once this poll");
        assert_eq!(fake.call_count("list-messages 200"), 1);
        assert_eq!(
            fake.call_count("list-messages 900"),
            0,
            "another channel's thread"
        );
    });

    // An unchanged thread costs no message read on the next poll.
    shared.with(|fake| fake.push(message(210, OWNER, false, &format!("<@{OURS}> next"), None)));
    let (event, cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "next");
    shared.with(|fake| {
        assert_eq!(
            fake.call_count("list-active-threads"),
            2,
            "listed each poll"
        );
        assert_eq!(
            fake.call_count("list-messages 200"),
            1,
            "but not read again"
        );
    });
    subscription.close().expect("close");

    // After a restart, only what moved past the held position arrives.
    shared.with(|fake| {
        fake.push(thread_message(
            220,
            200,
            OWNER,
            false,
            &format!("<@{OURS}> after restart"),
        ))
    });
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some(&cursor))).expect("resume");
    let (event, cursor) = take(&mut subscription);
    assert_eq!(
        created(&event).1,
        "after restart",
        "nothing held is replayed"
    );
    assert_eq!(cursor, format!("discord.v1;200=220,{CHANNEL}=210"));
    subscription.close().expect("close");
}

#[test]
fn an_archived_thread_stops_being_read_and_leaves_the_cursor() {
    let shared = Shared::default();
    shared.with(|fake| {
        guild_channel(fake);
        fake.push(message(
            200,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
        fake.add_thread(Snowflake::from_u64(200), Snowflake::from_u64(CHANNEL));
        fake.push(thread_message(
            203,
            200,
            OWNER,
            false,
            &format!("<@{OURS}> in"),
        ));
    });
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=150"))),
    )
    .expect("resume");
    take(&mut subscription);
    let (_, cursor) = take(&mut subscription);
    assert_eq!(cursor, format!("discord.v1;200=203,{CHANNEL}=200"));

    shared.with(|fake| {
        fake.archive_thread(Snowflake::from_u64(200));
        fake.push(thread_message(
            230,
            200,
            OWNER,
            false,
            &format!("<@{OURS}> unseen"),
        ));
        fake.push(message(
            240,
            OWNER,
            false,
            &format!("<@{OURS}> channel"),
            None,
        ));
    });
    let (event, cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "channel");
    assert_eq!(
        cursor,
        format!("discord.v1;{CHANNEL}=240"),
        "the archived thread's entry goes with it, bounding the durable cursor"
    );
    assert_eq!(shared.with(|fake| fake.call_count("list-messages 200")), 1);
    subscription.close().expect("close");
}

#[test]
fn active_threads_are_listed_once_per_guild_and_never_without_one() {
    // Two configured channels of one guild and one of another: two listings a poll.
    const SECOND: u64 = 1_566_504_459_499_217_099;
    const OTHER_GUILD: u64 = 1_400_000_000_000_000_901;
    let shared = Shared::default();
    shared.with(|fake| {
        guild_channel(fake);
        fake.add_channel(
            Snowflake::from_u64(SECOND),
            Some(Snowflake::from_u64(GUILD)),
        );
        fake.add_channel(
            Snowflake::from_u64(OTHER_CHANNEL),
            Some(Snowflake::from_u64(OTHER_GUILD)),
        );
        fake.push(message(
            200,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
    });
    let data = json!({
        "bot_user_id": OURS.to_string(), "host": "newton-fedora",
        "token_file": "/nonexistent/.env", "poll_seconds": 2, "heartbeat_seconds": 5
    });
    let multi = SubscribeRequest::new(
        [CHANNEL, SECOND, OTHER_CHANNEL]
            .iter()
            .map(|channel| ChannelId::new(channel.to_string()).expect("channel"))
            .collect(),
        vec![SenderId::new(OWNER.to_string()).expect("owner")],
        Some(
            ProviderCursor::new(format!(
                "discord.v1;{CHANNEL}=150,{OTHER_CHANNEL}=150,{SECOND}=150"
            ))
            .expect("cursor"),
        ),
    )
    .expect("request")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    );
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &multi).expect("open");
    let (event, _) = take(&mut subscription);
    assert_eq!(created(&event).1, "start");
    shared.with(|fake| {
        assert_eq!(fake.call_count(&format!("list-active-threads {GUILD}")), 1);
        assert_eq!(
            fake.call_count(&format!("list-active-threads {OTHER_GUILD}")),
            1
        );
        assert_eq!(
            fake.call_count("get-channel"),
            3,
            "one channel read each, at the start"
        );
    });
    subscription.close().expect("close");

    // No guild can be learned (a direct-message channel): listing is never attempted
    // and the reply chain behaves exactly as it did.
    let shared = Shared::default();
    shared.with(|fake| {
        fake.add_channel(Snowflake::from_u64(CHANNEL), None);
        fake.push(message(
            200,
            OWNER,
            false,
            &format!("<@{OURS}> start"),
            None,
        ));
        fake.push(message(
            202,
            OWNER,
            false,
            &format!("<@{OURS}> chained"),
            Some(200),
        ));
        fake.add_thread(Snowflake::from_u64(200), Snowflake::from_u64(CHANNEL));
        fake.push(thread_message(
            203,
            200,
            OWNER,
            false,
            &format!("<@{OURS}> native"),
        ));
    });
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}=150"))),
    )
    .expect("resume");
    take(&mut subscription);
    let (event, cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "chained");
    assert_eq!(created(&event).2, format!("{CHANNEL}/threads/200"));
    assert_eq!(cursor, format!("discord.v1;{CHANNEL}=202"));
    assert_eq!(
        shared.with(|fake| fake.call_count("list-active-threads")),
        0
    );
    subscription.close().expect("close");
}

#[test]
fn opening_a_bound_thread_end_to_end_on_the_fake() {
    let shared = Shared::default();
    shared.with(guild_channel);
    // The bridge core, unchanged: one root at channel level, then the binding
    // acknowledgement as the first threaded send, then the agent's reply.
    let response = run(
        &shared,
        &json!({"version": 1, "id": "root", "action": "send",
                "channel_id": CHANNEL.to_string(), "thread_id": null,
                "text": "rebase the lane"}),
    );
    assert_eq!(response["ok"], json!(true), "{response}");
    let root = Snowflake::from_u64(1_000_001);
    shared.with(|fake| {
        assert_eq!(fake.posts.len(), 1);
        assert_eq!(fake.posts[0].channel, Snowflake::from_u64(CHANNEL));
        // Discord stores the post; the fake records posts apart, so echo it in.
        fake.push(DiscordMessage::new(
            root,
            Snowflake::from_u64(CHANNEL),
            Snowflake::from_u64(OURS),
            "rebase the lane",
            None,
        ));
    });
    let response = threaded_send(&shared, "binding", root.get(), "Bound to lane-a.");
    assert_eq!(response["ok"], json!(true), "{response}");
    let response = threaded_send(&shared, "agent-reply", root.get(), "done, rebased");
    assert_eq!(response["ok"], json!(true), "{response}");
    shared.with(|fake| {
        assert_eq!(
            fake.call_count("create-thread"),
            1,
            "the acknowledgement opened it"
        );
        assert_eq!(fake.posts[1].channel, root);
        assert_eq!(fake.posts[2].channel, root, "the agent's reply inside it");
        fake.push(thread_message(
            1_000_100,
            root.get(),
            OWNER,
            false,
            &format!("<@{OURS}> thanks, one more"),
        ));
    });

    // The owner's reply inside the native thread reaches the bound thread exactly once.
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(
        &mut backend,
        &request(Some(&format!("discord.v1;{CHANNEL}={}", root.get()))),
    )
    .expect("resume");
    let (event, _) = take(&mut subscription);
    let (_, text, thread, _) = created(&event);
    assert_eq!(text, "thanks, one more");
    assert_eq!(thread, format!("{CHANNEL}/threads/{}", root.get()));
    shared.with(|fake| {
        fake.push(message(
            1_000_200,
            OWNER,
            false,
            &format!("<@{OURS}> elsewhere"),
            None,
        ))
    });
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).1,
        "elsewhere",
        "the thread reply arrived once, not twice"
    );
    subscription.close().expect("close");
}

#[test]
fn a_listen_channels_native_thread_needs_no_mention_and_fresh_history_is_not_replayed() {
    let shared = Shared::default();
    shared.with(|fake| {
        fake.add_channel(
            Snowflake::from_u64(LISTEN),
            Some(Snowflake::from_u64(GUILD)),
        );
        fake.push(listen_message(200, OWNER, false, "start"));
        fake.add_thread(Snowflake::from_u64(200), Snowflake::from_u64(LISTEN));
        fake.push(thread_message(203, 200, OWNER, false, "old thread history"));
    });
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &listen_request(&json!({}))).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| fake.push(listen_message(210, OWNER, false, "new in the channel")));
    let (event, _) = take(&mut subscription);
    assert_eq!(
        created(&event).1,
        "new in the channel",
        "a fresh channel's thread history is baselined, never replayed"
    );
    assert_eq!(shared.with(|fake| fake.call_count("list-messages 200")), 0);
    shared.with(|fake| {
        fake.push(thread_message(
            220,
            200,
            OWNER,
            false,
            "in the thread, unmentioned",
        ))
    });
    let (event, _) = take(&mut subscription);
    let (_, text, thread, _) = created(&event);
    assert_eq!(text, "in the thread, unmentioned");
    assert_eq!(thread, format!("{LISTEN}/threads/200"));
    subscription.close().expect("close");
}

#[test]
fn active_thread_cursors_scale_to_200_1000_and_5000_threads() {
    // Issue #732: 200 active threads used to exceed MAX_TOKEN_BYTES (8,192 B) and silently
    // wedge inbound chat. Verify 200, 1,000, and 5,000 active threads encode cleanly inside
    // ProviderCursor (MAX_CURSOR_BYTES = 256 KiB), deliver messages, and resume cleanly.
    for count in [200_u64, 1_000, 5_000] {
        let shared = Shared::default();
        let base_thread = 1_580_000_000_000_000_000_u64;
        shared.with(|fake| {
            fake.add_channel(
                Snowflake::from_u64(CHANNEL),
                Some(Snowflake::from_u64(GUILD)),
            );
            fake.push(message(
                base_thread - 10,
                OWNER,
                false,
                "channel baseline",
                None,
            ));
            for i in 0..count {
                let tid = base_thread + i * 2;
                let mid = tid + 1;
                fake.add_thread(Snowflake::from_u64(tid), Snowflake::from_u64(CHANNEL));
                fake.push(thread_message(mid, tid, OWNER, false, "thread seed"));
            }
        });
        let mut backend = make_backend(&shared);
        let mut subscription = ChatSubscription::open(&mut backend, &request(None)).expect("open");
        let (event, baseline_cursor) = take(&mut subscription);
        assert_eq!(event, CommittableEvent::Checkpoint);
        // Push one addressed message in the channel so the full thread cursor is emitted.
        let post_id = base_thread + count * 2 + 100;
        shared.with(|fake| {
            fake.push(message(
                post_id,
                OWNER,
                false,
                &format!("<@{OURS}> ping with {count} threads"),
                None,
            ));
        });
        let (event, cursor) = take(&mut subscription);
        assert_eq!(created(&event).1, format!("ping with {count} threads"));
        assert!(
            cursor.len() <= chat_subscription::MAX_CURSOR_BYTES,
            "cursor for {count} threads must fit MAX_CURSOR_BYTES: {} bytes",
            cursor.len()
        );
        if count >= 1_000 {
            assert!(
                cursor.len() > chat_subscription::MAX_TOKEN_BYTES,
                "cursor for {count} threads ({} B) should exceed legacy 8 KiB token bound",
                cursor.len()
            );
        }
        assert!(baseline_cursor.starts_with("discord.v1;"));
        subscription.close().expect("close");

        // Restart from the committed large cursor and verify a follow-up still arrives.
        let mut backend2 = make_backend(&shared);
        let mut resumed =
            ChatSubscription::open(&mut backend2, &request(Some(&cursor))).expect("resume");
        let followup_id = post_id + 1;
        shared.with(|fake| {
            fake.push(message(
                followup_id,
                OWNER,
                false,
                &format!("<@{OURS}> resumed with {count} threads"),
                None,
            ));
        });
        let (event, cursor2) = take(&mut resumed);
        assert_eq!(created(&event).1, format!("resumed with {count} threads"));
        assert!(cursor2.contains(&format!("{CHANNEL}={followup_id}")));
        resumed.close().expect("close resumed");
    }
}

#[test]
fn idle_threads_beyond_auto_archive_are_pruned_and_later_messages_still_arrive() {
    // Issue #732: threads idle beyond their auto_archive_duration are omitted from the durable
    // cursor (including when restarting with an old cursor that still held them), while a new
    // message arriving in such a thread later is still delivered without replaying old history.
    let now_ms: u64 = 1_767_000_000_000;
    let hour_ms: u64 = 60 * 60 * 1_000;
    let sf =
        |ts_ms: u64, inc: u64| Snowflake::from_u64(Snowflake::from_timestamp_ms(ts_ms).get() | inc);

    let channel_base = sf(now_ms - 2 * hour_ms, 1);
    let idle_thread = sf(now_ms - 72 * hour_ms, 10);
    let idle_old_msg = sf(now_ms - 48 * hour_ms, 11);
    let fresh_thread = sf(now_ms - 2 * hour_ms, 20);
    let fresh_msg = sf(now_ms - hour_ms, 21);

    let shared = Shared::default();
    shared.with(|fake| {
        fake.add_channel(
            Snowflake::from_u64(CHANNEL),
            Some(Snowflake::from_u64(GUILD)),
        );
        fake.push(message(
            channel_base.get(),
            OWNER,
            false,
            "channel base",
            None,
        ));
        // 24h auto-archive (1440 min): idle_thread last active 48h ago -> beyond auto-archive.
        fake.add_thread_with_auto_archive(idle_thread, Snowflake::from_u64(CHANNEL), Some(1_440));
        fake.push(thread_message(
            idle_old_msg.get(),
            idle_thread.get(),
            OWNER,
            false,
            &format!("<@{OURS}> ancient message"),
        ));
        // 24h auto-archive: fresh_thread last active 1h ago -> stays in cursor.
        fake.add_thread_with_auto_archive(fresh_thread, Snowflake::from_u64(CHANNEL), Some(1_440));
        fake.push(thread_message(
            fresh_msg.get(),
            fresh_thread.get(),
            OWNER,
            false,
            &format!("<@{OURS}> recent thread message"),
        ));
    });

    // Restart with an old cursor that still carries the stale idle thread entry.
    let old_cursor = format!(
        "discord.v1;{CHANNEL}={channel_base},{idle_thread}={idle_old_msg},{fresh_thread}={fresh_msg}"
    );
    let mut backend = make_backend(&shared).with_clock(Arc::new(move || now_ms));
    let mut subscription =
        ChatSubscription::open(&mut backend, &request(Some(&old_cursor))).expect("resume old");

    // Trigger a poll by posting a channel message; the emitted cursor must drop idle_thread
    // while keeping CHANNEL and fresh_thread.
    let ch_post = sf(now_ms - 5 * 60 * 1_000, 30);
    shared.with(|fake| {
        fake.push(message(
            ch_post.get(),
            OWNER,
            false,
            &format!("<@{OURS}> after restart"),
            None,
        ));
    });
    let (event, pruned_cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "after restart");
    assert!(
        !pruned_cursor.contains(&format!("{idle_thread}=")),
        "idle thread beyond auto-archive must be pruned from cursor: {pruned_cursor}"
    );
    assert!(
        pruned_cursor.contains(&format!("{fresh_thread}=")),
        "fresh thread within auto-archive must stay in cursor: {pruned_cursor}"
    );

    // Later, a new message arrives in the previously pruned idle_thread: it MUST be delivered
    // (without replaying idle_old_msg) and re-enter the cursor.
    let later_msg = sf(now_ms, 40);
    shared.with(|fake| {
        fake.push(thread_message(
            later_msg.get(),
            idle_thread.get(),
            OWNER,
            false,
            &format!("<@{OURS}> woke up idle thread"),
        ));
    });
    let (event, woken_cursor) = take(&mut subscription);
    assert_eq!(created(&event).1, "woke up idle thread");
    assert!(
        woken_cursor.contains(&format!("{idle_thread}={later_msg}")),
        "woken thread must re-enter cursor at its new message: {woken_cursor}"
    );
    subscription.close().expect("close");
}

#[test]
fn only_a_system_envelope_in_a_thread_is_delivered() {
    // #3454: the bot may be this bridge's own, so addressing can't
    // judge it. Its root and its chatter become checkpoints, while a
    // thread post carrying the schema travels verbatim for the
    // bridge to validate.
    let shared = Shared::default();
    let envelope = "vibe-talk asks\n```vibe-talk-definition-request\n{\"schema\":\"vibe-talk-definition-request/v1\"}\n```";
    let data = json!({
        "bot_user_id": OURS.to_string(), "host": "newton-fedora",
        "token_file": "/nonexistent/.env", "poll_seconds": 2, "heartbeat_seconds": 5
    });
    let request = SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL.to_string()).expect("channel")],
        vec![SenderId::new(OWNER.to_string()).expect("owner")],
        None,
    )
    .expect("request")
    .with_system_senders(vec![chat_subscription::SystemSender::new(
        ChannelId::new(CHANNEL.to_string()).expect("channel"),
        SenderId::new(OURS.to_string()).expect("bot"),
    )])
    .expect("system")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    );
    let mut backend = make_backend(&shared);
    let mut subscription = ChatSubscription::open(&mut backend, &request).expect("open");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    shared.with(|fake| {
        fake.push(message(
            100,
            OURS,
            true,
            "Glossary definitions — week",
            None,
        ));
        fake.push(message(101, OURS, true, envelope, Some(100)));
        fake.push(message(102, OURS, true, "daily summary", Some(100)));
        fake.push(message(103, RANDOM_BOT, true, envelope, Some(100)));
    });
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    let (event, _) = take(&mut subscription);
    let (sender, text, _thread, payload) = created(&event);
    assert_eq!(sender, OURS.to_string());
    assert_eq!(text, envelope);
    assert_eq!(payload["origin"]["kind"], "system");
    assert_eq!(take(&mut subscription).0, CommittableEvent::Checkpoint);
    assert_eq!(
        take(&mut subscription).0,
        CommittableEvent::Checkpoint,
        "another bot carrying the schema gains nothing"
    );
}

/// Records what `publish_one` hands the transport for the Discord
/// loop's answer.
#[derive(Default)]
struct LoopReplyTransport {
    submissions: Vec<(String, String, String)>,
}

impl agentctl::chat_runtime::ReplyTransport for LoopReplyTransport {
    fn send(
        &mut self,
        submission: agentctl::chat_runtime::ReplySubmission<'_>,
    ) -> Result<String, agentctl::chat_runtime::OutboundFailure> {
        agentctl::chat_runtime::validate_reply_submission(&submission)?;
        self.submissions.push((
            submission.channel_id.to_owned(),
            submission.thread_id.to_owned(),
            submission.body.to_owned(),
        ));
        Ok(format!(
            "{}/messages/{}",
            submission.channel_id,
            1_900_000_000_000_000_000_u64 + self.submissions.len() as u64
        ))
    }
}

#[test]
fn dailys_recorded_discord_envelope_reaches_bridge_admission_and_back() {
    // #3455: the stub above proves classification in isolation, and
    // this one gives the plugin a post a real Daily pass made
    // (`producer-transcript.json`, tight cap and backlog included),
    // inside the native thread Daily opened. The delivered batch
    // then goes through `consume_one` into a real bridge, the way
    // the service runs it. Admission used to hand-build its own
    // Discord messages here, which meant the plugin's translation —
    // physical thread channel in the message id, parent channel
    // owning the thread — was never judged by the place check that
    // refusing it would fail. The answer takes the trip back out
    // through `publish_one`, so Discord has one too.
    use agentctl::chat_runtime::{consume_one, BridgeState, ConsumedItem};
    let transcript: Value = serde_json::from_str(include_str!(
        "../../agentctl/tests/fixtures/definition-request/producer-transcript.json"
    ))
    .expect("transcript");
    let case = transcript["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "discord-tight-cap")
        .expect("discord case")
        .clone();
    let posts: Vec<Value> = case["runs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|run| run["posts"].as_array().unwrap().iter().cloned())
        .collect();
    let snowflake = |value: &Value| value.as_str().unwrap().parse::<u64>().unwrap();
    let channel = snowflake(&case["channel_id"]);
    let bot = snowflake(&case["sender_id"]);
    let root_post = &posts[0];
    let envelope_post = posts
        .iter()
        .find(|post| post["kind"] == "envelope")
        .unwrap();

    let shared = Shared::default();
    shared.with(|fake| {
        fake.add_channel(
            Snowflake::from_u64(channel),
            Some(Snowflake::from_u64(GUILD)),
        );
        // History before the subscription, so the channel baselines
        // at a real position: a thread opened in a channel with no
        // held position starts at its newest message instead.
        fake.push(DiscordMessage::new(
            Snowflake::from_u64(snowflake(&root_post["provider_message_id"]) - 1_000_000),
            Snowflake::from_u64(channel),
            Snowflake::from_u64(OWNER),
            "earlier",
            None,
        ));
    });
    // A real bridge, configured from the case: the tight budget of 2
    // is this case's point, unlike the Slack default case.
    // Cargo's own target directory, so the test doesn't rest on a
    // gate pointing TMPDIR somewhere sensible.
    let directory = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("discord-definition-loop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let root = directory.join("bridge");
    let configuration = serde_json::from_value(json!({
        "subscription_plugin": "discord",
        "channel_ids": [channel.to_string()],
        "allowed_senders": [OWNER.to_string()],
        "agent_name": "coordinator",
        "agent_label": "codex coordinator",
        "outbound_enabled": true,
        "discord_guild_id": GUILD.to_string(),
        "ack_reaction": null,
        "receipt_reaction": null,
        "system_senders": [{
            "channel": channel.to_string(),
            "sender": bot.to_string(),
            "daily_request_cap": case["envelope_budget"],
        }],
        "backend_configuration": {"schema": CONFIG_SCHEMA, "data": {
            "bot_user_id": OURS.to_string(), "host": "newton-fedora",
            "token_file": "/nonexistent/.env", "poll_seconds": 2, "heartbeat_seconds": 5
        }},
    }))
    .expect("bridge configuration");
    let state = BridgeState::initialize(&root, configuration).expect("bridge");
    let mut backend = make_backend(&shared);
    let mut subscription =
        ChatSubscription::open(&mut backend, &state.subscribe_request().unwrap()).expect("open");
    let consume = |subscription: &mut ChatSubscription| match consume_one(subscription, &state)
        .expect("the bridge admits the batch")
    {
        ConsumedItem::Batch(admission) => admission,
        other => panic!("expected a batch, got {other:?}"),
    };
    assert!(consume(&mut subscription).new_request_keys.is_empty());
    let root_id = snowflake(&root_post["provider_message_id"]);
    shared.with(|fake| {
        let mut weekly = DiscordMessage::new(
            Snowflake::from_u64(root_id),
            Snowflake::from_u64(channel),
            Snowflake::from_u64(bot),
            root_post["text"].as_str().unwrap(),
            None,
        );
        weekly.author_is_bot = true;
        fake.push(weekly);
    });
    assert!(
        consume(&mut subscription).new_request_keys.is_empty(),
        "the weekly root earns nothing"
    );
    // Daily opens the thread after the root, in a later poll than
    // the one that baselined the channel's threads.
    shared.with(|fake| {
        fake.add_thread(Snowflake::from_u64(root_id), Snowflake::from_u64(channel));
        fake.push(thread_message(
            snowflake(&envelope_post["provider_message_id"]),
            snowflake(&envelope_post["provider_thread_id"]),
            bot,
            true,
            envelope_post["text"].as_str().unwrap(),
        ));
    });
    let admission = consume(&mut subscription);
    subscription.close().expect("close");
    assert!(
        admission.system_refusals.is_empty(),
        "the bridge refused the plugin's own delivery: {admission:?}"
    );
    assert_eq!(admission.new_request_keys.len(), 1, "{admission:?}");
    let key = &admission.new_request_keys[0];
    let record: Value = serde_json::from_slice(
        &std::fs::read(root.join("requests").join(format!("{key}.json"))).unwrap(),
    )
    .unwrap();
    let envelope = agentctl::chat_runtime::definition_request::parse_post(
        envelope_post["text"].as_str().unwrap(),
    )
    .expect("Daily's envelope");
    assert_eq!(
        record["message"]["text"], envelope_post["text"],
        "verbatim into admission"
    );
    assert_eq!(record["message"]["sender_id"], bot.to_string());
    assert_eq!(record["message"]["channel_id"], channel.to_string());
    assert_eq!(record["message"]["message_id"], envelope_post["message_id"]);
    assert_eq!(record["message"]["thread_id"], envelope_post["thread_id"]);
    assert_eq!(record["message"]["thread_reply"], json!(true));
    assert_eq!(
        record["message"]["provider_payload"]["data"]["origin"]["kind"],
        "system"
    );
    assert_eq!(
        serde_json::to_value(&envelope).unwrap(),
        record["definition_request"],
        "the sealed envelope whole"
    );

    // The answer trip: plain JSON naming the real correlation id,
    // out through the bridge's own send path into the same thread.
    // Discord stores text byte-exact, so the escaping costs nothing
    // here and extraction needs no provider branch.
    let term = &envelope.terms[0];
    let identifier = format!("{}_1", record["reply_nonce"].as_str().unwrap());
    let reply = format!(
        "{} is the thing the lane waits on.\n\n```vibe-talk-definition-response\n{}\n```",
        term.term,
        json!({
            "schema": agentctl::chat_runtime::definition_request::RESPONSE_SCHEMA,
            "correlation_id": term.correlation_id,
            "term": term.term,
            "verdict": "defined",
            "definition": "The thing the lane waits on.",
            "definition_site": {
                "kind": "link",
                "href": "https://example.test/moonbase.rs#L12",
                "label": "moonbase.rs",
            },
            "dependencies": [],
            "scope": {"channel_id": channel.to_string()},
            "date": "2026-09-21",
        })
    );
    state
        .submit_reply_authored(
            key,
            &identifier,
            &reply,
            &agentctl::chat_runtime::PostContext::unknown(),
        )
        .expect("answer stored");
    let mut transport = LoopReplyTransport::default();
    assert!(state
        .publish_one(key, &mut transport)
        .expect("publish")
        .is_some());
    assert_eq!(transport.submissions.len(), 1);
    let (sent_channel, sent_thread, body) = &transport.submissions[0];
    assert_eq!(sent_channel, &channel.to_string());
    assert_eq!(sent_thread, envelope_post["thread_id"].as_str().unwrap());
    let fence = body.split("```").nth(1).expect("a fence");
    for bare in ["https://", "moonbase.rs", "2026-09-21"] {
        assert!(!fence.contains(bare), "{bare:?} stands bare in {fence}");
    }
    let answer: Value = serde_json::from_str(
        fence
            .trim()
            .strip_prefix("vibe-talk-definition-response")
            .expect("label")
            .trim(),
    )
    .expect("the fence reads back");
    assert_eq!(answer["correlation_id"], term.correlation_id);
    let _ = std::fs::remove_dir_all(&directory);
}
