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

/// A backend for the sweep's own bounds (`#3468`): it lists its threads,
/// records every timeline request, and may answer the list and each
/// thread in pages far smaller than the limit, as a provider may. Small
/// pages are what make a fifty-page bound cheap to reach, and the request
/// log is what tells a sweep that stopped from a final cut that merely
/// hid the overshoot. A title in `titles` stands only in that thread's
/// summary, as a Discord forum holds its name apart from the root's text;
/// the switches below it refuse or strand one view at a time, and
/// `no_thread_timelines` refuses them all while its own page read answers.
#[derive(Default)]
struct SweepBackend {
    messages: Mutex<Vec<Message>>,
    requests: Mutex<Vec<String>>,
    flat_roots_only: bool,
    no_list: bool,
    refuse_thread: Option<String>,
    small_pages: Option<usize>,
    titles: std::collections::BTreeMap<String, String>,
    empty_flat: bool,
    refuse_list: bool,
    list_without_cursor: bool,
    no_thread_timelines: bool,
}

#[async_trait::async_trait]
impl ChatClient for SweepBackend {
    fn provider_name(&self) -> &str {
        "Sweep Test"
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
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        // Only the backend with no thread timelines answers its page
        // read, which is the walk a refused flat view falls back to.
        // Cursors are exclusive snowflakes, as Discord's are.
        if !self.no_thread_timelines {
            return Ok(vec![]);
        }
        let mut all = self.messages.lock().expect("messages").clone();
        all.sort_by_key(|held| held.id.numeric());
        let id = |held: &Message| held.id.numeric().unwrap_or(0);
        if let Some(after) = after.and_then(MessageId::numeric) {
            all.retain(|held| id(held) > after);
            all.truncate(usize::from(limit.max(1)));
            return Ok(all);
        }
        if let Some(before) = before.and_then(MessageId::numeric) {
            all.retain(|held| id(held) < before);
        }
        let start = all.len().saturating_sub(usize::from(limit.max(1)));
        Ok(all[start..].to_vec())
    }
    async fn fetch_timeline(
        &self,
        _channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        self.requests
            .lock()
            .expect("requests")
            .push(match request.view {
                TimelineView::Thread => {
                    format!("thread:{}", request.thread_id.as_deref().unwrap_or(""))
                }
                view => format!("{view:?}").to_lowercase(),
            });
        if self.no_thread_timelines {
            return Err(ChatError::Refused("no thread timelines".to_owned()));
        }
        if request.view == TimelineView::Threads && self.refuse_list {
            return Err(ChatError::Refused("the list is refused".to_owned()));
        }
        if request.view == TimelineView::Flat && self.empty_flat {
            return Ok(TimelinePage {
                has_threads: true,
                has_more: true,
                next_before: Some("stuck".to_owned()),
                ..TimelinePage::default()
            });
        }
        if request.view == TimelineView::Thread
            && self.refuse_thread.as_deref() == request.thread_id.as_deref()
        {
            return Err(ChatError::Refused("that thread is refused".to_owned()));
        }
        let all = self.messages.lock().expect("messages").clone();
        let limit = usize::from(request.limit.max(1));
        let paginate = |source: Vec<Message>, limit: usize| {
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
                    .filter(|held| {
                        !self.flat_roots_only
                            || held.thread.as_ref().is_none_or(|thread| thread.is_root)
                    })
                    .collect(),
                limit,
            )),
            TimelineView::Thread => {
                let thread = request.thread_id.as_deref().unwrap_or("");
                Ok(paginate(
                    all.into_iter()
                        .filter(|held| held.thread.as_ref().is_some_and(|held| held.id == thread))
                        .collect(),
                    self.small_pages.unwrap_or(limit).min(limit),
                ))
            }
            TimelineView::Threads if !self.no_list => {
                let mut latest: std::collections::BTreeMap<String, Message> =
                    std::collections::BTreeMap::new();
                for held in &all {
                    if let Some(thread) = &held.thread {
                        latest
                            .entry(thread.id.clone())
                            .and_modify(|kept: &mut Message| {
                                // The snowflake's instant, since the fixture's
                                // timestamp string is only hour-exact and a
                                // thread's activity has to be able to differ
                                // inside an hour.
                                if (held.created_ms(), held.id.numeric())
                                    > (kept.created_ms(), kept.id.numeric())
                                {
                                    *kept = held.clone();
                                }
                            })
                            .or_insert_with(|| held.clone());
                    }
                }
                let threads: Vec<_> = latest
                    .into_iter()
                    .map(|(id, held)| vibe_talk::threads::ThreadSummary {
                        class: None,
                        system: None,
                        title: self.titles.get(&id).cloned().unwrap_or_default(),
                        id,
                        root: None,
                        reply_count: None,
                        reply_count_exact: false,
                        updated_at: held
                            .created_ms()
                            .map(vibe_talk::clock::iso_from_ms)
                            .unwrap_or_else(|| held.timestamp.clone()),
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
                // The cursor is how many summaries earlier pages returned.
                let start: usize = request
                    .before
                    .as_deref()
                    .and_then(|cursor| cursor.parse().ok())
                    .unwrap_or(0);
                let limit = self.small_pages.unwrap_or(limit).min(limit);
                let end = (start + limit).min(threads.len());
                Ok(TimelinePage {
                    threads: threads[start.min(end)..end].to_vec(),
                    has_threads: true,
                    has_more: self.list_without_cursor || end < threads.len(),
                    next_before: (!self.list_without_cursor && end < threads.len())
                        .then(|| end.to_string()),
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
    assert!(
        body.get("truncated").is_none(),
        "a channel with no replies to lose answered as though rows may be missing: {body}"
    );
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
    // The newest 2,000 the recap may carry: the exchange whole, and the
    // fifty oldest ordinary rows cut, since showing infrastructure makes
    // it spend the ceiling where it stands.
    assert_eq!(
        body["counts"],
        json!({ "done": 0, "unread": 1850, "noise": 0, "system": 150 }),
        "one recap carried past its documented ceiling"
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

// --- the 2,000 recap cap (`#3468`) ------------------------------------------------------------
//
// `MAX_RECAP_MESSAGES` is the most in-window messages one recap carries,
// `truncated` says when the bound cut the window, and the cap is judged
// against the rows this reader may see, so hidden infrastructure can't
// truncate a window it isn't in. None of these fixtures carries a
// placeholder, so the rows the cap counts and the in-window messages the
// groups list are the same set.

/// The in-window messages a recap actually carries, context excluded.
fn carried_messages(body: &Value) -> usize {
    body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|group| group["messages"].as_array().expect("messages").len())
        .sum()
}

#[tokio::test]
async fn a_recap_exhausted_at_exactly_the_ceiling_isnt_truncated() {
    // One pre-window row and exactly 2,000 ordinary in-window ones, nothing
    // threaded. Pages of 99 from the newest: twenty pages hold 1,980, and
    // the twenty-first brings the last 20 in-window rows beside the
    // pre-window one, with `has_more: false`. That page proves the window
    // whole twice over — the timeline is exhausted and its oldest row
    // predates `since_ms` — so the bound cut nothing.
    let (mut state, _discord, _store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let backend = Arc::new(RecapBackend::default());
    let mut messages = vec![message(9, 1, "ada", "before the window", None, false)];
    messages.extend(
        (0..2_000_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
    );
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        carried_messages(&body),
        2_000,
        "the whole window stands in the answer"
    );
    assert_eq!(body["counts"]["unread"], json!(2_000));
    assert!(
        body.get("truncated").is_none(),
        "a window the provider exhausted at exactly 2,000, pre-window row \
         included, was reported truncated: counts={} truncated={:?}",
        body["counts"],
        body.get("truncated")
    );
}

#[tokio::test]
async fn the_recap_thread_sweep_carries_at_most_the_ceiling() {
    // Twenty in-window roots with 150 replies each (3,020 in-window rows),
    // on the backend whose flat timeline carries roots alone and whose
    // thread list names every active thread. The flat walk holds the 20
    // roots; each swept thread then adds its replies. The answer may carry
    // at most the documented 2,000, and it must say the bound cut the
    // window, since 1,020 in-window rows can't stand in it. Twenty threads
    // put any overshoot far past one 99-row page, so page granularity isn't
    // an explanation the arithmetic leaves open. The request log is the
    // assertion that earns the name, though: the final cut would carry
    // 2,000 however far the sweep read, so only the threads nobody asked
    // for prove the sweep itself stopped. The list answers its page
    // oldest first, as the timeline contract has it, and thread 19 was
    // active last — its replies sit 19 milliseconds after thread 0's, in
    // the snowflake's own bits — so the log also says which end the sweep
    // spent the ceiling on.
    let (mut state, _discord, _store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let backend = Arc::new(SweepBackend {
        flat_roots_only: true,
        ..SweepBackend::default()
    });
    let threads: Vec<String> = (0..20).map(|i| format!("cap-thread-{i:02}")).collect();
    let mut messages: Vec<Message> = (0..20_u64)
        .zip(&threads)
        .map(|(t, thread)| {
            message(
                10,
                t,
                "ada",
                &format!("ordinary root {t}"),
                Some((thread.as_str(), true)),
                false,
            )
        })
        .collect();
    for (t, thread) in (0..20_u64).zip(&threads) {
        messages.extend((0..150_u64).map(|r| {
            message(
                11,
                // A snowflake's millisecond sits above 22 bits, so this
                // puts thread t's activity t milliseconds into the hour.
                t * (1 << 22) + r,
                "ada",
                &format!("ordinary work {t}/{r}"),
                Some((thread.as_str(), false)),
                false,
            )
        }));
    }
    assert_eq!(messages.len(), 3_020);
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(Arc::clone(&backend) as Arc<dyn ChatClient>);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    let carried = carried_messages(&body);
    let per_group: Vec<usize> = body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|group| group["messages"].as_array().expect("messages").len())
        .collect();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["counts"]["unread"],
        json!(carried),
        "no placeholders or system rows stand between the cap and the groups"
    );
    assert_eq!(
        body["truncated"],
        json!(true),
        "3,020 in-window rows can't all stand in a 2,000 recap"
    );
    assert!(
        carried <= 2_000,
        "one recap carried {carried} in-window messages, past the documented \
         most of 2,000 (per_group={per_group:?})"
    );
    // Thirteen threads bring the window to 1,970, and the fourteenth's
    // first page of 99 takes it past the ceiling. Nothing after that
    // thread may be asked for; every root stands in the window, so no
    // context opening reads a thread either. The fourteen are the newest
    // ones (`#3468` review): sweeping in list order spent the ceiling on
    // the oldest thread of the newest page and never asked for threads
    // 14 to 19, so a truncated recap skipped the newest work it was
    // meant to be catching the reader up on.
    let requests = backend.requests.lock().expect("requests").clone();
    let swept: std::collections::HashSet<&str> = requests
        .iter()
        .filter_map(|request| request.strip_prefix("thread:"))
        .collect();
    assert_eq!(
        swept.len(),
        14,
        "the sweep read on past the ceiling: {requests:?}"
    );
    for thread in &threads[6..] {
        assert!(
            swept.contains(thread.as_str()),
            "{thread} was active after threads the sweep read, and nobody asked for it: \
             {requests:?}"
        );
    }
    for thread in &threads[..6] {
        assert!(
            !swept.contains(thread.as_str()),
            "{thread} was read after the ceiling was passed: {requests:?}"
        );
    }
}

#[tokio::test]
async fn hidden_replies_an_opening_proves_dont_truncate_a_recap_with_room() {
    // The hidden-infrastructure fixture above, fifty rows further out.
    // There 1,900 ordinary rows beside 150 weekly replies and the root make
    // 2,051, so the page that crosses 2,000 is also the page that reaches
    // the root and teaches the classification before the cap is judged, and
    // the fixture can't tell whether hidden rows spend the cap. Here 1,950
    // ordinary rows make 2,101: twenty-one pages of 99 hold 2,079 in-window
    // rows — the 150 weekly replies newest among them, still unclassed,
    // because the root stands with the 22 rows no page has reached — and
    // only the thread's opening proves the root. The walk then keeps going,
    // because the hidden replies freed room the ordinary rows below them
    // fit in.
    let (mut state, _discord, _store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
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
        (0..1_950_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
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
    assert_eq!(messages.len(), 2_101);
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    let carried = carried_messages(&body);
    let contents: std::collections::HashSet<&str> = body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|group| group["messages"].as_array().expect("messages"))
        .filter_map(|held| held["content"].as_str())
        .collect();
    let missing = (0..1_950_u64)
        .filter(|i| !contents.contains(format!("ordinary work {i}").as_str()))
        .count();
    assert_eq!(status, StatusCode::OK);
    assert!(
        group(&body, WEEKLY).is_none(),
        "the opening proved the root, so the exchange isn't in this window"
    );
    assert_eq!(
        carried, 1_950,
        "hidden replies the opening later removed kept ordinary rows out of \
         a window with room for all of them (ordinary_missing={missing})"
    );
    assert_eq!(body["counts"]["unread"], json!(1_950));
    assert!(
        body.get("truncated").is_none(),
        "hidden infrastructure truncated a window it isn't in: counts={} truncated={:?}",
        body["counts"],
        body.get("truncated")
    );
}

/// One fresh server over a [`SweepBackend`] holding `messages`.
fn sweep_app(backend: SweepBackend, messages: Vec<Message>) -> (axum::Router, Arc<SweepBackend>) {
    let (mut state, _discord, _store) = testing::state_with_store();
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let backend = Arc::new(backend);
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(Arc::clone(&backend) as Arc<dyn ChatClient>);
    (vibe_talk::http::router(state), backend)
}

#[tokio::test]
async fn a_threaded_recap_exhausted_at_exactly_the_ceiling_isnt_truncated() {
    // `#3468`. The flat walk proves this window whole at exactly 2,000 —
    // 1,850 standalone rows and 150 replies in one thread, its root
    // before the window — and the sweep that follows must not undo the
    // proof. The thread's first swept page holds duplicates alone, with
    // more behind it, so a sweep that stopped on reaching the ceiling
    // called the answer truncated for rows it already had. Reading on
    // reaches the root and confirms there's nothing else.
    let mut messages = vec![message(
        6,
        1,
        "ada",
        "ordinary root",
        Some(("ceiling-thread", true)),
        false,
    )];
    messages.extend(
        (0..1_850_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
    );
    messages.extend((0..150_u64).map(|i| {
        message(
            12,
            i,
            "ada",
            &format!("threaded work {i}"),
            Some(("ceiling-thread", false)),
            false,
        )
    }));
    let (app, backend) = sweep_app(SweepBackend::default(), messages);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(carried_messages(&body), 2_000, "the whole window stands");
    assert_eq!(body["counts"]["unread"], json!(2_000));
    assert!(
        body.get("truncated").is_none(),
        "duplicates under a full window truncated it: counts={} truncated={:?} requests={:?}",
        body["counts"],
        body.get("truncated"),
        backend.requests.lock().expect("requests")
    );
}

#[tokio::test]
async fn every_sweep_bound_and_refusal_says_the_window_may_be_missing_rows() {
    // `#3468`, on a flat timeline that carries roots alone, which is where
    // the sweep is the only read that can find a reply. Each shape ends a
    // different way, and each used to end silently.
    let roots_only = |small_pages| SweepBackend {
        flat_roots_only: true,
        small_pages,
        ..SweepBackend::default()
    };

    // A thread list that spends its fifty pages one summary at a time.
    // The roots all stand in the window, so nothing is unplaced and the
    // list's bound is the only thing that can say `truncated` here.
    let threads: Vec<String> = (0..60).map(|i| format!("listed-{i:02}")).collect();
    let mut messages: Vec<Message> = (0..60_u64)
        .zip(&threads)
        .map(|(t, thread)| {
            message(
                11,
                t,
                "ada",
                &format!("root {t}"),
                Some((thread, true)),
                false,
            )
        })
        .collect();
    messages.extend((0..60_u64).zip(&threads).map(|(t, thread)| {
        message(
            12,
            t,
            "ada",
            &format!("reply {t}"),
            Some((thread, false)),
            false,
        )
    }));
    let (app, _backend) = sweep_app(roots_only(Some(1)), messages);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        carried_messages(&body),
        110,
        "every root, and the replies of the fifty threads the list reached"
    );
    assert_eq!(
        body["truncated"],
        json!(true),
        "a list that spent its page bound answered as though it were whole"
    );

    // One thread that spends its fifty pages on replies after the
    // window. Its in-window reply stands below all of them, so the bound
    // really did lose a row the answer should have named.
    let mut messages = vec![
        message(11, 0, "ada", "root", Some(("long-thread", true)), false),
        message(
            12,
            0,
            "ada",
            "in-window reply",
            Some(("long-thread", false)),
            false,
        ),
    ];
    messages.extend((0..60_u64).map(|i| {
        message(
            30,
            i,
            "ada",
            &format!("after the window {i}"),
            Some(("long-thread", false)),
            false,
        )
    }));
    let (app, _backend) = sweep_app(roots_only(Some(1)), messages);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(carried_messages(&body), 1, "{body}");
    assert_eq!(
        body["truncated"],
        json!(true),
        "a thread that spent its page bound answered as though it were whole: {body}"
    );

    // A listed thread the provider refuses, beside the same channel
    // unrefused, so the refusal is the only difference between them.
    let messages = vec![
        message(11, 0, "ada", "root", Some(("refused-thread", true)), false),
        message(
            12,
            0,
            "ada",
            "in-window reply",
            Some(("refused-thread", false)),
            false,
        ),
    ];
    let (app, _backend) = sweep_app(
        SweepBackend {
            refuse_thread: Some("refused-thread".to_owned()),
            ..roots_only(None)
        },
        messages.clone(),
    );
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(carried_messages(&body), 1, "{body}");
    assert_eq!(
        body["truncated"],
        json!(true),
        "a refused thread answered as though its replies didn't exist: {body}"
    );
    let (app, _backend) = sweep_app(roots_only(None), messages);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(carried_messages(&body), 2, "{body}");
    assert!(body.get("truncated").is_none(), "{body}");
}

#[tokio::test]
async fn unplaced_replies_dont_stand_in_an_exact_looking_recap() {
    // `#3468`. The replies stay, because a recap isn't a count, but the
    // counts beside them may include infrastructure nobody could place.
    // Both shapes keep every root below the flat walk's only page and list
    // no threads, so an opening really is the only read that could place
    // a reply and the sweep can't rescue either answer.
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let mut weekly = vec![message(
        6,
        1,
        "vibe-talk",
        &title,
        Some((WEEKLY, true)),
        false,
    )];
    weekly.extend(
        (0..97_u64).map(|i| message(9, i, "ada", &format!("before the window {i}"), None, false)),
    );
    weekly.push(message(
        11,
        0,
        "coding agent",
        "Definition answer in the window",
        Some((WEEKLY, false)),
        false,
    ));
    weekly.push(message(12, 0, "ada", "ordinary work", None, false));
    assert_eq!(weekly.len(), 100);
    let unlisted = |refuse_thread| SweepBackend {
        no_list: true,
        refuse_thread,
        ..SweepBackend::default()
    };

    // Refused, the weekly reply counts as unread work. That's the claim
    // `truncated` has to qualify, where the group's own
    // `context_truncated` left the top-level counts looking exact.
    let (app, _backend) = sweep_app(unlisted(Some(WEEKLY.to_owned())), weekly.clone());
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["counts"]["unread"], json!(2), "{body}");
    assert_eq!(
        group(&body, WEEKLY).expect("the reply still stands")["context_truncated"],
        json!(true),
        "{body}"
    );
    assert_eq!(
        body["truncated"],
        json!(true),
        "a refused weekly thread stood under exact counts: {body}"
    );
    // Unrefused, the opening proves the root and the answer is exact
    // again, which is what keeps the assertion above from passing on a
    // recap that calls every opening truncated.
    let (app, _backend) = sweep_app(unlisted(None), weekly);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["counts"]["unread"], json!(1), "{body}");
    assert!(group(&body, WEEKLY).is_none(), "{body}");
    assert!(body.get("truncated").is_none(), "{body}");

    // Twenty-six threads whose roots no flat page reached, against an
    // opening bound of twenty-five. The last one's reply may be anything.
    let threads: Vec<String> = (0..26).map(|i| format!("unplaced-{i:02}")).collect();
    let mut messages: Vec<Message> = (0..26_u64)
        .zip(&threads)
        .map(|(t, thread)| {
            message(
                6,
                t,
                "ada",
                &format!("ordinary root {t}"),
                Some((thread, true)),
                false,
            )
        })
        .collect();
    messages.extend(
        (0..73_u64).map(|i| message(9, i, "ada", &format!("before the window {i}"), None, false)),
    );
    messages.extend((0..26_u64).zip(&threads).map(|(t, thread)| {
        message(
            11,
            t,
            "ada",
            &format!("work in thread {t}"),
            Some((thread, false)),
            false,
        )
    }));
    let (app, _backend) = sweep_app(unlisted(None), messages);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["counts"]["unread"], json!(26), "{body}");
    assert_eq!(
        body["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .filter(|group| group["context_truncated"] == json!(true))
            .count(),
        1,
        "{body}"
    );
    assert_eq!(
        body["truncated"],
        json!(true),
        "a thread past the opening bound stood under exact counts: {body}"
    );
}

/// The weekly name held apart from its root, as a Discord forum holds it.
fn forum_titles() -> std::collections::BTreeMap<String, String> {
    [(
        WEEKLY.to_owned(),
        vibe_talk::system_threads::glossary_definition_title("2026-09-20"),
    )]
    .into_iter()
    .collect()
}

#[tokio::test]
async fn a_forum_name_read_in_the_same_recap_doesnt_spend_the_cap() {
    // `#3468` delta review. The hidden-replies fixture above with the
    // title moved off the root into the provider's thread name, which is
    // where a Discord forum keeps it: 1,950 ordinary rows, a pre-window
    // root with ordinary text, and 150 weekly replies newest. An opening
    // can't help here, because reaching that root proves only where the
    // replies stand, so a walk that read the list after the ceiling
    // stopped it hid 150 rows and never went back for the 21 ordinary
    // ones below them. The reader may see 1,950, comfortably inside the
    // cap, and the summary arrives in the same request either way.
    let mut messages = vec![message(
        6,
        1,
        "vibe-talk",
        "what do these words mean?",
        Some((WEEKLY, true)),
        false,
    )];
    messages.extend(
        (0..1_950_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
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
    assert_eq!(messages.len(), 2_101);
    let (app, _backend) = sweep_app(
        SweepBackend {
            titles: forum_titles(),
            ..SweepBackend::default()
        },
        messages,
    );

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    let contents: std::collections::HashSet<&str> = body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|group| group["messages"].as_array().expect("messages"))
        .filter_map(|held| held["content"].as_str())
        .collect();
    let missing = (0..1_950_u64)
        .filter(|i| !contents.contains(format!("ordinary work {i}").as_str()))
        .count();
    assert_eq!(status, StatusCode::OK);
    assert!(
        group(&body, WEEKLY).is_none(),
        "the summary in the same request classed the thread"
    );
    assert_eq!(
        carried_messages(&body),
        1_950,
        "hidden forum replies spent the cap and kept ordinary rows out of a window with \
         room for all of them (ordinary_missing={missing})"
    );
    assert_eq!(body["counts"]["unread"], json!(1_950));
    assert!(
        body.get("truncated").is_none(),
        "hidden infrastructure truncated a window it isn't in: counts={} truncated={:?}",
        body["counts"],
        body.get("truncated")
    );
}

#[tokio::test]
async fn a_forum_thread_the_owner_joined_surfaces_from_the_walk_itself() {
    // `#3468` delta review, the shape hiding earlier could plausibly
    // have hurt. The list names the weekly thread before any message is
    // read, while the owner's reply stands at the window's start, below
    // 1,950 ordinary rows and 149 envelopes: the flat walk meets it only
    // at the end, and only because the hidden envelopes weren't spending
    // the cap on the way down. Surfacing over everything seen so far then
    // makes the thread ordinary, so its rows count and the ceiling cuts
    // a window that really holds 2,099 visible rows. Had the thread
    // stayed hidden, 1,950 rows would have come back whole.
    const OWNER: &str = "2000000000000000001";
    let text = testing::config_toml().replace(
        "[discord]\n",
        &format!("[discord]\nowner_user_id = \"{OWNER}\"\n"),
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    assert!(
        !state.message_cache.cache_open(),
        "the upstream walk is what's under test here"
    );
    let mut owner_reply = message(
        10,
        0,
        "ada",
        "thanks, that works for me",
        Some((WEEKLY, false)),
        false,
    );
    owner_reply.author_id = UserId(OWNER.to_owned());
    let mut messages = vec![
        message(
            6,
            1,
            "vibe-talk",
            "what do these words mean?",
            Some((WEEKLY, true)),
            false,
        ),
        owner_reply,
    ];
    messages.extend(
        (0..1_950_u64).map(|i| message(11, i, "ada", &format!("ordinary work {i}"), None, false)),
    );
    messages.extend((0..149_u64).map(|i| {
        message(
            12,
            i,
            "coding agent",
            &format!("Definition answer {i}"),
            Some((WEEKLY, false)),
            false,
        )
    }));
    let backend = Arc::new(SweepBackend {
        titles: forum_titles(),
        ..SweepBackend::default()
    });
    *backend.messages.lock().expect("messages") = messages;
    state.replace_chat(backend);
    let app = vibe_talk::http::router(state);

    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    let weekly = group(&body, WEEKLY).expect("the owner's reply surfaced the thread");
    assert!(
        weekly["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|held| held.get("system").is_none()),
        "a surfaced thread is ordinary, not shown infrastructure: {weekly}"
    );
    assert_eq!(carried_messages(&body), 2_000);
    assert_eq!(
        body["truncated"],
        json!(true),
        "2,099 visible rows can't all stand in a 2,000 recap: counts={}",
        body["counts"]
    );
}

#[tokio::test]
async fn an_empty_flat_page_claiming_more_is_truncated() {
    // `#3468` delta review. An empty page gives the walk no row to
    // advance past, so it stops there whatever the cursor says — but a
    // page claiming more behind it hasn't proved the channel exhausted,
    // and the recap it answered looked exact while holding nothing.
    let (app, _backend) = sweep_app(
        SweepBackend {
            empty_flat: true,
            ..SweepBackend::default()
        },
        Vec::new(),
    );
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(carried_messages(&body), 0, "{body}");
    assert_eq!(
        body["truncated"],
        json!(true),
        "an empty page with has_more=true posed as an exhausted channel: {body}"
    );

    // The same channel answering honestly is whole, which is what keeps
    // the assertion above from passing on a walk that calls every empty
    // window truncated.
    let (app, _backend) = sweep_app(SweepBackend::default(), Vec::new());
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("truncated").is_none(), "{body}");
}

#[tokio::test]
async fn a_thread_list_that_cant_finish_says_so_unless_nothing_can_be_lost() {
    // `#3468` delta review. The list is read before the flat view now,
    // so its first-page refusal has to wait for that walk: beside a flat
    // view that answered, replies nobody named may be missing, while a
    // backend with no thread timelines at all holds its whole window in
    // the page walk. A list that claims more without a cursor is the
    // third way it can end short.
    let threaded = vec![
        message(11, 0, "ada", "root", Some(("listed-thread", true)), false),
        message(
            12,
            0,
            "ada",
            "in-window reply",
            Some(("listed-thread", false)),
            false,
        ),
    ];
    let roots_only = |backend: SweepBackend| SweepBackend {
        flat_roots_only: true,
        ..backend
    };

    // Roots alone in the flat timeline, and the list refused: the reply
    // really is missing, and only the refusal can say so.
    let (app, _backend) = sweep_app(
        roots_only(SweepBackend {
            refuse_list: true,
            ..SweepBackend::default()
        }),
        threaded.clone(),
    );
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(carried_messages(&body), 1, "{body}");
    assert_eq!(
        body["truncated"],
        json!(true),
        "a refused list beside a working flat view answered as whole: {body}"
    );

    // A list claiming threads behind it while offering no way to reach
    // them. The thread it named is still swept, so the doubt is the only
    // difference from the control.
    let (app, _backend) = sweep_app(
        roots_only(SweepBackend {
            list_without_cursor: true,
            ..SweepBackend::default()
        }),
        threaded.clone(),
    );
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(carried_messages(&body), 2, "{body}");
    assert_eq!(
        body["truncated"],
        json!(true),
        "a list with more behind it and no cursor answered as whole: {body}"
    );
    let (app, _backend) = sweep_app(roots_only(SweepBackend::default()), threaded);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(carried_messages(&body), 2, "{body}");
    assert!(body.get("truncated").is_none(), "{body}");

    // Both views refused, so the page walk's own messages are the whole
    // window and nothing is owed a truncation note.
    let (app, _backend) = sweep_app(
        SweepBackend {
            no_thread_timelines: true,
            ..SweepBackend::default()
        },
        vec![
            message(11, 0, "ada", "fallback one", None, false),
            message(12, 0, "ada", "fallback two", None, false),
        ],
    );
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(carried_messages(&body), 2, "{body}");
    assert!(
        body.get("truncated").is_none(),
        "a backend with no thread timelines has no replies to lose: {body}"
    );
}

#[tokio::test]
async fn a_placeholder_root_names_and_dates_its_thread_without_standing_in_it() {
    // `#3468` review. The opening dropped placeholders before choosing a
    // root, so a thread whose root was a `Working…` became its first
    // reply: the group started an hour late, lost the root's chosen name,
    // and counted one earlier reply too few. The placeholder still isn't
    // listed, in an opening any more than in the window.
    let mut root = message(
        6,
        1,
        "coding agent",
        "Working…",
        Some(("placeholder-thread", true)),
        true,
    );
    root.thread.as_mut().expect("thread").display_name = Some("The placeholder thread".to_owned());
    let messages = vec![
        root,
        message(
            7,
            2,
            "ada",
            "first real reply",
            Some(("placeholder-thread", false)),
            false,
        ),
        message(
            8,
            3,
            "ada",
            "second real reply",
            Some(("placeholder-thread", false)),
            false,
        ),
        message(
            9,
            4,
            "ada",
            "third real reply",
            Some(("placeholder-thread", false)),
            false,
        ),
        message(
            11,
            5,
            "ada",
            "in-window reply",
            Some(("placeholder-thread", false)),
            false,
        ),
    ];
    let (app, _backend) = sweep_app(SweepBackend::default(), messages);
    let (status, body) = call(&app, "GET", &window_path(), Some(READ_TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread = group(&body, "placeholder-thread").expect("the thread's group");
    assert_eq!(
        thread["thread_started_ms"],
        json!(base_ms() + 6 * HOUR),
        "the first reply stood in for the root: {thread}"
    );
    assert_eq!(thread["title"], json!("The placeholder thread"), "{thread}");
    assert_eq!(thread["hidden_before"], json!(1), "{thread}");
    let context: Vec<&str> = thread["context"]
        .as_array()
        .expect("context")
        .iter()
        .filter_map(|held| held["content"].as_str())
        .collect();
    assert_eq!(
        context,
        ["first real reply", "second real reply"],
        "noise was listed in the opening, or a reply was promoted into it: {thread}"
    );
    assert_eq!(thread["messages"][0]["content"], json!("in-window reply"));
}
