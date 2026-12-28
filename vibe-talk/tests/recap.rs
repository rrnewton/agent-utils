//! `GET /api/v1/channels/{id}/recap`: a window grouped by thread with per-message Done tags.
//! `#717 vt-unread-recap`.
//!
//! Done is per message, never per thread: the fixtures dismiss a thread reply without its root
//! and a root without its reply, and assert the tags stay independent.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::store::StateStore as _;
use vibe_talk::testing::{self, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};
use vibe_talk::threads::{MessageThread, TimelinePage, TimelineRequest, TimelineView};

const HOUR: i64 = 3_600_000;
const THREAD_A: &str = "thread-A";
const THREAD_B: &str = "thread-B";

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

fn at(hours: i64, seq: u64) -> (i64, MessageId) {
    let ms = base_ms() + hours * HOUR;
    let numeric = MessageId::at_time_ms(ms).numeric().expect("snowflake") + seq;
    (ms, MessageId(numeric.to_string()))
}

fn message(
    hours: i64,
    seq: u64,
    author: &str,
    content: &str,
    thread: Option<(&str, bool)>,
    noise: bool,
) -> Message {
    let (ms, id) = at(hours, seq);
    Message {
        system: None,
        edited_timestamp: None,
        id,
        channel_id: ChannelId(WRITE_CHANNEL.to_owned()),
        author: author.to_owned(),
        author_id: UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(ms),
        spoken_time: String::new(),
        reply_to: None,
        content: content.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        thread: thread.map(|(thread_id, is_root)| MessageThread {
            class: None,
            system: None,
            hue: None,
            display_name: None,
            summary: None,
            id: thread_id.to_owned(),
            root_message_id: None,
            is_root,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
            unread_count: None,
            unread_exact: false,
            last_reply_at: None,
            last_reply_author: None,
            last_reply_author_id: None,
            last_reply_excerpt: None,
            participants: Vec::new(),
            participants_more: 0,
            pinned: None,
            root_done: None,
            replies_done: None,
            binding: None,
        }),
        reactions: None,
        heading: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

/// Thread A predates the window (root at +6h, replies +7..+9h, then +11h/+12h inside it).
/// Thread B starts inside it (+13h root, +14h reply). The window is +10h..+20h.
fn fixtures() -> Vec<Message> {
    vec![
        message(6, 1, "agent-a", "A root", Some((THREAD_A, true)), false),
        message(7, 2, "agent-a", "A reply 1", Some((THREAD_A, false)), false),
        message(8, 3, "agent-a", "A reply 2", Some((THREAD_A, false)), false),
        message(9, 4, "agent-a", "A reply 3", Some((THREAD_A, false)), false),
        message(
            11,
            5,
            "agent-a",
            "A reply 4",
            Some((THREAD_A, false)),
            false,
        ),
        message(
            12,
            6,
            "agent-b",
            "A reply 5",
            Some((THREAD_A, false)),
            false,
        ),
        message(13, 7, "agent-a", "B root", Some((THREAD_B, true)), false),
        message(14, 8, "agent-b", "B reply", Some((THREAD_B, false)), false),
        message(10, 9, "agent-a", "standalone one", None, false),
        message(15, 10, "agent-b", "standalone two", None, false),
        message(11, 11, "agent-a", "Working…", Some((THREAD_A, false)), true),
    ]
}

#[derive(Default)]
struct RecapBackend {
    messages: Mutex<Vec<Message>>,
}

#[async_trait::async_trait]
impl ChatClient for RecapBackend {
    fn provider_name(&self) -> &str {
        "Recap Test"
    }
    fn supports_threading(&self) -> bool {
        true
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: "7".to_owned(),
            username: "Reader".to_owned(),
            workspace: None,
        })
    }

    async fn fetch_page(
        &self,
        _channel: &ChannelId,
        _limit: u16,
        _before: Option<&MessageId>,
        _after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        Ok(vec![])
    }

    async fn fetch_timeline(
        &self,
        _channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        let all = self.messages.lock().expect("messages").clone();
        let source: Vec<Message> = match request.view {
            TimelineView::Flat => all,
            TimelineView::Thread => {
                let thread = request.thread_id.as_deref().unwrap_or("");
                all.into_iter()
                    .filter(|held| held.thread.as_ref().is_some_and(|held| held.id == thread))
                    .collect()
            }
            _ => Vec::new(),
        };
        let limit = usize::from(request.limit.max(1));
        let end = match &request.before {
            Some(cursor) => source
                .iter()
                .position(|held| held.id.as_str() == cursor)
                .unwrap_or(source.len()),
            None => source.len(),
        };
        let start = end.saturating_sub(limit);
        let page = source[start..end].to_vec();
        Ok(TimelinePage {
            messages: page.clone(),
            has_threads: true,
            has_more: start > 0,
            next_before: (start > 0)
                .then(|| page.first().map(|held| held.id.as_str().to_owned()))
                .flatten(),
            ..TimelinePage::default()
        })
    }

    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read-only fixture".to_owned()))
    }
}

async fn harness() -> (axum::Router, Vec<Message>) {
    let (mut state, _discord, store) = testing::state_with_store();
    let backend = Arc::new(RecapBackend::default());
    let messages = fixtures();
    *backend.messages.lock().expect("messages") = messages.clone();
    state.replace_chat(backend);
    // A reply Done without its root; a root Done without its reply; one standalone Done.
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    store
        .dismiss(
            &channel,
            &[
                messages[4].id.clone(),
                messages[6].id.clone(),
                messages[9].id.clone(),
            ],
        )
        .await
        .expect("dismiss");
    store
        .mark_read_at(&channel, &messages[8].id, None)
        .await
        .expect("read mark");
    (vibe_talk::http::router(state), messages)
}

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request.body(Body::empty()).expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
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

fn window_path() -> String {
    format!(
        "/api/v1/channels/{WRITE_CHANNEL}/recap?since_ms={}&until_ms={}",
        base_ms() + 10 * HOUR,
        base_ms() + 20 * HOUR
    )
}

#[tokio::test]
async fn recap_tags_done_per_message_and_groups_by_thread() {
    let (app, messages) = harness().await;
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["done"], json!(3), "{body}");
    assert_eq!(body["counts"]["unread"], json!(3), "{body}");
    assert_eq!(body["counts"]["noise"], json!(1), "{body}");
    assert_eq!(
        body["read_mark"]["last_read"],
        json!(messages[8].id.as_str()),
        "{body}"
    );
    let groups = body["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), 4, "{body}");
    // Standalone one (+10h) first; thread A's first in-window reply is +11h.
    assert_eq!(groups[0]["thread_id"], Value::Null);
    assert_eq!(groups[0]["messages"][0]["done"], json!(false));
    let thread_a = &groups[1];
    assert_eq!(thread_a["thread_id"], json!(THREAD_A));
    assert_eq!(thread_a["hidden_before"], json!(1), "{thread_a}");
    let context = thread_a["context"].as_array().expect("context");
    assert_eq!(
        context.len(),
        3,
        "root plus two opening replies: {thread_a}"
    );
    assert_eq!(context[0]["content"], json!("A root"));
    assert_eq!(
        context[0]["done"],
        json!(false),
        "the root is not Done just because a reply is"
    );
    let in_window = thread_a["messages"].as_array().expect("messages");
    assert_eq!(in_window.len(), 2, "{thread_a}");
    assert_eq!(in_window[0]["content"], json!("A reply 4"));
    assert_eq!(in_window[0]["done"], json!(true), "the dismissed reply");
    assert_eq!(in_window[1]["done"], json!(false));
    let thread_b = &groups[2];
    assert_eq!(thread_b["thread_id"], json!(THREAD_B));
    assert_eq!(thread_b["hidden_before"], json!(0));
    assert_eq!(
        thread_b["messages"][0]["done"],
        json!(true),
        "the dismissed root"
    );
    assert_eq!(
        thread_b["messages"][1]["done"],
        json!(false),
        "its reply is not Done with it"
    );
    assert_eq!(groups[3]["messages"][0]["content"], json!("standalone two"));
    assert_eq!(groups[3]["messages"][0]["done"], json!(true));
}

/// Like Slack: Flat carries only main-timeline messages (roots and standalones); replies
/// live only in the thread timelines. `#1528 vibe-talk-recap-drops-thread-replies`.
#[derive(Default)]
struct MainOnlyBackend {
    messages: Mutex<Vec<Message>>,
}

#[async_trait::async_trait]
impl ChatClient for MainOnlyBackend {
    fn provider_name(&self) -> &str {
        "Main Only Test"
    }
    fn supports_threading(&self) -> bool {
        true
    }
    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: "7".to_owned(),
            username: "Reader".to_owned(),
            workspace: None,
        })
    }
    async fn fetch_page(
        &self,
        _channel: &ChannelId,
        _limit: u16,
        _before: Option<&MessageId>,
        _after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        Ok(vec![])
    }
    async fn fetch_timeline(
        &self,
        _channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        let all = self.messages.lock().expect("messages").clone();
        let limit = usize::from(request.limit.max(1));
        let paginate = |source: Vec<Message>| {
            let end = match &request.before {
                Some(cursor) => source
                    .iter()
                    .position(|held| held.id.as_str() == cursor)
                    .unwrap_or(source.len()),
                None => source.len(),
            };
            let start = end.saturating_sub(limit);
            let page = source[start..end].to_vec();
            TimelinePage {
                messages: page.clone(),
                has_threads: true,
                has_more: start > 0,
                next_before: (start > 0)
                    .then(|| page.first().map(|held| held.id.as_str().to_owned()))
                    .flatten(),
                ..TimelinePage::default()
            }
        };
        match request.view {
            TimelineView::Flat => Ok(paginate(
                all.into_iter()
                    .filter(|held| held.thread.as_ref().is_none_or(|thread| thread.is_root))
                    .collect(),
            )),
            TimelineView::Thread => {
                let thread = request.thread_id.as_deref().unwrap_or("");
                Ok(paginate(
                    all.into_iter()
                        .filter(|held| held.thread.as_ref().is_some_and(|held| held.id == thread))
                        .collect(),
                ))
            }
            TimelineView::Threads => {
                let mut latest: std::collections::BTreeMap<String, Message> =
                    std::collections::BTreeMap::new();
                for held in &all {
                    if let Some(thread) = &held.thread {
                        latest
                            .entry(thread.id.clone())
                            .and_modify(|kept: &mut Message| {
                                if held.timestamp > kept.timestamp {
                                    *kept = held.clone();
                                }
                            })
                            .or_insert_with(|| held.clone());
                    }
                }
                let threads = latest
                    .into_iter()
                    .map(|(id, held)| vibe_talk::threads::ThreadSummary {
                        class: None,
                        system: None,
                        id,
                        root: None,
                        title: String::new(),
                        reply_count: None,
                        reply_count_exact: false,
                        updated_at: held.timestamp.clone(),
                        display_name: None,
                        summary: None,
                        hue: None,
                        unread_count: None,
                        unread_exact: false,
                        last_reply_at: None,
                        last_reply_author: None,
                        last_reply_author_id: None,
                        last_reply_excerpt: None,
                        participants: Vec::new(),
                        participants_more: 0,
                        pinned: None,
                        root_done: None,
                        replies_done: None,
                        binding: None,
                    })
                    .collect();
                Ok(TimelinePage {
                    threads,
                    has_threads: true,
                    ..TimelinePage::default()
                })
            }
            _ => Ok(TimelinePage::default()),
        }
    }
    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read-only fixture".to_owned()))
    }
}

#[tokio::test]
async fn recap_returns_in_window_replies_of_a_pre_window_thread() {
    let (mut state, _discord, _store) = testing::state_with_store();
    let backend = Arc::new(MainOnlyBackend::default());
    *backend.messages.lock().expect("messages") = fixtures();
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Thread A's root (+6h) predates the window (+10h..+20h); its +11h/+12h replies are in it.
    let groups = body["groups"].as_array().expect("groups");
    let thread_a = groups
        .iter()
        .find(|group| group["thread_id"] == json!(THREAD_A))
        .expect("thread A group");
    let contents: Vec<&str> = thread_a["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|held| held["content"].as_str())
        .collect();
    assert_eq!(contents, ["A reply 4", "A reply 5"], "{thread_a}");
}

#[tokio::test]
async fn recap_refuses_bad_windows_and_unknown_channels() {
    let (app, _messages) = harness().await;
    assert_eq!(
        call(&app, "GET", &window_path(), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let unknown = window_path().replace(WRITE_CHANNEL, "9999999999");
    assert_eq!(
        call(&app, "GET", &unknown, Some(READ_TOKEN)).await.0,
        StatusCode::NOT_FOUND
    );
    let both = format!(
        "/api/v1/channels/{WRITE_CHANNEL}/recap?since_ms={}&hours=2",
        base_ms()
    );
    assert_eq!(
        call(&app, "GET", &both, Some(WRITE_TOKEN)).await.0,
        StatusCode::BAD_REQUEST
    );
    let empty = format!(
        "/api/v1/channels/{WRITE_CHANNEL}/recap?since_ms={}&until_ms={}",
        base_ms() + HOUR,
        base_ms()
    );
    assert_eq!(
        call(&app, "GET", &empty, Some(READ_TOKEN)).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn recap_says_so_when_the_page_bound_cuts_the_window() {
    let (mut state, _discord, _store) = testing::state_with_store();
    let backend = Arc::new(RecapBackend::default());
    let mut messages = fixtures();
    // More newer messages than the walk's page bound can pass (50 pages of 99).
    for index in 0..5_000u64 {
        messages.push(message(
            30,
            100 + index,
            "agent-a",
            "newer noise",
            None,
            false,
        ));
    }
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["truncated"], json!(true), "{body}");
}

#[tokio::test]
async fn recap_falls_back_to_the_main_walk_where_thread_timelines_are_refused() {
    // FakeDiscord refuses thread timelines; its channels' own messages are the whole window.
    let (state, discord, store) = testing::state_with_store();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let first = discord.seed_at(&channel, "agent-a", "fallback one", base_ms() + 11 * HOUR);
    let second = discord.seed_at(&channel, "agent-b", "fallback two", base_ms() + 12 * HOUR);
    store
        .dismiss(&channel, std::slice::from_ref(&first))
        .await
        .expect("dismiss");
    let app = vibe_talk::http::router(state);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["done"], json!(1), "{body}");
    assert_eq!(body["counts"]["unread"], json!(1), "{body}");
    let groups = body["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), 2, "{body}");
    assert_eq!(groups[0]["messages"][0]["id"], json!(first.as_str()));
    assert_eq!(groups[0]["messages"][0]["done"], json!(true));
    assert_eq!(groups[1]["messages"][0]["id"], json!(second.as_str()));
    assert_eq!(groups[1]["messages"][0]["done"], json!(false));
}

#[tokio::test]
async fn recap_without_a_store_annotates_nothing() {
    let (mut state, _discord) =
        testing::state_with(Arc::new(vibe_talk::store::disabled::DisabledStore));
    let backend = Arc::new(RecapBackend::default());
    *backend.messages.lock().expect("messages") = fixtures();
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["done"], json!(0), "{body}");
    assert_eq!(body["counts"]["unread"], json!(6), "{body}");
    assert!(body.get("read_mark").is_none(), "{body}");
}

// --- `#3468`: recap honours a flag of its own ---------------------------------

const WEEKLY: &str = "weekly-definitions";
const TRACE: &str = "liaison-trace";

/// A hundred rows whose weekly root the flat walk can't reach, in the order the backend serves
/// them: the root, three pre-window weekly replies, eighty-seven pre-window ordinary rows, then
/// the window. One flat page holds ninety-nine and the oldest of those already predates the
/// window, so the walk stops there and the thread's opening is the first read to meet the root.
/// That's the shape the second gate exists for, and no smaller fixture makes it: with the root
/// in the flat page the first gate would do all the work and the test would prove nothing about
/// the opening.
///
/// Indices in the window: 91 a Done standalone, 92..95 a whole transcript, 95..98 the weekly
/// exchange (its last row a `Working…`), 98 an ordinary placeholder, 99 an unread standalone.
fn system_fixtures() -> Vec<Message> {
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let mut messages = vec![
        message(6, 1, "vibe-talk", &title, Some((WEEKLY, true)), false),
        message(
            7,
            2,
            "vibe-talk",
            "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
            Some((WEEKLY, false)),
            false,
        ),
        message(
            8,
            3,
            "coding agent",
            "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
            Some((WEEKLY, false)),
            false,
        ),
        message(
            9,
            4,
            "coding agent",
            "a third weekly reply before the window",
            Some((WEEKLY, false)),
            false,
        ),
    ];
    messages.extend((0..87_u64).map(|i| {
        message(
            9,
            100 + i,
            "ada",
            &format!("ordinary before the window {i}"),
            None,
            false,
        )
    }));
    messages.extend([
        message(
            10,
            1,
            "ada",
            "standalone the owner marked Done",
            None,
            false,
        ),
        message(
            11,
            2,
            "coding agent",
            "liaison main session trace, 2026-09-20 ET",
            Some((TRACE, true)),
            false,
        ),
        message(
            12,
            3,
            "coding agent",
            "thinking about the build",
            Some((TRACE, false)),
            false,
        ),
        message(
            13,
            4,
            "coding agent",
            "the build is green in the trace",
            Some((TRACE, false)),
            false,
        ),
        message(
            14,
            5,
            "vibe-talk",
            "Definition request in the window: what does sweep mean?",
            Some((WEEKLY, false)),
            false,
        ),
        message(
            15,
            6,
            "coding agent",
            "Definition answer in the window: the sweep clears the cache.",
            Some((WEEKLY, false)),
            false,
        ),
        message(
            16,
            7,
            "coding agent",
            "Working…",
            Some((WEEKLY, false)),
            true,
        ),
        message(17, 8, "coding agent", "Working…", None, true),
        message(18, 9, "ada", "ordinary unread work", None, false),
    ]);
    assert_eq!(messages.len(), 100);
    messages
}

/// A fresh upstream recap over [`system_fixtures`], with no message cache and nothing classed
/// yet. The store holds two marks: the owner's Done, and a legacy one on the in-window
/// definition answer written before anything knew its thread was infrastructure.
async fn system_harness() -> (axum::Router, Vec<Message>) {
    let (mut state, _discord, store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let backend = Arc::new(RecapBackend::default());
    let messages = system_fixtures();
    *backend.messages.lock().expect("messages") = messages.clone();
    state.replace_chat(backend);
    store
        .dismiss(
            &ChannelId(WRITE_CHANNEL.to_owned()),
            &[messages[91].id.clone(), messages[96].id.clone()],
        )
        .await
        .expect("dismiss");
    (vibe_talk::http::router(state), messages)
}

fn group<'a>(body: &'a Value, thread: &str) -> Option<&'a Value> {
    body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["thread_id"] == json!(thread))
}

fn rendered(body: &Value) -> String {
    let response: vibe_talk::recap::RecapResponse =
        serde_json::from_value(body.clone()).expect("the route's own response decodes");
    vibe_talk::recap::render(std::slice::from_ref(&response), 0)
}

#[tokio::test]
async fn an_opening_that_proves_the_weekly_root_gates_its_in_window_replies() {
    // `#3468`, hidden and shown from fresh servers, so each answer has to
    // class the thread from the opening rather than remember the other's
    // read. Recap isn't Discuss, which is why there's a flag at all: a
    // window standing on its own may be asked to show the exchange, marked
    // and carrying no read state, while by default the exchange isn't in
    // the window, its opening included.
    let (app, messages) = system_harness().await;
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counts"],
        json!({ "done": 1, "unread": 4, "noise": 1, "system": 0 }),
        "the trace whole and the unread standalone; the weekly Working… is infrastructure, \
         so it doesn't even reach the noise count: {body}"
    );
    assert!(body.get("truncated").is_none(), "{body}");
    assert_eq!(
        body["groups"].as_array().expect("groups").len(),
        3,
        "{body}"
    );
    assert!(
        group(&body, WEEKLY).is_none(),
        "the opening proved the root and its replies still stood ordinary: {body}"
    );
    for held in messages.iter().take(4).chain(&messages[95..98]) {
        assert!(
            !body.to_string().contains(held.id.as_str()),
            "a weekly row stands somewhere in the answer, context included: {body}"
        );
    }
    let trace = group(&body, TRACE).expect("the transcript group");
    assert_eq!(
        trace["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|held| held["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        messages[92..95]
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "a transcript isn't infrastructure and keeps its whole day: {trace}"
    );
    assert!(trace["messages"][0]["system"].is_null(), "{trace}");
    let text = rendered(&body);
    assert!(
        text.contains("DONE 1 · UNREAD 4 · 1 noise hidden"),
        "a default recap carries no system count of nothing: {text}"
    );
    assert!(!text.contains("SYSTEM"), "{text}");
    assert!(!text.contains("ENVELOPE-MARKER"), "{text}");

    let (app, messages) = system_harness().await;
    let (status, body) = call(
        &app,
        "GET",
        &format!("{}&include_system=true", window_path()),
        Some(READ_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Three sides that don't overlap. Unread is the hidden answer's four,
    // because showing infrastructure mustn't invent a backlog, and Done
    // is still the one row the owner marked, legacy mark notwithstanding.
    assert_eq!(
        body["counts"],
        json!({ "done": 1, "unread": 4, "noise": 1, "system": 3 }),
        "{body}"
    );
    assert_eq!(
        body["groups"].as_array().expect("groups").len(),
        4,
        "{body}"
    );
    let weekly = group(&body, WEEKLY).expect("the weekly group");
    assert_eq!(weekly["hidden_before"], json!(1), "{weekly}");
    let context = weekly["context"].as_array().expect("context");
    assert_eq!(
        context
            .iter()
            .map(|held| held["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        messages[..3]
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "the root and its first two replies: {weekly}"
    );
    let in_window = weekly["messages"].as_array().expect("messages");
    assert_eq!(
        in_window
            .iter()
            .map(|held| held["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        messages[95..98]
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "the exchange whole, its Working… included: {weekly}"
    );
    for held in context.iter().chain(in_window) {
        assert_eq!(
            held["system"]["kind"],
            json!("glossary_definitions"),
            "an opening row is stamped from the same view as the window: {held}"
        );
        assert_eq!(
            held["done"],
            json!(false),
            "system traffic takes no read state, whatever a legacy mark says: {held}"
        );
    }
    let trace = group(&body, TRACE).expect("the transcript group");
    assert_eq!(trace["messages"].as_array().expect("messages").len(), 3);

    let text = rendered(&body);
    assert!(
        text.contains("DONE 1 · UNREAD 4 · SYSTEM 3 · 1 noise hidden"),
        "{text}"
    );
    assert_eq!(
        text.matches("CONTEXT · SYSTEM").count(),
        3,
        "an opening keeps both facts, since where a row stands and what it is differ: {text}"
    );
    assert_eq!(
        text.matches("SYSTEM · #").count(),
        6,
        "three context rows and three in-window rows, each labelled once: {text}"
    );
    assert_eq!(
        text.matches("· UNREAD ·").count(),
        4,
        "the trace and the unread standalone, and nothing else: {text}"
    );
    assert_eq!(text.matches("· DONE ·").count(), 1, "{text}");
    assert!(text.contains("ENVELOPE-MARKER"), "{text}");
    assert!(text.contains("1 earlier replies hidden"), "{text}");
}

#[tokio::test]
async fn hidden_infrastructure_cant_truncate_a_recap_it_isnt_shown_in() {
    // `#3468`. The window's ceiling is judged against the rows this reader
    // may see, so a hundred and fifty weekly replies over nineteen hundred
    // ordinary rows don't cut a default recap short. The same window asked
    // to show them really does pass two thousand, and says so: only the
    // flag changed, which is what keeps the hidden answer from passing
    // because the ceiling simply never bites in this fixture.
    let (mut state, _discord, _store) = testing::state_with_store();
    let backend = Arc::new(RecapBackend::default());
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let mut messages = vec![message(
        6,
        1,
        "vibe-talk",
        &title,
        Some((WEEKLY, true)),
        false,
    )];
    messages.extend(
        (0..1_900_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
    );
    messages.extend((0..150_u64).map(|i| {
        message(
            12,
            i,
            "coding agent",
            &format!("Definition answer {i}"),
            Some((WEEKLY, false)),
            false,
        )
    }));
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["counts"],
        json!({ "done": 0, "unread": 1900, "noise": 0, "system": 0 })
    );
    assert!(
        body.get("truncated").is_none(),
        "2,050 raw rows truncated a window showing 1,900 of them"
    );
    assert!(group(&body, WEEKLY).is_none());

    let (status, body) = call(
        &app,
        "GET",
        &format!("{}&include_system=true", window_path()),
        Some(READ_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["counts"],
        json!({ "done": 0, "unread": 1900, "noise": 0, "system": 150 }),
        "unread doesn't move when the exchange is shown"
    );
    assert_eq!(body["truncated"], json!(true), "the ceiling really bites");
    let weekly = group(&body, WEEKLY).expect("the weekly group");
    assert_eq!(weekly["messages"].as_array().expect("messages").len(), 150);
    assert_eq!(
        weekly["context"].as_array().expect("context").len(),
        1,
        "the pre-window root alone: {weekly}"
    );
}

#[tokio::test]
async fn a_thread_past_the_opening_bound_says_so_even_when_an_opening_hides_another() {
    // `#3468`. Twenty-six candidates stand in the window and the openings
    // bound is twenty-five, so the last ordinary thread's opening is never
    // fetched. The first opening is the one that proves the weekly root —
    // a hundred rows put that root just below the flat walk's only page, as
    // in `system_fixtures` — and hiding its thread moves the thread past
    // the bound back to twenty-fifth of the visible ones. There's no second
    // round of openings for the slot that frees up, since the bound is on
    // requests, but the answer still owes the reader the truncation: by
    // position alone this group claimed nothing at all about an opening
    // nobody read.
    let (mut state, _discord, _store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let backend = Arc::new(RecapBackend::default());
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let ordinary: Vec<String> = (1..=25).map(|i| format!("thread-{i:02}")).collect();
    let mut messages = vec![message(
        6,
        1,
        "vibe-talk",
        &title,
        Some((WEEKLY, true)),
        false,
    )];
    messages.extend((1..=25_u64).zip(&ordinary).map(|(i, thread)| {
        message(
            7,
            i,
            "ada",
            &format!("ordinary root {i}"),
            Some((thread.as_str(), true)),
            false,
        )
    }));
    messages.extend((0..48_u64).map(|i| {
        message(
            9,
            100 + i,
            "ada",
            &format!("ordinary before the window {i}"),
            None,
            false,
        )
    }));
    messages.push(message(
        10,
        1,
        "vibe-talk",
        "Definition request in the window: what does sweep mean?",
        Some((WEEKLY, false)),
        false,
    ));
    messages.extend((1..=25_u64).zip(&ordinary).map(|(i, thread)| {
        message(
            11,
            i,
            "ada",
            &format!("ordinary work in thread {i}"),
            Some((thread.as_str(), false)),
            false,
        )
    }));
    assert_eq!(messages.len(), 100);
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counts"],
        json!({ "done": 0, "unread": 25, "noise": 0, "system": 0 }),
        "{body}"
    );
    assert!(group(&body, WEEKLY).is_none(), "{body}");
    assert_eq!(body["groups"].as_array().expect("groups").len(), 25);
    // The twenty-four whose openings were read keep what their walks
    // proved, or a fix that called every opening truncated would pass.
    for thread in &ordinary[..24] {
        let held = group(&body, thread).unwrap_or_else(|| panic!("{thread}: {body}"));
        assert_eq!(
            held["context"].as_array().expect("context").len(),
            1,
            "{thread} lost the opening that was read: {held}"
        );
        assert!(held.get("context_truncated").is_none(), "{held}");
        assert_eq!(held["hidden_before"], json!(0), "{held}");
    }
    let last = group(&body, &ordinary[24]).expect("the thread past the bound");
    assert!(last.get("context").is_none(), "{last}");
    assert!(last.get("hidden_before").is_none(), "{last}");
    assert_eq!(
        last["context_truncated"],
        json!(true),
        "the opening nobody fetched wasn't said, once hiding the weekly thread moved \
         this thread back inside the bound: {last}"
    );
    let text = rendered(&body);
    assert_eq!(
        text.matches("Thread opening could not be read whole.")
            .count(),
        1,
        "{text}"
    );

    // Shown, the weekly thread keeps its opening and the thread past the
    // bound is truncated for the plainer reason, which is what keeps the
    // hidden answer from passing because nothing here was ever read.
    let (status, body) = call(
        &app,
        "GET",
        &format!("{}&include_system=true", window_path()),
        Some(READ_TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counts"],
        json!({ "done": 0, "unread": 25, "noise": 0, "system": 1 }),
        "{body}"
    );
    assert_eq!(body["groups"].as_array().expect("groups").len(), 26);
    let weekly = group(&body, WEEKLY).expect("the weekly group");
    assert_eq!(weekly["context"].as_array().expect("context").len(), 1);
    assert!(weekly.get("context_truncated").is_none(), "{weekly}");
    let last = group(&body, &ordinary[24]).expect("the thread past the bound");
    assert_eq!(last["context_truncated"], json!(true), "{last}");
}
