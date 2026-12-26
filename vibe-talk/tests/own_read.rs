//! `#549 own-read-stored` (after `#536 mark-own-messages-read`): with "Mark my own messages as read"
//! on, the owner's own messages START read, in the one stored read bit, and from then on are toggled
//! like anyone's.
//!
//! The owner, 2026-10-26: "I think it was simpler to just do what the setting says which is to mark
//! them as read IE record the state that they are read and then I can toggle one individually ...
//! it's just a question of whether the state starts as read or starts as unread when the message is
//! ingested". Checked against the bridge-shaped fake the Google Chat instance reads through (the owner
//! named by `owner_user_id`) and against a loopback Slack fake shaped as the Slack instance is (the
//! owner named only by `[owner] user_ids`, the coding agents by `coding_agent_user_ids`), through the
//! HTTP routes a page reads, and through the live hub a pushed message arrives by.

use crate::slack_fake;

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use slack_fake::{plain, thread, ts, Fake, FakeState, TOKEN};
use tower::ServiceExt as _;
use vibe_talk::chat::{ChatClient as _, SelfAuthor};
use vibe_talk::model::{ChannelId, MessageId};
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::store::fake::FakeStore;
use vibe_talk::store::StateStore as _;
use vibe_talk::testing::{self, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};

/// The fake bridge's first author: the owner, by the configuration's `owner_user_id`.
const GCHAT_OWNER: &str = "2000000000000000001";

/// One request through the whole router, answering the status and the JSON body.
async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            request = request.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request.body(body).expect("request"))
        .await
        .expect("router responds");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A read that must succeed.
async fn get(state: &AppState, uri: &str, token: &str) -> Value {
    let (status, body) = call(state, "GET", uri, token, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// Set synced settings as a page does.
async fn set(state: &AppState, entries: &[(&str, &str)]) {
    let set: Vec<Value> = entries
        .iter()
        .map(|(key, value)| json!({"key": key, "value": value, "updated_ms": 0}))
        .collect();
    let (status, body) = call(
        state,
        "PUT",
        "/api/v1/client-settings",
        WRITE_TOKEN,
        Some(json!({"set": set, "seed": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The ids still wanting attention: the channel read's messages minus its dismissed marks.
/// (The filtered to-do listing itself went in #1473 remove-server-todo-endpoint; what it
/// filtered on is exactly what the page read reports.)
async fn todo(state: &AppState, channel: &str, token: &str) -> BTreeSet<String> {
    let body = get(
        state,
        &format!("/api/v1/channels/{channel}/messages"),
        token,
    )
    .await;
    let dismissed: BTreeSet<String> = body["dismissed"]
        .as_array()
        .map(|marks| {
            marks
                .iter()
                .filter_map(|mark| mark.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("no messages in {body}"))
        .iter()
        .map(|message| message["id"].as_str().expect("id").to_owned())
        .filter(|id| !dismissed.contains(id))
        .collect()
}

fn set_of<'a>(list: impl IntoIterator<Item = &'a MessageId>) -> BTreeSet<String> {
    list.into_iter().map(|id| id.0.clone()).collect()
}

async fn held(store: &FakeStore, channel: &str) -> BTreeSet<String> {
    store
        .dismissals(&ChannelId(channel.to_owned()))
        .await
        .expect("dismissals")
        .into_iter()
        .map(|id| id.0)
        .collect()
}

// --- the Google Chat instance's shape: a bridge, and the owner's `owner_user_id` ---------------

struct Bridge {
    state: AppState,
    store: Arc<FakeStore>,
    discord: Arc<vibe_talk::discord::fake::FakeDiscord>,
    owner: Vec<MessageId>,
    agent: Vec<MessageId>,
}

/// Two messages of the owner's and two of the coding agent's, taking turns.
fn bridge() -> Bridge {
    let text = testing::config_toml().replace(
        "[discord]\n",
        &format!("[discord]\nowner_user_id = \"{GCHAT_OWNER}\"\n"),
    );
    let (state, discord, store) = testing::state_with_store_from_toml(&text);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let mut owner = Vec::new();
    let mut agent = Vec::new();
    for n in 0..2 {
        owner.push(discord.seed(&channel, "ada", &format!("question {n}")));
        agent.push(discord.seed(&channel, "codex-bot", &format!("answer {n}")));
    }
    Bridge {
        state,
        store,
        discord,
        owner,
        agent,
    }
}

/// The channel's messages a window read says are Done, as the page is told.
async fn window_done(state: &AppState, channel: &str, token: &str) -> BTreeSet<String> {
    let body = get(
        state,
        &format!("/api/v1/channels/{channel}/messages"),
        token,
    )
    .await;
    body["dismissed"]
        .as_array()
        .unwrap_or_else(|| panic!("no dismissed in {body}"))
        .iter()
        .map(|id| id.as_str().expect("id").to_owned())
        .collect()
}

/// Put messages back, as the page's Unarchive and Undo do.
async fn put_back(state: &AppState, channel: &str, ids: &[&MessageId]) {
    let messages: Vec<&str> = ids.iter().map(|id| id.0.as_str()).collect();
    let (status, body) = call(
        state,
        "POST",
        &format!("/api/v1/channels/{channel}/restore"),
        WRITE_TOKEN,
        Some(json!({ "messages": messages })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The same server, restarted: the store and the chat service are what they were, and everything
/// held in memory — the settings read, the live hub's memory of what it published and what this
/// server posted — is gone.
fn restarted(state: &AppState) -> AppState {
    let mut fresh = state.clone();
    fresh.own_read = Arc::new(vibe_talk::own_read::OwnRead::default());
    fresh.live = Arc::new(vibe_talk::live::LiveHub::new());
    fresh
}

#[tokio::test]
async fn a_read_that_first_meets_his_messages_records_them_done() {
    let b = bridge();
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.agent)
    );
    // Recorded, as Done is: the one read bit, not a judgement made again on every read.
    assert_eq!(held(&b.store, WRITE_CHANNEL).await, set_of(&b.owner));
    // And every surface reads that bit: a window read tells the page so.
    assert_eq!(
        window_done(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.owner)
    );
}

#[tokio::test]
async fn a_read_scope_read_answers_the_same_and_writes_nothing() {
    let b = bridge();
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, READ_TOKEN).await,
        set_of(&b.agent)
    );
    assert_eq!(
        window_done(&b.state, WRITE_CHANNEL, READ_TOKEN).await,
        set_of(&b.owner)
    );
    assert!(
        held(&b.store, WRITE_CHANNEL).await.is_empty(),
        "a read-scope read wrote a mark"
    );
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    assert!(b
        .store
        .own_decided(&channel, &b.owner)
        .await
        .expect("decided")
        .is_empty());
}

#[tokio::test]
async fn one_of_his_put_back_stays_unread_across_rereads_a_restart_and_a_re_ingest() {
    let b = bridge();
    todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await;
    // He puts one of his back, as Unarchive does: an ordinary read bit, toggled.
    put_back(&b.state, WRITE_CHANNEL, &[&b.owner[0]]).await;
    let waiting: BTreeSet<String> = set_of(b.agent.iter().chain([&b.owner[0]]));
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await, waiting);
    // Read again, for the page and the to-do list: nothing marks it again.
    window_done(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await;
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await, waiting);
    // Restarted: the decision is in the store, not in memory.
    let after = restarted(&b.state);
    assert_eq!(todo(&after, WRITE_CHANNEL, WRITE_TOKEN).await, waiting);
    // And the live hub, which has forgotten what it published, publishes it again — the poller's
    // first walk after a restart, or an adapter re-delivering it: still not marked again.
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let copy = b.discord.message(&b.owner[0]).expect("held");
    after.live.publish(&channel, copy.clone());
    assert!(after.live.publish_ingested(
        "redelivered".to_owned(),
        vibe_talk::live::LiveKind::Create,
        false,
        &channel,
        copy,
    ));
    vibe_talk::own_read::decide_waiting(&after).await;
    assert_eq!(todo(&after, WRITE_CHANNEL, WRITE_TOKEN).await, waiting);
    assert!(!held(&b.store, WRITE_CHANNEL).await.contains(&b.owner[0].0));
}

#[tokio::test]
async fn a_message_of_his_the_live_hub_publishes_is_done_before_any_read() {
    let b = bridge();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let pushed = b.discord.seed(&channel, "ada", "typed in the chat app");
    let message = b.discord.message(&pushed).expect("held");
    b.state.live.publish(&channel, message);
    vibe_talk::own_read::decide_waiting(&b.state).await;
    assert_eq!(
        held(&b.store, WRITE_CHANNEL).await,
        set_of([&pushed]),
        "the push did not record his message read"
    );
    // The agent's, pushed the same way, waits.
    let answer = b.discord.seed(&channel, "codex-bot", "an answer");
    b.state
        .live
        .publish(&channel, b.discord.message(&answer).expect("held"));
    vibe_talk::own_read::decide_waiting(&b.state).await;
    assert!(!held(&b.store, WRITE_CHANNEL).await.contains(&answer.0));
}

#[tokio::test]
async fn a_hub_sighting_that_cannot_be_decided_yet_is_decided_at_the_next_sight() {
    // `#1881`: the hub notes a first sight once. When the settings read failed at that moment
    // the sighting used to be dropped with the failed decision, and his message stayed unread
    // until a write-scope read happened to meet it again — after a restart, the settings
    // round-trip the owner had to make. Kept, it is decided by the next decide pass alone.
    let b = bridge();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let pushed = b.discord.seed(&channel, "ada", "typed in the chat app");
    b.state
        .live
        .publish(&channel, b.discord.message(&pushed).expect("held"));
    b.store.fail_next("the store is busy");
    vibe_talk::own_read::decide_waiting(&b.state).await;
    assert!(
        !held(&b.store, WRITE_CHANNEL).await.contains(&pushed.0),
        "a decision was recorded from a failed settings read"
    );
    vibe_talk::own_read::decide_waiting(&b.state).await;
    assert!(
        held(&b.store, WRITE_CHANNEL).await.contains(&pushed.0),
        "the kept sighting was not decided at the next sight: {:?}",
        held(&b.store, WRITE_CHANNEL).await
    );
}

#[tokio::test]
async fn the_setting_decides_only_messages_first_seen_after_it_changes() {
    let b = bridge();
    // Seen while on: his start read.
    todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await;
    set(&b.state, &[("vibe-talk.voice.mark-own-read", "0")]).await;
    // Turned off, they stay read: the setting is where a message starts, not a rule over it.
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.agent)
    );
    // One first seen while off starts unread...
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let later = b.discord.seed(&channel, "ada", "said while it was off");
    assert!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN)
        .await
        .contains(&later.0));
    // ...and turning it on again does not reach back to it.
    set(&b.state, &[("vibe-talk.voice.mark-own-read", "1")]).await;
    assert!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN)
        .await
        .contains(&later.0));
}

#[tokio::test]
async fn apply_to_existing_marks_his_undone_messages_once_and_the_undo_puts_back_that_set() {
    let b = bridge();
    set(&b.state, &[("vibe-talk.voice.mark-own-read", "0")]).await;
    let everything: BTreeSet<String> = set_of(b.owner.iter().chain(&b.agent));
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await, everything);
    let (status, body) = call(
        &b.state,
        "POST",
        "/api/v1/own-read/apply",
        WRITE_TOKEN,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], json!(2), "{body}");
    let changes = body["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 1, "{body}");
    assert_eq!(changes[0]["channel"]["id"], json!(WRITE_CHANNEL), "{body}");
    let marked: Vec<String> = changes[0]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|id| id.as_str().expect("id").to_owned())
        .collect();
    assert_eq!(
        marked,
        b.owner.iter().map(|id| id.0.clone()).collect::<Vec<_>>()
    );
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.agent)
    );
    // Nothing left to apply.
    let (_, again) = call(
        &b.state,
        "POST",
        "/api/v1/own-read/apply",
        WRITE_TOKEN,
        None,
    )
    .await;
    assert_eq!(again["count"], json!(0), "{again}");
    // The undo puts back exactly what it marked.
    put_back(&b.state, WRITE_CHANNEL, &b.owner.iter().collect::<Vec<_>>()).await;
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await, everything);
    // A read-scope caller cannot apply it.
    let (status, _) = call(&b.state, "POST", "/api/v1/own-read/apply", READ_TOKEN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn who_is_who_decides_whose_messages_are_his() {
    let b = bridge();
    let agent_id = b
        .discord
        .message(&b.agent[0])
        .expect("the agent's message is held")
        .author_id
        .0;
    // The reader called the configured owner a person and the agent's account himself: the choice
    // he made in Settings stands over the configuration, as it does on the page.
    let choice = json!({ GCHAT_OWNER: "human", agent_id: "me" }).to_string();
    set(&b.state, &[("vibe-talk.voice.identities", &choice)]).await;
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.owner)
    );
}

#[tokio::test]
async fn a_message_this_server_posted_is_his() {
    let b = bridge();
    // An account nobody configured, posting through this server: the owner's dictation.
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let dictated = b.discord.seed(&channel, "vibe-talk", "sent from the page");
    assert!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN)
        .await
        .contains(&dictated.0));
    b.state.live.note_self_posted(&dictated, None);
    assert!(!todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN)
        .await
        .contains(&dictated.0));
}

#[tokio::test]
async fn done_through_here_clears_what_was_waiting_his_put_back_included() {
    let b = bridge();
    todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await;
    put_back(&b.state, WRITE_CHANNEL, &[&b.owner[1]]).await;
    let (status, body) = call(
        &b.state,
        "POST",
        &format!("/api/v1/channels/{WRITE_CHANNEL}/dismiss"),
        WRITE_TOKEN,
        Some(json!({"through": b.agent[1].0})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // What it cleared is what was waiting: the agent's, and the one of his he put back. The other of
    // his started read, and is not in the set an undo would put back.
    let cleared: BTreeSet<String> = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|id| id.as_str().expect("id").to_owned())
        .collect();
    assert_eq!(
        cleared,
        set_of(b.agent.iter().chain([&b.owner[1]])),
        "{body}"
    );
    assert_eq!(
        held(&b.store, WRITE_CHANNEL).await,
        set_of(b.owner.iter().chain(&b.agent))
    );
}

#[tokio::test]
async fn the_page_is_told_every_configured_account_of_his() {
    let b = bridge();
    let config = get(&b.state, "/api/v1/client-config", READ_TOKEN).await;
    assert_eq!(config["owner_author_ids"], json!([GCHAT_OWNER]), "{config}");
}

#[tokio::test]
async fn a_purge_forgets_the_choice_with_the_settings() {
    let b = bridge();
    set(&b.state, &[("vibe-talk.voice.mark-own-read", "0")]).await;
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await.len(), 4);
    let (status, body) = call(&b.state, "DELETE", "/api/v1/storage", WRITE_TOKEN, None).await;
    assert!(status.is_success(), "{status}: {body}");
    // The setting went with the purge, so the shipped default stands again: on. And so did the
    // record of which of his messages were decided, so each is first seen again.
    assert_eq!(
        todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of(&b.agent)
    );
}

// --- the Slack instance's shape: `[owner] user_ids`, and the agents' shared Slack app ----------

const CH: &str = "C0000MAIN1";
const OWNER: &str = "UOWNER777";
const APP: &str = "UAPP00001";

/// The owner asks in the channel, the agents' app answers in a thread, and he answers back there.
async fn slack() -> (Fake, AppState, Arc<FakeStore>, Stamps) {
    let mut state = FakeState::default();
    let stamps = Stamps {
        question: ts(10, 0),
        answer: ts(11, 0),
        follow_up: ts(12, 0),
        heads_up: ts(20, 0),
        self_post: ts(30, 0),
    };
    let mut list = vec![
        plain(&stamps.question, OWNER, "Why is the gate red?"),
        plain(&stamps.heads_up, APP, "Heads-up: the host is loaded."),
        // The account this server posts as, which the configuration names as a coding agent too.
        plain(&stamps.self_post, slack_fake::SELF_USER, "[agent] status"),
    ];
    thread(
        &mut state,
        CH,
        &mut list[0],
        &[(stamps.answer.clone(), "A flaky step.".to_owned())],
    );
    state.history.insert(CH.to_owned(), list);
    slack_fake::add_reply_message(
        &mut state,
        CH,
        &stamps.question,
        plain(&stamps.follow_up, OWNER, "Rerun it alone."),
    );
    let fake = Fake::start(state, 20).await;
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "slack"
kind = "slack"
api_base = "{base}"
token = "{TOKEN}"
coding_agent_user_ids = ["{APP}", "{self_user}"]

[[channels]]
id = "{CH}"
label = "team"
writable = true

[owner]
name = "Ada Lovelace"
user_ids = ["{OWNER}"]
"#,
        base = fake.base,
        self_user = slack_fake::SELF_USER,
    );
    let (mut app, _discord, store) = testing::state_with_store_from_toml(&text);
    app.replace_providers(Arc::new(
        ChatRouter::from_config(&app.config).expect("providers build"),
    ));
    (fake, app, store, stamps)
}

struct Stamps {
    question: String,
    answer: String,
    follow_up: String,
    heads_up: String,
    self_post: String,
}

fn id_of(stamp: &str) -> String {
    vibe_talk::slack::message_id_from_ts(stamp)
        .expect("encodable")
        .0
}

#[tokio::test]
async fn slack_his_messages_are_read_and_the_apps_are_not() {
    let (_fake, app, store, stamps) = slack().await;
    let left = todo(&app, CH, WRITE_TOKEN).await;
    assert!(!left.contains(&id_of(&stamps.question)), "{left:?}");
    // The app's heads-up, and the server's own account where it is named as a coding agent, wait.
    for stamp in [&stamps.heads_up, &stamps.self_post] {
        assert!(
            left.contains(&id_of(stamp)),
            "{stamp} is missing from {left:?}"
        );
    }
    // His question and his reply in its thread, which the to-do list's window holds too.
    assert_eq!(
        held(&store, CH).await,
        BTreeSet::from([id_of(&stamps.question), id_of(&stamps.follow_up)])
    );
    // The page is told his account, which only `[owner] user_ids` names.
    let config = get(&app, "/api/v1/client-config", READ_TOKEN).await;
    assert_eq!(config["owner_author_ids"], json!([OWNER]), "{config}");
}

#[tokio::test]
async fn slack_a_thread_mixing_his_messages_and_the_apps_leaves_only_the_apps_to_do() {
    // The owner, 2026-10-26: his messages' Done icons said unread while the thread card counted none.
    // The page's side is pinned in its own suite; here, the to-do list over the same shape of thread.
    let (_fake, app, store, stamps) = slack().await;
    let thread = get(
        &app,
        &format!(
            "/api/v1/channels/{CH}/timeline?view=thread&thread_id={}",
            stamps.question
        ),
        WRITE_TOKEN,
    )
    .await;
    let ids: Vec<&str> = thread["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["id"].as_str())
        .collect();
    assert!(ids.contains(&id_of(&stamps.follow_up).as_str()), "{thread}");
    // The thread's read told the page his reply is Done, and the app's answer is not.
    let done: Vec<&str> = thread["dismissed"]
        .as_array()
        .expect("dismissed")
        .iter()
        .filter_map(|id| id.as_str())
        .collect();
    assert!(
        done.contains(&id_of(&stamps.follow_up).as_str()),
        "{thread}"
    );
    assert!(!done.contains(&id_of(&stamps.answer).as_str()), "{thread}");
    let left = todo(&app, CH, WRITE_TOKEN).await;
    for his in [&stamps.question, &stamps.follow_up] {
        assert!(
            !left.contains(&id_of(his)),
            "{his} is still to do: {left:?}"
        );
    }
    assert_eq!(
        held(&store, CH).await,
        BTreeSet::from([id_of(&stamps.question), id_of(&stamps.follow_up)])
    );
}

#[tokio::test]
async fn a_settings_read_that_fails_decides_nothing_and_the_next_sight_decides() {
    // The review of #549 own-read-stored: a decision is written once, so it must never be made from
    // the default stood in for a failed read — on, nobody named — when he had turned it off.
    let b = bridge();
    set(&b.state, &[("vibe-talk.voice.mark-own-read", "0")]).await;
    b.state.own_read.forget();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let messages: Vec<_> = b
        .owner
        .iter()
        .map(|id| b.discord.message(id).expect("held"))
        .collect();
    b.store.fail_next("the store is busy");
    let done = vibe_talk::own_read::settle(
        &b.state,
        vibe_talk::auth::Scope::Write,
        &channel,
        &messages,
        None,
    )
    .await;
    assert!(done.is_empty(), "{done:?}");
    assert!(b
        .store
        .own_decided(&channel, &b.owner)
        .await
        .expect("decided")
        .is_empty());
    // The next sight reads the setting as it is, off, and decides them unread.
    let everything: BTreeSet<String> = set_of(b.owner.iter().chain(&b.agent));
    assert_eq!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN).await, everything);
    assert_eq!(
        b.store
            .own_decided(&channel, &b.owner)
            .await
            .expect("decided")
            .len(),
        2
    );
}

#[tokio::test]
async fn one_of_his_put_back_before_its_live_decision_landed_stays_put_back() {
    // Drawn read on the page as it arrives live, put back at once: the decision the hub queued must
    // not land after the put back.
    let b = bridge();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let pushed = b.discord.seed(&channel, "ada", "typed in the chat app");
    b.state
        .live
        .publish(&channel, b.discord.message(&pushed).expect("held"));
    put_back(&b.state, WRITE_CHANNEL, &[&pushed]).await;
    vibe_talk::own_read::decide_waiting(&b.state).await;
    assert!(todo(&b.state, WRITE_CHANNEL, WRITE_TOKEN)
        .await
        .contains(&pushed.0));
}

// --- `#3470`: the account this server posts as, once an identity read teaches it ------------
//
// The real Discord-protocol client's `self_author_id` reads its token
// alone, while `self_author` also takes an identity read that already
// landed. The accounts behind surfacing used to come from the id alone,
// so the pending gate failed closed and then opened onto a set that
// didn't name the bot — and a bridge, whose identity read answers without
// a pending window at all, wasn't covered by waiting in the first place.
// The unit test beside the client asserts those enums (token `"abc"`,
// posting identity `"42"`); these follow the same shapes through the real
// router, where surfacing is terminal. `FakeDiscord` models the client's
// facts rather than the enum, so a fixture can't ask for a state that
// client can't be in.

const SYSTEM_T0: i64 = 1_787_054_400_000;
const SYSTEM_MINUTE: i64 = 60_000;
/// Ada, seeded first because the fake numbers authors as it meets them and
/// the configuration has to name her before the server starts.
const SYSTEM_OWNER: &str = "2000000000000000001";
/// The bot this server posts as, seeded second.
const SYSTEM_BOT: &str = "2000000000000000002";
const WEEKLY: &str = "3000000000000000009";
const DEFINITION_ANSWER: &str = "Definition answer: a gate is the validation run.";
const OWNER_THANKS: &str = "Thanks, that definition works for me.";

struct Weekly {
    state: AppState,
    fake: Arc<vibe_talk::discord::fake::FakeDiscord>,
    store: Arc<FakeStore>,
    channel: ChannelId,
    title: String,
    root: MessageId,
    answer: MessageId,
}

/// Ordinary work either side of a weekly thread holding only the bot's own
/// answer, with the bot configured as one of the owner's accounts beside
/// Ada herself. That owner side is the whole question: the strict inbound
/// test excludes selves first, precisely so an owner who called a shared
/// bot account his own shouldn't have every agent answer surface the
/// thread, and an accounts set that doesn't name the bot has nothing
/// there to exclude.
fn weekly_bot_answer() -> Weekly {
    let text = testing::config_toml()
        + &format!("\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\", \"{SYSTEM_BOT}\"]\n");
    let (state, fake, store) = testing::state_with_store_from_toml(&text);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.seed_at(&channel, "Ada", "ordinary before", SYSTEM_T0);
    let root = fake.seed_thread_at(
        &channel,
        "agent-bot",
        &title,
        WEEKLY,
        true,
        None,
        Some(SYSTEM_T0 + 10 * SYSTEM_MINUTE),
    );
    let answer = fake.seed_thread_at(
        &channel,
        "agent-bot",
        DEFINITION_ANSWER,
        WEEKLY,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 12 * SYSTEM_MINUTE),
    );
    fake.seed_at(
        &channel,
        "Ada",
        "ordinary after",
        SYSTEM_T0 + 20 * SYSTEM_MINUTE,
    );
    assert_eq!(
        fake.author_id("Ada").map(|id| id.0),
        Some(SYSTEM_OWNER.to_owned()),
        "the fixture's owner"
    );
    assert_eq!(
        fake.author_id("agent-bot").map(|id| id.0),
        Some(SYSTEM_BOT.to_owned()),
        "the fixture's bot"
    );
    // The identity read names the bot the fixture seeded from.
    fake.set_identity_id(SYSTEM_BOT);
    Weekly {
        state,
        fake,
        store,
        channel,
        title,
        root,
        answer,
    }
}

fn message_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message["content"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

async fn weekly_detail(w: &Weekly) -> Value {
    get(
        &w.state,
        &format!(
            "/api/v1/channels/{WRITE_CHANNEL}/timeline?view=thread&thread_id={WEEKLY}&limit=50"
        ),
        WRITE_TOKEN,
    )
    .await
}

async fn weekly_main(w: &Weekly) -> Value {
    get(
        &w.state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await
}

/// The weekly thread stays infrastructure: detail says nothing, Main holds
/// only the ordinary work, the store's row carries no surfacing, and the
/// bot's system messages took no read state. Detail goes first, because
/// that's the read that meets the answer itself; Main follows, since a
/// surfacing either of them derived would show in the other and in the row.
async fn weekly_stays_hidden(w: &Weekly, when: &str) {
    let detail = weekly_detail(w).await;
    assert!(
        message_texts(&detail).is_empty(),
        "{when}: detail showed the weekly thread: {detail}"
    );
    let main = weekly_main(w).await;
    assert_eq!(
        message_texts(&main),
        ["ordinary before", "ordinary after"],
        "{when}: Main: {main}"
    );
    weekly_row_unsurfaced(w, when).await;
}

/// No surfacing written, and nothing decided: what a hidden thread's row
/// and read state have to say, for a read that didn't go through Main.
async fn weekly_row_unsurfaced(w: &Weekly, when: &str) {
    let row = w
        .store
        .system_thread(&w.channel, WEEKLY)
        .await
        .expect("reads")
        .unwrap_or_else(|| panic!("{when}: the read classed no weekly thread"));
    assert_eq!(row.surfaced_ms, None, "{when}: surfacing is terminal here");
    assert!(
        w.store
            .own_decided(&w.channel, &[w.root.clone(), w.answer.clone()])
            .await
            .expect("decided")
            .is_empty(),
        "{when}: system traffic took read state"
    );
}

/// Ada joins the weekly thread herself, in the chat app.
fn owner_joins(w: &Weekly) -> MessageId {
    w.fake.seed_thread_at(
        &w.channel,
        "Ada",
        OWNER_THANKS,
        WEEKLY,
        false,
        Some(&w.root),
        Some(SYSTEM_T0 + 15 * SYSTEM_MINUTE),
    )
}

/// The whole exchange is ordinary work now, the row says when, and Ada's
/// reply took the read state a still-system sighting would have denied it.
async fn weekly_surfaced(w: &Weekly, thanks: &MessageId, when: &str) {
    let detail = weekly_detail(w).await;
    assert_eq!(
        message_texts(&detail),
        [w.title.as_str(), DEFINITION_ANSWER, OWNER_THANKS],
        "{when}: detail: {detail}"
    );
    let main = weekly_main(w).await;
    assert!(
        message_texts(&main).iter().any(|text| text == &w.title),
        "{when}: Main didn't bring the root back: {main}"
    );
    let row = w
        .store
        .system_thread(&w.channel, WEEKLY)
        .await
        .expect("reads")
        .expect("the weekly row");
    assert!(row.surfaced_ms.is_some(), "{when}: no surfacing recorded");
    assert!(
        w.store
            .own_decided(&w.channel, std::slice::from_ref(thanks))
            .await
            .expect("decided")
            .contains(thanks),
        "{when}: her reply wasn't decided at its first ordinary sight"
    );
}

#[tokio::test]
async fn a_self_learned_from_an_identity_read_doesnt_surface_its_own_answer() {
    // The blocker's own shape, in order. Nothing has taught the account yet,
    // so surfacing waits; then the identity read startup spawns lands, and
    // the gate opens onto accounts that have to name the bot it just learned.
    // Before the fix this second pair of reads showed the whole exchange and
    // wrote `surfaced_ms`, beside pending and token-known controls that
    // stayed hidden.
    let w = weekly_bot_answer();
    w.fake.start_without_a_self_account();
    assert_eq!(w.fake.self_author(), SelfAuthor::Pending);
    weekly_stays_hidden(&w, "pending").await;

    assert_eq!(w.fake.identity().await.expect("identity").id, SYSTEM_BOT);
    assert_eq!(
        w.fake.self_author(),
        SelfAuthor::Known(SYSTEM_BOT.to_owned())
    );
    assert_eq!(
        w.fake.self_author_id(),
        None,
        "the token still carries nothing, which is what the accounts can't rest on"
    );
    weekly_stays_hidden(&w, "learned, the bot's answer alone").await;

    // And the guard isn't simply refusing everything from here on.
    let thanks = owner_joins(&w);
    weekly_surfaced(&w, &thanks, "Ada joined after the self landed").await;
}

#[tokio::test]
async fn a_reply_made_while_the_self_was_pending_surfaces_once_it_lands() {
    // Waiting records no negative, in any of the three consumers: the read
    // that met Ada's reply while the account was pending surfaced nothing
    // and decided nothing, so the first read after the identity lands asks
    // again and brings the whole exchange back.
    let w = weekly_bot_answer();
    w.fake.start_without_a_self_account();
    let thanks = owner_joins(&w);
    weekly_stays_hidden(&w, "pending, Ada already in the thread").await;
    assert!(
        w.store
            .own_decided(&w.channel, std::slice::from_ref(&thanks))
            .await
            .expect("decided")
            .is_empty(),
        "own-read decided a still-system sighting"
    );

    w.fake.identity().await.expect("identity");
    weekly_surfaced(&w, &thanks, "the self landed").await;
}

#[tokio::test]
async fn a_token_known_self_and_a_bridge_self_keep_their_answers_hidden() {
    // The control that always worked: a bot token carries its account, so
    // there's no pending window and no identity read to rest on.
    let w = weekly_bot_answer();
    w.fake.carry_self_account_in_token(SYSTEM_BOT);
    assert_eq!(w.fake.self_author_id().as_deref(), Some(SYSTEM_BOT));
    assert_eq!(w.fake.posting_identity(), None);
    weekly_stays_hidden(&w, "token-known").await;
    let thanks = owner_joins(&w);
    weekly_surfaced(&w, &thanks, "token-known, Ada joined").await;

    // A bridge reaches known more plainly, and without ever having been
    // pending: its token isn't a snowflake, nothing promises its
    // `/users/@me` will answer, and then it does. No read goes through the
    // router in the unavailable state, deliberately — a bridge with no self
    // at all still surfaces on this server's own request, which #3470 names
    // as a residual rather than something this guard claims.
    let w = weekly_bot_answer();
    w.fake.be_a_bridge();
    w.fake.start_without_a_self_account();
    assert!(!w.fake.is_discord_itself());
    assert_eq!(w.fake.self_author(), SelfAuthor::Unavailable);
    assert_eq!(w.fake.identity().await.expect("identity").id, SYSTEM_BOT);
    assert_eq!(
        w.fake.self_author(),
        SelfAuthor::Known(SYSTEM_BOT.to_owned())
    );
    assert_eq!(w.fake.self_author_id(), None);
    weekly_stays_hidden(&w, "bridge, learned without a pending window").await;
    let thanks = owner_joins(&w);
    weekly_surfaced(&w, &thanks, "bridge, Ada joined").await;
}

#[tokio::test]
async fn a_learned_selfs_ordinary_messages_start_done_as_a_token_known_ones_do() {
    // Own-read takes the same accounts, and here the bot is configured as
    // nobody: not the owner, not a coding agent, and no who-is-who choice.
    // The account this server posts as is his by that rule alone, so how the
    // server learned it shouldn't decide whether its ordinary words start
    // read. While it's pending nothing is decided either way, which is what
    // leaves the next sight free.
    let text = testing::config_toml() + &format!("\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\"]\n");
    let (state, fake, store) = testing::state_with_store_from_toml(&text);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let his = fake.seed_at(&channel, "Ada", "a question", SYSTEM_T0);
    let bots = fake.seed_at(
        &channel,
        "agent-bot",
        "posted through this server",
        SYSTEM_T0 + SYSTEM_MINUTE,
    );
    fake.set_identity_id(SYSTEM_BOT);
    fake.start_without_a_self_account();

    assert_eq!(
        todo(&state, WRITE_CHANNEL, WRITE_TOKEN).await,
        set_of([&bots])
    );
    assert!(
        store
            .own_decided(&channel, std::slice::from_ref(&bots))
            .await
            .expect("decided")
            .is_empty(),
        "a message from an account nobody knows yet was decided once"
    );

    fake.identity().await.expect("identity");
    assert_eq!(fake.self_author_id(), None);
    assert!(
        todo(&state, WRITE_CHANNEL, WRITE_TOKEN).await.is_empty(),
        "the learned self's ordinary message didn't start Done"
    );
    assert_eq!(held(&store, WRITE_CHANNEL).await, set_of([&his, &bots]));
}

#[tokio::test]
async fn the_timeline_and_slow_harnesses_carry_the_self_account_state() {
    // `#3471` taught both wrappers its three new forwards and neither got
    // `self_author`, so teaching the fake alone would have let the state
    // vanish in the harness most timeline tests read through. The timeline
    // half goes through the router rather than stopping at the enum: a
    // wrapper that dropped the state would answer `Unavailable` from the
    // trait's default, and the bot's answer would surface the thread.
    let mut w = weekly_bot_answer();
    w.fake.start_without_a_self_account();
    w.state
        .replace_chat(Arc::new(testing::TimelineChat::new(w.fake.clone())));
    assert_eq!(w.state.chat.self_author(), SelfAuthor::Pending);
    let detail = weekly_detail(&w).await;
    assert!(
        message_texts(&detail).is_empty(),
        "pending through TimelineChat: {detail}"
    );
    weekly_row_unsurfaced(&w, "pending through TimelineChat").await;

    // The identity read goes through the router and the harness too.
    assert_eq!(
        w.state.chat.identity().await.expect("identity").id,
        SYSTEM_BOT
    );
    assert_eq!(
        w.state.chat.self_author(),
        SelfAuthor::Known(SYSTEM_BOT.to_owned())
    );
    assert_eq!(w.state.chat.self_author_id(), None);
    let detail = weekly_detail(&w).await;
    assert!(
        message_texts(&detail).is_empty(),
        "learned through TimelineChat, the bot's answer alone: {detail}"
    );
    weekly_row_unsurfaced(&w, "learned through TimelineChat").await;

    // `SlowChat` serves no timeline, so its half is the state itself, in
    // each shape the fake can be in.
    let slow = testing::SlowChat::new(w.fake.clone(), std::time::Duration::ZERO);
    assert_eq!(slow.self_author(), SelfAuthor::Known(SYSTEM_BOT.to_owned()));
    assert_eq!(slow.self_author_id(), None);
    w.fake.start_without_a_self_account();
    assert_eq!(slow.self_author(), SelfAuthor::Pending);
    w.fake.carry_self_account_in_token(SYSTEM_BOT);
    assert_eq!(slow.self_author_id().as_deref(), Some(SYSTEM_BOT));
    w.fake.be_a_bridge();
    w.fake.start_without_a_self_account();
    assert_eq!(slow.self_author(), SelfAuthor::Unavailable);
    assert!(!slow.is_discord_itself());
}

#[tokio::test]
async fn a_transcript_the_view_already_knows_takes_no_read_state() {
    // `#3470`, the last review's major residual. `decide` asked only
    // whether a row was system, so a trace the resolved view knew whole —
    // its store row standing, from reads that hid it everywhere — still
    // got its next entry decided Done, through a hub sighting and through
    // settling alike. The bot is configured as nobody here, which is the
    // deciding exposure, since own-read wouldn't decide a bot named in
    // `coding_agent_user_ids` as the owner's in the first place; the
    // bankruptcy test below asks that shape where it did bite, because an
    // unfiltered clearing window doesn't care whose account posted a row.
    // Nothing leaks in any of it. What stands after this is the half a
    // sighting can't answer for, and #3470 names it.
    const TRACE: &str = "3000000000000000008";
    let text = testing::config_toml() + &format!("\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\"]\n");
    let (state, fake, store) = testing::state_with_store_from_toml(&text);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    fake.seed_at(&channel, "Ada", "ordinary before", SYSTEM_T0);
    let root = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "coordx main session trace, 2026-12-21 ET",
        TRACE,
        true,
        None,
        Some(SYSTEM_T0 + 10 * SYSTEM_MINUTE),
    );
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "a trace entry",
        TRACE,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 12 * SYSTEM_MINUTE),
    );
    fake.seed_at(
        &channel,
        "Ada",
        "ordinary after",
        SYSTEM_T0 + 20 * SYSTEM_MINUTE,
    );
    fake.set_identity_id(SYSTEM_BOT);
    fake.start_without_a_self_account();
    fake.identity().await.expect("identity");

    let detail = get(
        &state,
        &format!(
            "/api/v1/channels/{WRITE_CHANNEL}/timeline?view=thread&thread_id={TRACE}&limit=50"
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(message_texts(&detail).is_empty(), "detail: {detail}");
    let main = get(
        &state,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        message_texts(&main),
        ["ordinary before", "ordinary after"],
        "Main: {main}"
    );
    assert_eq!(
        store
            .channel_transcript_threads(&channel)
            .await
            .expect("transcripts")
            .iter()
            .map(|row| row.thread_id.as_str())
            .collect::<Vec<_>>(),
        [TRACE],
        "the reads didn't leave the store row the rest of this rests on"
    );

    // An unclassed copy of a new entry, which is what a gateway or a relist
    // brings where the producer couldn't answer for the root. A stamped
    // copy drops at the funnel and never sights at all.
    let sighted = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "an entry after the trace was known",
        TRACE,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 22 * SYSTEM_MINUTE),
    );
    state
        .live
        .publish_reply(&channel, fake.message(&sighted).expect("sighted"));
    vibe_talk::own_read::decide_waiting(&state).await;
    let settled = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "another, through settling",
        TRACE,
        false,
        Some(&root),
        Some(SYSTEM_T0 + 24 * SYSTEM_MINUTE),
    );
    let done = vibe_talk::own_read::settle(
        &state,
        vibe_talk::auth::Scope::Write,
        &channel,
        &[fake.message(&settled).expect("settled")],
        None,
    )
    .await;
    assert!(done.is_empty(), "settling decided a known trace entry Done");
    assert!(
        store
            .own_decided(&channel, &[sighted.clone(), settled.clone()])
            .await
            .expect("decided")
            .is_empty(),
        "a known transcript took read state"
    );
    let marks = held(&store, WRITE_CHANNEL).await;
    assert!(
        !marks.contains(&sighted.0) && !marks.contains(&settled.0),
        "a known transcript left Done marks nothing removes: {marks:?}"
    );
}

#[tokio::test]
async fn bankruptcy_leaves_a_transcript_its_window_can_place_alone() {
    // `#3470`, the fold review's one bulk-clear line. Bankruptcy teaches
    // itself the window, settling then rightly writes nothing for the
    // trace, and the clearing filter asked only about system traffic — so
    // the next statement claimed the hidden root and entries, returned
    // them in the exact undo set, and spent the reader's dismissal bound
    // on work the list never showed. Own-read had hidden that while it
    // still decided known traces, which is why the fix above exposed it
    // rather than causing it. The cases are the review's three:
    // bankruptcy first, where nothing has recorded the trace and the
    // threadless root's join comes from the entry beside it in the same
    // window; bankruptcy after reads left the store row standing, with a
    // later entry beside the original; and that known shape with the bot
    // named in `coding_agent_user_ids`, probably the production one.
    // Bea's message is the control in every case, since Ada's own start
    // Done and a clearing that took nothing at all would otherwise pass.
    const TRACE: &str = "3000000000000000008";
    for (when, know_first, coding_agent, threadless_root) in [
        ("bankruptcy first", false, false, true),
        ("after a known trace", true, false, false),
        ("the bot named a coding agent", true, true, false),
    ] {
        let base = if coding_agent {
            testing::config_toml().replace(
                "[discord]\n",
                &format!("[discord]\ncoding_agent_user_ids = [\"{SYSTEM_BOT}\"]\n"),
            )
        } else {
            testing::config_toml()
        };
        let text = base + &format!("\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\"]\n");
        let (state, fake, store) = testing::state_with_store_from_toml(&text);
        let channel = ChannelId(WRITE_CHANNEL.to_owned());
        let before = fake.seed_at(&channel, "Ada", "ordinary before", SYSTEM_T0);
        let root = if threadless_root {
            fake.seed_at(
                &channel,
                "agent-bot",
                "coordx main session trace, 2026-12-21 ET",
                SYSTEM_T0 + 10 * SYSTEM_MINUTE,
            )
        } else {
            fake.seed_thread_at(
                &channel,
                "agent-bot",
                "coordx main session trace, 2026-12-21 ET",
                TRACE,
                true,
                None,
                Some(SYSTEM_T0 + 10 * SYSTEM_MINUTE),
            )
        };
        let entry = fake.seed_thread_at(
            &channel,
            "agent-bot",
            "a trace entry",
            TRACE,
            false,
            Some(&root),
            Some(SYSTEM_T0 + 12 * SYSTEM_MINUTE),
        );
        let work = fake.seed_at(
            &channel,
            "Bea",
            "ordinary work",
            SYSTEM_T0 + 18 * SYSTEM_MINUTE,
        );
        fake.set_identity_id(SYSTEM_BOT);
        fake.start_without_a_self_account();
        fake.identity().await.expect("identity");

        let mut trace = vec![root.clone(), entry];
        if know_first {
            let detail = get(
                &state,
                &format!(
                    "/api/v1/channels/{WRITE_CHANNEL}/timeline?view=thread&thread_id={TRACE}&limit=50"
                ),
                WRITE_TOKEN,
            )
            .await;
            assert!(
                message_texts(&detail).is_empty(),
                "{when}: detail: {detail}"
            );
            let main = get(
                &state,
                &format!("/api/v1/channels/{WRITE_CHANNEL}/timeline?view=main&limit=50"),
                WRITE_TOKEN,
            )
            .await;
            assert_eq!(
                message_texts(&main),
                ["ordinary before", "ordinary work"],
                "{when}: Main: {main}"
            );
            assert_eq!(
                store
                    .channel_transcript_threads(&channel)
                    .await
                    .expect("transcripts")
                    .iter()
                    .map(|row| row.thread_id.as_str())
                    .collect::<Vec<_>>(),
                [TRACE],
                "{when}: the reads didn't leave the store row this case rests on"
            );
            trace.push(fake.seed_thread_at(
                &channel,
                "agent-bot",
                "an entry after the trace was known",
                TRACE,
                false,
                Some(&root),
                Some(SYSTEM_T0 + 22 * SYSTEM_MINUTE),
            ));
        }
        let boundary = fake.seed_at(
            &channel,
            "Ada",
            "ordinary boundary",
            SYSTEM_T0 + 30 * SYSTEM_MINUTE,
        );

        let change = vibe_talk::ops::declare_bankruptcy(
            &state,
            vibe_talk::auth::Scope::Write,
            WRITE_CHANNEL,
            &boundary,
            Some(50),
        )
        .await
        .expect("bankruptcy");
        assert_eq!(
            change.messages,
            std::slice::from_ref(&work),
            "{when}: the exact undo set isn't the ordinary work alone"
        );
        assert_eq!(
            store
                .channel_transcript_threads(&channel)
                .await
                .expect("transcripts")
                .iter()
                .map(|row| row.thread_id.as_str())
                .collect::<Vec<_>>(),
            [TRACE],
            "{when}: the window couldn't place the trace it was meant to skip"
        );
        assert!(
            store
                .own_decided(&channel, &trace)
                .await
                .expect("decided")
                .is_empty(),
            "{when}: the transcript was decided"
        );
        assert_eq!(
            held(&store, WRITE_CHANNEL).await,
            set_of([&before, &work, &boundary]),
            "{when}: a transcript mark stands beside the ordinary marks"
        );
    }
}
