//! `#2848 cache-miss-at-once`: a read the copy cannot answer yet is answered dated and
//! empty at once, with the one behind read published by live event.
//!
//! The rig is a fake Discord whose timeline reads a test holds before they answer
//! (`TimelineChat::hold_next_timeline`): the manual release and the live events are
//! the only synchronization, and every assertion counts calls or orders events — no
//! elapsed-time verdicts (owner rule 346). Timeouts are hang backstops only.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::cache::RefreshKey;
use vibe_talk::chat::ChatError;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::live::LiveKind;
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::state::AppState;
use vibe_talk::testing::{
    self, CountingChat, ManualClock, TempDir, TimelineChat, READ_CHANNEL, WRITE_TOKEN,
};
use vibe_talk::threads::{MessageThread, TimelineView};

/// 2026-08-18T12:00:00Z: where the fixtures' messages are written.
const T0: i64 = 1_787_054_400_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
/// A hang backstop for condition waits, never a verdict on speed.
const WAIT: Duration = Duration::from_secs(20);

fn at(minutes: i64) -> i64 {
    T0 + minutes * MINUTE
}

fn chan() -> ChannelId {
    ChannelId(READ_CHANNEL.to_owned())
}

fn message(at_ms: i64, text: &str) -> Message {
    Message {
        edited_timestamp: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        thread: None,
        id: MessageId::at_time_ms(at_ms),
        channel_id: chan(),
        author: "Ada".to_owned(),
        author_id: UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(at_ms),
        spoken_time: String::new(),
        reply_to: None,
        content: text.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        reactions: None,
        heading: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

fn thread_record(root: &MessageId, is_root: bool, count: Option<u64>) -> MessageThread {
    MessageThread {
        class: None,
        id: root.as_str().to_owned(),
        root_message_id: Some(root.clone()),
        is_root,
        broadcast: false,
        reply_count: count,
        reply_count_exact: count.is_some(),
        hue: None,
        display_name: None,
        summary: None,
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
    }
}

fn root(at_ms: i64, text: &str, count: Option<u64>) -> Message {
    let mut message = message(at_ms, text);
    message.thread = Some(thread_record(&message.id.clone(), true, count));
    message
}

fn reply(root: &MessageId, at_ms: i64, text: &str) -> Message {
    let mut message = message(at_ms, text);
    message.thread = Some(thread_record(root, false, None));
    message
}

fn seed(fake: &FakeDiscord, message: &Message) {
    let at_ms = vibe_talk::clock::instant_ms(&message.timestamp).expect("a fixture time");
    match &message.thread {
        Some(thread) => {
            fake.seed_thread_at(
                &chan(),
                &message.author,
                &message.content,
                &thread.id,
                thread.is_root,
                thread.root_message_id.as_ref(),
                Some(at_ms),
            );
        }
        None => {
            fake.seed_at(&chan(), &message.author, &message.content, at_ms);
        }
    }
}

async fn call(state: &AppState, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers");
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

async fn ok(state: &AppState, uri: &str) -> Value {
    let (status, body) = call(state, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["content"].as_str().expect("content").to_owned())
        .collect()
}

fn thread_ids(body: &Value) -> Vec<String> {
    body["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .map(|t| t["id"].as_str().expect("id").to_owned())
        .collect()
}

struct Deployment {
    state: AppState,
    _fake: Arc<FakeDiscord>,
    chat: Arc<TimelineChat>,
    counting: Arc<CountingChat>,
    root_a: MessageId,
    _root_b: MessageId,
    _dir: TempDir,
}

impl Deployment {
    fn reads(&self, view: TimelineView) -> usize {
        self.counting.timeline_reads(&chan(), view)
    }

    /// Wait until `n` upstream reads of `view` have begun: a behind read
    /// starts on its own task, so its having begun is a condition to wait
    /// for, never a count to sample.
    async fn await_reads(&self, view: TimelineView, n: usize) {
        tokio::time::timeout(WAIT, async {
            while self.reads(view) < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the upstream read began");
    }

    /// Wait until no refresh claim stands for `key`: the behind read that
    /// filled the copy has finished, so the next poll may claim its own
    /// refresh.
    async fn claim_free(&self, key: RefreshKey) {
        tokio::time::timeout(WAIT, async {
            while self
                .state
                .message_cache
                .claim_refresh(key.clone())
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the behind read finished");
    }

    /// Wait until the sink's writer has caught up, so what a behind read
    /// filled is in the copy a later read is answered from — a condition,
    /// never a duration.
    fn writer_caught_up(&self) {
        if let Some(cache) = self.state.message_cache.cache() {
            assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
        }
    }
    fn spawn_call(&self, uri: String) -> tokio::task::JoinHandle<(StatusCode, Value)> {
        let state = self.state.clone();
        tokio::spawn(async move { call(&state, &uri).await })
    }
}

/// A cold copy: the fake holds two threads and a plain message; the cache holds
/// nothing. `verified` false leaves the account unchecked.
async fn deployment(tag: &str, verified: bool) -> Deployment {
    let dir = TempDir::new(tag);
    let (mut state, fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let root_a = root(at(1), "root a", Some(2));
    let root_b = root(at(2), "root b", Some(1));
    let root_c = root(at(6), "root c", Some(1));
    for message in [
        message(at(0), "plain zero"),
        root_a.clone(),
        reply(&root_a.id, at(3), "a one"),
        reply(&root_a.id, at(4), "a two"),
        root_b.clone(),
        reply(&root_b.id, at(5), "b one"),
        root_c.clone(),
        reply(&root_c.id, at(7), "c one"),
        message(at(10), "plain ten"),
    ] {
        seed(&fake, &message);
    }
    let chat = Arc::new(TimelineChat::new(fake.clone()));
    let counting = Arc::new(CountingChat::new(chat.clone()));
    state.replace_chat(counting.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = if verified {
        testing::with_message_cache(state, dir.path(), clock).await
    } else {
        testing::with_message_cache_unverified(state, dir.path(), clock)
    };
    Deployment {
        root_a: root_a.id.clone(),
        _root_b: root_b.id.clone(),
        state,
        _fake: fake,
        chat,
        counting,
        _dir: dir,
    }
}

#[tokio::test]
async fn a_newest_miss_answers_dated_empty_and_publishes_what_lands() {
    let d = deployment("miss-newest", true).await;
    let mut subscription = d.state.live.subscribe(&chan(), None);
    while subscription.receiver.try_recv().is_ok() {}
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);

    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter".to_owned(),
    );
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the miss answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"].as_str(),
        Some("This server holds nothing of this view yet; it is being read."),
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert_eq!(body["has_more"], true, "older history is unknown: {body}");
    assert_eq!(body["next_before"], Value::Null, "{body}");
    assert_eq!(
        body["settled_below_ms"],
        Value::Null,
        "absence proves nothing"
    );

    held.entered
        .await
        .expect("the behind read reached upstream");
    assert_eq!(d.reads(TimelineView::Flat), 1, "one behind read");

    // A second miss inside the schedule period answers at once and starts nothing.
    let again = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll",
    )
    .await;
    assert!(texts(&again).is_empty(), "{again}");
    assert_eq!(d.reads(TimelineView::Flat), 1, "the schedule held");

    held.release.send(()).expect("the behind read is waiting");
    let collect = async {
        let mut contents = Vec::new();
        while contents.len() < 9 {
            let live = subscription.receiver.recv().await.expect("a live event");
            if live.kind == LiveKind::Create {
                contents.push(live.message.content.clone());
            }
        }
        contents
    };
    let published = tokio::time::timeout(WAIT, collect)
        .await
        .expect("the behind read published its rows");
    assert_eq!(
        published,
        [
            "plain zero",
            "root a",
            "root b",
            "a one",
            "a two",
            "b one",
            "root c",
            "c one",
            "plain ten"
        ],
        "every seeded row published exactly once, in order"
    );
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the behind read was kept for the next read");
    d.writer_caught_up();

    // The next read answers from the copy the behind read filled: at once,
    // while any refresh behind it is still held upstream. Whether the
    // schedule's period has run out by then — and a refresh started — is
    // real time's business, not this test's verdict.
    let refresh_held = d.chat.hold_next_timeline();
    let landed = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll",
        ),
    )
    .await
    .expect("the landed read answered while upstream was held");
    assert_eq!(texts(&landed), published, "{landed}");
    // The kept answer is spent, the behind read's claim is waited out, and
    // the schedule is aged due: the next poll starts its refresh, holds it
    // upstream, and still answers from the copy at once.
    d.claim_free(RefreshKey::timeline(chan(), TimelineView::Flat, None, 50))
        .await;
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let again = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll",
        ),
    )
    .await
    .expect("the second poll answered while its refresh was held");
    assert_eq!(texts(&again), published, "{again}");
    refresh_held
        .entered
        .await
        .expect("the aged schedule's refresh reached upstream");
    assert_eq!(
        d.reads(TimelineView::Flat),
        2,
        "the aged schedule refreshed"
    );
    let _ = refresh_held.release.send(());
}

#[tokio::test]
async fn a_forward_miss_claims_no_progress_and_publishes_the_change() {
    let d = deployment("miss-forward", true).await;
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    let held = d.chat.hold_next_timeline();
    let miss = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter",
    )
    .await;
    let cursor = miss["next_after"]
        .as_str()
        .expect("the miss hands back a cursor")
        .to_owned();
    held.entered
        .await
        .expect("the behind read reached upstream");

    let delta = ok(
        &d.state,
        &format!(
            "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll&after={}",
            urlencoding(&cursor)
        ),
    )
    .await;
    assert!(texts(&delta).is_empty(), "an empty delta: {delta}");
    assert_eq!(delta["delta"]["complete"], false, "{delta}");
    assert_eq!(delta["delta"]["more"], false, "{delta}");
    assert_eq!(
        delta["next_after"].as_str(),
        Some(cursor.as_str()),
        "the cursor did not move: {delta}"
    );
    assert_eq!(d.reads(TimelineView::Flat), 1, "no second upstream read");

    held.release.send(()).expect("the behind read is waiting");
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the behind read landed");
    d.writer_caught_up();
    // `#2980 vibe-talk-at-once-tests-parallel-load`: the forward miss
    // armed a one-shot retry task waiting for the schedule, and aging
    // the schedule wakes it too. Under load it beat the poll below to
    // the due slot, took a hold armed by read kind through
    // `fetch_timeline_since` (which `reads` never counts), and the
    // count at the end read 1. So: the behind read is finished first,
    // the refresh is held by method (the retry can never take it), and
    // age-and-poll repeats until a poll provably starts the timeline
    // claim — a poll that starts nothing took a kept page or lost the
    // due slot to that retry, and neither obstacle stands twice.
    let timeline = RefreshKey::timeline(chan(), TimelineView::Flat, None, 50);
    d.claim_free(timeline.clone()).await;
    let mut refresh_held = d.counting.hold_next("fetch_timeline");
    let poll = "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll";
    let landed = tokio::time::timeout(WAIT, ok(&d.state, poll))
        .await
        .expect("the landed read answered while upstream was held");
    assert!(texts(&landed).contains(&"a two".to_owned()), "{landed}");
    if d.state.message_cache.refresh_running(&timeline) {
        // The kept page expired and the schedule was already due: this
        // poll started the held refresh itself. Drain it, so the aged
        // refresh below is its own read.
        tokio::time::timeout(WAIT, refresh_held.entered)
            .await
            .expect("the landed poll's refresh was begun")
            .expect("the landed poll's refresh reached upstream");
        let _ = refresh_held.release.send(());
        d.claim_free(timeline.clone()).await;
        refresh_held = d.counting.hold_next("fetch_timeline");
    }
    let baseline = d.reads(TimelineView::Flat);
    let mut started = false;
    for _ in 0..4 {
        d.state.refresh_schedule.age(Duration::from_secs(3600));
        let body = tokio::time::timeout(WAIT, ok(&d.state, poll))
            .await
            .expect("an aged poll answered from the copy");
        assert!(texts(&body).contains(&"a two".to_owned()), "{body}");
        // The claim is taken synchronously inside the request, and no
        // background task here claims the timeline key, so a standing
        // claim is the refresh this poll started.
        if d.state.message_cache.refresh_running(&timeline) {
            started = true;
            break;
        }
    }
    assert!(started, "an aged poll started the timeline refresh");
    tokio::time::timeout(WAIT, refresh_held.entered)
        .await
        .expect("the aged refresh was begun")
        .expect("the aged schedule's refresh reached upstream");
    let while_held = tokio::time::timeout(WAIT, ok(&d.state, poll))
        .await
        .expect("the copy answered with the refresh provably held upstream");
    assert!(
        texts(&while_held).contains(&"a two".to_owned()),
        "{while_held}"
    );
    assert_eq!(
        d.reads(TimelineView::Flat),
        baseline + 1,
        "one aged timeline refresh"
    );
    let _ = refresh_held.release.send(());
}

#[tokio::test]
async fn a_thread_miss_answers_empty_and_publishes_its_rows() {
    let d = deployment("miss-thread", true).await;
    let mut subscription = d.state.live.subscribe(&chan(), None);
    while subscription.receiver.try_recv().is_ok() {}
    let held = d.chat.hold_next_timeline();
    let uri = format!(
        "/api/v1/channels/1111111111/timeline?view=thread&thread_id={}&limit=50&reason=enter",
        d.root_a
    );
    let answer = d.spawn_call(uri);
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the thread miss answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(body["thread"], Value::Null, "{body}");
    held.entered
        .await
        .expect("the behind read reached upstream");
    assert_eq!(d.reads(TimelineView::Thread), 1);
    held.release.send(()).expect("the behind read is waiting");
    let collect = async {
        let mut contents = Vec::new();
        while contents.len() < 3 {
            let live = subscription.receiver.recv().await.expect("a live event");
            if live.kind == LiveKind::Create {
                contents.push(live.message.content.clone());
            }
        }
        contents
    };
    let published = tokio::time::timeout(WAIT, collect)
        .await
        .expect("the behind read published the thread");
    assert_eq!(published, ["root a", "a one", "a two"]);
}

#[tokio::test]
async fn threads_being_read_answers_at_once_and_the_event_folds_the_list() {
    let d = deployment("miss-threads", true).await;
    let mut threads = d.state.live.subscribe_threads();

    // "Older threads…" on a cold copy: dated, cursorless, saying older threads are
    // being read — at once, while the one behind read is held upstream.
    let held = d.chat.hold_next_timeline();
    let (answer_tx, mut answer_rx) = tokio::sync::oneshot::channel();
    let state = d.state.clone();
    tokio::spawn(async move {
        let _ = answer_tx.send(
            call(
                &state,
                "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=threads",
            )
            .await,
        );
    });
    let (status, body) = tokio::time::timeout(WAIT, &mut answer_rx)
        .await
        .expect("the being-read answer came while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(thread_ids(&body).is_empty(), "{body}");
    assert_eq!(body["next_before"], Value::Null, "no cursor yet: {body}");
    assert_eq!(body["has_more"], true, "{body}");
    assert_eq!(
        body["notice"].as_str(),
        Some("Older threads are being read."),
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    held.entered
        .await
        .expect("the behind read reached upstream");
    assert_eq!(d.reads(TimelineView::Threads), 1, "one behind read");

    // The release publishes the older threads by event: N summaries and their way
    // back, with no further page request.
    held.release.send(()).expect("the behind read is waiting");
    let event = tokio::time::timeout(WAIT, threads.recv())
        .await
        .expect("the threads event arrived")
        .expect("the event is readable");
    assert_eq!(event.channel_id, chan());
    assert_eq!(event.threads.len(), 2, "{event:?}");
    assert!(
        event.threads.iter().all(|summary| summary.pinned.is_some()),
        "the event's summaries carry the serve-time facts a list read stamps: {event:?}"
    );
    assert!(event.next_before.is_some(), "the way back rides the event");
    assert!(event.has_more);
    assert_eq!(d.reads(TimelineView::Threads), 1, "no further page request");

    // The next list read answers from the copy the behind read filled, cursor and all:
    // at once, while any refresh behind it is still held upstream.
    let refresh_held = d.chat.hold_next_timeline();
    let landed = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=threads",
        ),
    )
    .await
    .expect("the landed read answered while upstream was held");
    assert_eq!(thread_ids(&landed).len(), 2, "{landed}");
    assert!(landed["next_before"].is_string(), "{landed}");
    let _ = refresh_held.release.send(());
}

#[tokio::test]
async fn a_counts_miss_keeps_its_fail_fast_error() {
    let d = deployment("miss-counts", true).await;
    // Held upstream, so the counts deadline passes with the read still running: the
    // fail-fast error is the contract, not a race against a prompt answer.
    let held = d.chat.hold_next_timeline();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=counts",
        ),
    )
    .await
    .expect("the counts read answered");
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("did not answer within")),
        "the fail-fast error, not an empty page: {body}"
    );
    assert_eq!(
        d.reads(TimelineView::Flat),
        1,
        "one upstream read was started"
    );
    held.release.send(()).expect("the upstream read is waiting");
}

#[tokio::test]
async fn an_unverified_account_answers_dated_and_empty_at_once() {
    // `#2847 held-gates-dated-answer` supersedes the upstream wait: with
    // the account unchecked the read answers dated and empty at once,
    // naming the pending check, and the read behind it lands for the next.
    let d = deployment("miss-unverified", false).await;
    let held = d.chat.hold_next_timeline();
    let (answer_tx, answer_rx) = tokio::sync::oneshot::channel();
    let state = d.state.clone();
    tokio::spawn(async move {
        let _ = answer_tx.send(
            call(
                &state,
                "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter",
            )
            .await,
        );
    });
    let (status, body) = tokio::time::timeout(WAIT, answer_rx)
        .await
        .expect("the gated answer came")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(texts(&body).is_empty(), "no rows cross the gate: {body}");
    let why = body["refresh_failed"].as_str().expect("the gate is named");
    assert!(why.contains("still being checked"), "{body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    held.entered
        .await
        .expect("the read behind the answer started");
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    held.release.send(()).expect("the upstream read is waiting");
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the behind read's page was kept for the next read");
    let body = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter",
    )
    .await;
    assert!(texts(&body).contains(&"a two".to_owned()), "{body}");
}

#[tokio::test]
async fn a_refusal_behind_a_miss_reaches_the_next_read() {
    let d = deployment("miss-refused", true).await;
    d.counting.fail_next(
        "fetch_timeline",
        Some(TimelineView::Flat),
        ChatError::Status {
            status: 403,
            body: "forbidden".to_owned(),
        },
    );
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    let body = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter",
    )
    .await;
    assert!(texts(&body).is_empty(), "{body}");
    d.await_reads(TimelineView::Flat, 1).await;
    assert_eq!(
        d.reads(TimelineView::Flat),
        1,
        "the behind read was the refused one"
    );
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the refused behind read was kept for the next read");
    let (status, body) = call(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=poll",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("403")),
        "the refusal is the provider's 403, said: {body}"
    );
    assert_eq!(d.reads(TimelineView::Flat), 1, "no second upstream read");
}

#[tokio::test]
async fn a_failed_behind_read_retries_on_the_schedule_without_a_poll() {
    let d = deployment("miss-retry", true).await;
    d.counting.fail_next(
        "fetch_timeline",
        Some(TimelineView::Flat),
        ChatError::Transport("connection reset".to_owned()),
    );
    let mut subscription = d.state.live.subscribe(&chan(), None);
    while subscription.receiver.try_recv().is_ok() {}
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    let body = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter",
    )
    .await;
    assert!(texts(&body).is_empty(), "{body}");
    d.await_reads(TimelineView::Flat, 1).await;
    assert_eq!(d.reads(TimelineView::Flat), 1, "the failed behind read");
    // The retry waits for the schedule's due instant as a condition; age the
    // schedule past its backoff and the retry reads again on its own.
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let collect = async {
        let mut contents = Vec::new();
        while contents.len() < 9 {
            let live = subscription.receiver.recv().await.expect("a live event");
            if live.kind == LiveKind::Create {
                contents.push(live.message.content.clone());
            }
        }
        contents
    };
    let published = tokio::time::timeout(WAIT, collect)
        .await
        .expect("the retry published without a poll");
    assert_eq!(published.len(), 9, "{published:?}");
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the retry was kept for the next read");
    assert_eq!(d.reads(TimelineView::Flat), 2, "one failed read, one retry");
}

/// Percent-encode a cursor for a query string.
fn urlencoding(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
