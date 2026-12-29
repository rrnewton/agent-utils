//! `#384 cache-serve` (of `#208 persistent-cache`, milestone M9): reads answered from the
//! message cache at once, refreshed from the provider in the background.
//!
//! Each test fills a real cache file through the server's own routes with the write token,
//! answers from the copy (serving is always on, `#2846`),
//! and then holds the provider's next read at the fake: a provider that has taken its answer
//! and does not hand it back is the slow provider of the owner's reload, without the wait.
//! A served read must answer while that read is still held; a read that may not be served
//! must still be waiting when the hold is released.

use crate::slack_fake;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::backfill::{Backfill, BackfillStep};
use vibe_talk::cache::shadow::ConsumerCounts;
use vibe_talk::cache::sink::Verification;
use vibe_talk::cache::{ChanKey, RefreshKey};
use vibe_talk::chat::ChatError;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::live::LiveKind;
use vibe_talk::model::{ChannelId, MessageId};
use vibe_talk::providers::ChatRouter;
use vibe_talk::state::AppState;
use vibe_talk::testing::{
    self, CountingChat, ManualClock, TempDir, TimelineChat, READ_CHANNEL, READ_TOKEN,
    WRITE_CHANNEL, WRITE_TOKEN,
};
use vibe_talk::threads::TimelineView;

/// 2026-08-18T12:00:00Z: where the fixtures' messages are written, a minute apart.
const T0: i64 = 1_787_054_400_000;
const SECOND: i64 = 1_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const WAIT: Duration = Duration::from_secs(20);
/// A served answer's budget: the brief's one second, against a provider that never answers.
const AT_ONCE: Duration = Duration::from_secs(1);

/// The provider key a single-provider test deployment names its provider by.
const LEGACY: &str = vibe_talk::config::LEGACY_DISCORD_PROVIDER_KEY;

async fn call(state: &AppState, uri: &str, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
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

async fn ok(state: &AppState, uri: &str, token: &str) -> Value {
    let (status, body) = call(state, uri, token).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

fn path(channel: &str, rest: &str) -> String {
    format!("/api/v1/channels/{channel}{rest}")
}

/// Wait for every shadow evaluation to be counted, and for the cache's writer.
/// The older event for one step's cursor, in the form that step
/// holds: a walk end publishes its served cursor and the plain id
/// alias (`#2851`), and a consumer takes its own form.
async fn older_event_for(
    ended: &mut tokio::sync::broadcast::Receiver<vibe_talk::contract::LiveOlderEvent>,
    cursor: &str,
) -> vibe_talk::contract::LiveOlderEvent {
    loop {
        let event = tokio::time::timeout(WAIT, ended.recv())
            .await
            .expect("a walk said it ended")
            .expect("an older event");
        if event.before == cursor {
            return event;
        }
    }
}

/// [`settled`] on the event, for a test on paused tokio time (`#2286`).
async fn settled_event(state: &AppState) {
    state.message_cache.wait_shadow_settled().await;
    if let Some(cache) = state.message_cache.cache().filter(|cache| cache.is_open()) {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
}

/// Every read behind an answer has ended.
async fn behind_reads_ended(state: &AppState) {
    tokio::time::timeout(WAIT, async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
}

/// A decoupled fill finished (`#3204`): its behind reads ended and
/// the writer caught up, and neither a landed page nor a spent refresh
/// schedule is left behind, as an in-band fill left neither.
async fn filled(state: &AppState) {
    behind_reads_ended(state).await;
    settled(state).await;
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));
}

/// A plain newest ask, for [`in_band`].
fn ask(view: TimelineView, limit: u16) -> vibe_talk::threads::TimelineRequest {
    vibe_talk::threads::TimelineRequest {
        view,
        limit,
        ..Default::default()
    }
}

/// An internal untagged timeline read, straight through `ops`: the
/// in-band path recap and the tools keep (`#3204` decoupled only the
/// HTTP handler, which assigns `page-untagged`). Serve-rule tests use
/// it so "never served" still means the provider was waited for, not
/// merely that a dated page claimed no proof. The page as JSON, in
/// the timeline's own field names.
async fn in_band(
    state: &AppState,
    channel: &str,
    request: vibe_talk::threads::TimelineRequest,
) -> Value {
    let (_, page) =
        vibe_talk::ops::timeline(state, vibe_talk::auth::Scope::Write, channel, &request)
            .await
            .expect("the internal read answered");
    serde_json::to_value(page).expect("a timeline page is JSON")
}

/// One HTTP step back taken to its landed page: an unproven step
/// answers pending at once (empty, its own cursor, more below, dated
/// words — asserted here, so no caller can paper over a false end),
/// its walk ends by event, and the re-read takes what landed. A step
/// the copy proves answers its rows directly and is returned as is.
async fn step_landed(state: &AppState, uri: &str, cursor: &str) -> Value {
    let mut ended = state.live.subscribe_older();
    let first = ok(state, uri, WRITE_TOKEN).await;
    if first["older_pending"] != true {
        return first;
    }
    assert!(texts(&first).is_empty(), "pending carries no rows: {first}");
    assert_eq!(first["has_more"], true, "{first}");
    assert_eq!(first["next_before"], cursor, "its own cursor: {first}");
    assert!(first["refresh_failed"].is_string(), "dated: {first}");
    assert!(
        first.get("settled_below_ms").is_none(),
        "pending proves nothing: {first}"
    );
    // A behind read's end publishes the same event (`#3235` held rows start
    // one), so the first event may not be the walk's: step again while the
    // answer is pending, as the page does, bounded.
    for _ in 0..5 {
        let event = older_event_for(&mut ended, cursor).await;
        assert!(event.ok, "the walk landed: {event:?}");
        let again = ok(state, uri, WRITE_TOKEN).await;
        if again["older_pending"] != true {
            return again;
        }
    }
    panic!("the step stayed pending through five walk ends")
}

async fn settled(state: &AppState) {
    assert!(
        state.message_cache.shadow_settled(WAIT).await,
        "every evaluation was counted"
    );
    if let Some(cache) = state.message_cache.cache().filter(|cache| cache.is_open()) {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
}

/// What the shadow has counted for `consumer`.
fn counts(state: &AppState, consumer: &str) -> ConsumerCounts {
    state
        .message_cache
        .shadow_counts()
        .into_iter()
        .find(|counts| counts.consumer == consumer)
        .unwrap_or_else(|| panic!("no consumer {consumer}"))
}

/// The texts a timeline or window answer carries, oldest first.
fn texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| {
            message["content"]
                .as_str()
                .expect("content is text")
                .to_owned()
        })
        .collect()
}

/// A server over a [`TimelineChat`] whose read channel holds twelve messages a minute apart,
/// with a message cache behind it whose clock reads an hour after the first.
struct Deployment {
    state: AppState,
    fake: Arc<FakeDiscord>,
    chat: Arc<TimelineChat>,
    clock: Arc<ManualClock>,
    ids: Vec<MessageId>,
    _dir: TempDir,
}

async fn deployment(tag: &str) -> Deployment {
    deployment_from(tag, &testing::config_toml()).await
}

async fn deployment_from(tag: &str, text: &str) -> Deployment {
    let dir = TempDir::new(tag);
    let (mut state, fake, _voice) = testing::state_from_toml(text);
    let read = ChannelId(READ_CHANNEL.to_owned());
    let ids = (0..12)
        .map(|n| fake.seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE))
        .collect();
    let chat = Arc::new(TimelineChat::new(fake.clone()));
    state.replace_chat(chat.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    Deployment {
        state,
        fake,
        chat,
        clock,
        ids,
        _dir: dir,
    }
}

impl Deployment {
    /// Fill the read channel's `main` from a write-token timeline read of its newest page.
    async fn fill_timeline(&self) {
        ok(
            &self.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
            WRITE_TOKEN,
        )
        .await;
        filled(&self.state).await;
    }

    /// Fill the read channel's `main` from a write-token timeline read of its newest `limit`
    /// only: the file then proves nothing below them, and a step back from a served page walks the
    /// provider (`#650 cache-first-older-reads`).
    async fn fill_newest(&self, limit: u16) {
        ok(
            &self.state,
            &path(READ_CHANNEL, &format!("/timeline?view=main&limit={limit}")),
            WRITE_TOKEN,
        )
        .await;
        filled(&self.state).await;
    }

    /// Fill the read channel's `main` from a write-token window read.
    async fn fill_window(&self) {
        ok(
            &self.state,
            &path(READ_CHANNEL, "/messages?limit=50"),
            WRITE_TOKEN,
        )
        .await;
        settled(&self.state).await;
    }

    /// A write-token timeline read run on its own task, so a test can hold the provider and
    /// still see whether the request answers.
    fn spawn_timeline(&self, limit: u16) -> tokio::task::JoinHandle<Value> {
        self.spawn_timeline_as(limit, WRITE_TOKEN)
    }

    fn spawn_timeline_as(&self, limit: u16, token: &str) -> tokio::task::JoinHandle<Value> {
        let state = self.state.clone();
        let token = token.to_owned();
        tokio::spawn(async move {
            ok(
                &state,
                &path(READ_CHANNEL, &format!("/timeline?view=main&limit={limit}")),
                &token,
            )
            .await
        })
    }
}

#[tokio::test]
async fn a_reload_behind_a_provider_that_has_not_answered_shows_the_held_messages_at_once() {
    let d = deployment("cache-serve-reload").await;
    d.fill_timeline().await;
    // Hours later: a timeline page may still be served, as a provisional answer the refresh
    // then checks. Serving on, as `[message_cache] serve = true` sets it at startup.
    d.clock.advance(2 * HOUR);

    // The provider takes its answer and does not hand it back: the owner's twenty seconds
    // and more, without the wait. The reload must not wait for it.
    let held = d.chat.hold_next_timeline();
    let began = std::time::Instant::now();
    let request = d.spawn_timeline(5);
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the reload answered within a second, from the cache")
        .expect("the request ran");
    let elapsed = began.elapsed();
    eprintln!(
        "cache-serve measurement: reload to first messages behind a held provider: {} ms",
        elapsed.as_millis()
    );
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ],
        "the newest five messages the cache holds"
    );
    assert!(
        body["as_of"].is_string(),
        "a served page says how far it is complete: {body}"
    );

    // The background refresh is the read being held; let it land and be checked.
    held.entered
        .await
        .expect("the refresh reached the provider");
    held.release.send(()).expect("the refresh is waiting");
    settled(&d.state).await;
    let timeline = counts(&d.state, "timeline_fallback");
    assert_eq!(timeline.served, 1, "{timeline:?}");
    assert!(
        timeline.compared >= 1 && timeline.agreed == timeline.compared,
        "the served answer was checked against upstream, and agreed: {timeline:?}"
    );
    // `#502 cache-serve-coverage`: the reader's wait is timed as answered from the cache, and
    // the refresh behind it, which no reader waited for, is not timed at all: the one read timed
    // upstream is the fill's, before serving was on.
    let latency = timeline.latency;
    assert_eq!(
        (latency.cache.n, latency.upstream.n, latency.would.n),
        (1, 1, 0),
        "{latency:?}"
    );
    assert!(
        latency.cache.p50_us <= u64::try_from(elapsed.as_micros()).expect("small"),
        "timed from the ask to the cache's answer, within the request: {latency:?} {elapsed:?}"
    );
}

#[tokio::test]
async fn an_edit_and_a_deletion_the_refresh_finds_correct_what_was_served() {
    let d = deployment("cache-serve-correct").await;
    d.fill_timeline().await;
    // Upstream changes after the fill: message 10 edited, message 9 deleted. The cache has
    // heard of neither.
    d.fake.edit(&d.ids[10], "message 10, corrected");
    d.fake.delete(&d.ids[9]);
    d.clock.advance(HOUR);

    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut subscription = d.state.live.subscribe(&channel, None);
    while subscription.receiver.try_recv().is_ok() {}

    let held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(AT_ONCE, d.spawn_timeline(5))
        .await
        .expect("the reload answered at once")
        .expect("the request ran");
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ],
        "the provisional page is the cache as it stood, edit and deletion unknown to it"
    );

    held.entered
        .await
        .expect("the refresh reached the provider");
    held.release.send(()).expect("the refresh is waiting");

    // The page is put right by live corrections for exactly the rows that were served.
    let (mut updated, mut deleted) = (None::<String>, None::<String>);
    let mut event_ids: Vec<String> = Vec::new();
    let collect = async {
        while updated.is_none() || deleted.is_none() {
            let live = subscription
                .receiver
                .recv()
                .await
                .expect("a live correction");
            event_ids.push(live.event_id.clone());
            match live.kind {
                LiveKind::Update if live.message.id == d.ids[10] => {
                    updated = Some(live.message.content.clone());
                }
                LiveKind::Delete if live.message.id == d.ids[9] => {
                    deleted = Some(live.message.id.0.clone());
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), collect)
        .await
        .expect("the refresh corrected the served page");
    assert_eq!(updated.as_deref(), Some("message 10, corrected"));
    assert_eq!(deleted.as_deref(), Some(d.ids[9].as_str()));
    // A subscriber resumes after the LAST event of the id it names, so a correction may never
    // carry another event's id — its message's create id above all.
    assert!(
        event_ids.iter().all(|event_id| event_id.contains("~c")),
        "correction event ids are their own: {event_ids:?}"
    );
    let mut sorted = event_ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), event_ids.len(), "and no two share one");
    let resumed = d
        .state
        .live
        .subscribe(&channel, Some(&MessageId(event_ids[0].clone())));
    assert!(
        resumed
            .replay
            .iter()
            .any(|live| live.event_id == event_ids[1]),
        "resuming after the first correction replays the second: {:?}",
        resumed
            .replay
            .iter()
            .map(|live| &live.event_id)
            .collect::<Vec<_>>()
    );

    settled(&d.state).await;
    let timeline = counts(&d.state, "timeline_fallback");
    assert_eq!(timeline.served, 1, "{timeline:?}");
    assert!(
        timeline.extra_rows >= 1 && timeline.content_differs >= 1,
        "the comparison counted the deletion shown and the text corrected: {timeline:?}"
    );

    // And the next ordinary read is correct in itself. Serve nothing more: what upstream
    // answers now is what the refresh already brought in.
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=5"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body),
        [
            "message 6",
            "message 7",
            "message 8",
            "message 10, corrected",
            "message 11"
        ]
    );
}

#[tokio::test]
async fn a_channel_in_doubt_is_not_served() {
    let d = deployment("cache-serve-doubt").await;
    d.fill_timeline().await;
    // A change for the channel was left out after its rows were seen: nothing held of it is
    // trusted until a later read sees it again, however complete it looks.
    d.clock.advance(SECOND);
    let cache = d.state.message_cache.cache().expect("installed");
    cache.mark_suspect(&ChanKey::new(LEGACY, READ_CHANNEL));

    let held = d.chat.hold_next_timeline();
    // Internal and untagged: HTTP answers this doubt dated at once
    // (`a_suspect_stretch_answers_dated_with_its_doubt_named`), so the
    // serve rule itself is held to the in-band path.
    let state = d.state.clone();
    let mut request =
        tokio::spawn(
            async move { in_band(&state, READ_CHANNEL, ask(TimelineView::Main, 5)).await },
        );
    assert!(
        tokio::time::timeout(AT_ONCE, &mut request).await.is_err(),
        "a channel in doubt waits for the provider, as today"
    );
    held.release.send(()).expect("the read is waiting");
    let body = request.await.expect("the request ran");
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ],
        "answered by the provider, once it answered"
    );
    settled(&d.state).await;
    let timeline = counts(&d.state, "timeline_fallback");
    assert_eq!(timeline.served, 0, "{timeline:?}");
    assert!(timeline.misses.suspect >= 1, "{timeline:?}");
}

/// `#2847 held-gates-dated-answer`: an enter read over a suspect stretch
/// answers at once from the copy, dated at the last proven instant, with
/// the doubt named — it does not wait upstream for the re-list that clears
/// it. The read behind the answer lands and the doubt clears.
#[tokio::test]
async fn a_suspect_stretch_answers_dated_with_its_doubt_named() {
    let d = deployment("cache-serve-suspect-doubt").await;
    d.fill_timeline().await;
    d.clock.advance(SECOND);
    let cache = d.state.message_cache.cache().expect("installed");
    cache.mark_suspect(&ChanKey::new(LEGACY, READ_CHANNEL));

    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the suspect stretch answered at once, upstream held")
        .expect("the request ran");
    assert_eq!(texts(&body).len(), 12, "{body}");
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(why.contains("could not be kept"), "{body}");
    assert_eq!(
        as_of_ms(&body),
        T0 + HOUR,
        "dated at the proven instant: {body}"
    );
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &newest_key(READ_CHANNEL, TimelineView::Main, 50),
        None,
    )
    .await;
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert!(
        body.get("refresh_failed").is_none(),
        "the landed re-list cleared the doubt: {body}"
    );
}

/// `#2847 held-gates-dated-answer`: a row above the head no listing vouched
/// for (a lookup brought it; its neighbours are still upstream only)
/// answers dated at the proven instant with the gap named, not waited out
/// upstream.
#[tokio::test]
async fn a_coverage_gap_answers_dated_at_the_proven_instant() {
    let d = deployment("cache-serve-gap-doubt").await;
    d.fill_timeline().await;
    // Three newer messages land upstream; the middle one's row alone
    // reaches the copy (as a push or a lookup's row would), above the
    // head no listing has vouched for.
    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 12..15 {
        d.fake
            .seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    {
        use vibe_talk::cache::{Incoming, Observation, Scope as CacheScope};
        use vibe_talk::model::{Message, UserId};
        let cache = d.state.message_cache.cache().expect("installed");
        let chan = ChanKey::new(LEGACY, READ_CHANNEL);
        let row = Message {
            system: None,
            edited_timestamp: None,
            mentions: Vec::new(),
            upstream_url: None,
            upstream_app_url: None,
            op_key: None,
            observed_ms: None,
            thread: None,
            id: MessageId::at_time_ms(T0 + 13 * MINUTE),
            channel_id: read.clone(),
            author: "Ada".to_owned(),
            author_id: UserId("7".to_owned()),
            author_is_bot: false,
            timestamp: vibe_talk::clock::iso_from_ms(T0 + 13 * MINUTE),
            spoken_time: String::new(),
            reply_to: None,
            content: "message 13".to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            reactions: None,
            heading: None,
            sent_refs: Vec::new(),
            sent_vestigial: false,
        };
        cache.offer(
            chan.clone(),
            cache.stamp(&chan),
            Observation::Rows {
                rows: vec![Incoming::new(row, CacheScope::Main)],
                scope: None,
                observed_ms: T0 + HOUR,
            },
        );
    }
    settled(&d.state).await;

    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the gapped stretch answered at once, upstream held")
        .expect("the request ran");
    let shown = texts(&body);
    assert_eq!(shown.len(), 13, "{body}");
    assert!(shown.contains(&"message 13".to_owned()), "{body}");
    assert!(!shown.contains(&"message 12".to_owned()), "{body}");
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(
        why.contains("have not been read from the chat service yet"),
        "{body}"
    );
    assert_eq!(
        as_of_ms(&body),
        T0 + HOUR,
        "dated at the proven-to instant: {body}"
    );
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
}

/// `#2847 held-gates-dated-answer`: a thread nobody has opened, whose one
/// held reply a lookup brought (no listing of its newest end, no head),
/// answers dated with that named, not waited out upstream.
#[tokio::test]
async fn a_headless_view_answers_dated_with_its_doubt_named() {
    let d = deployment("cache-serve-headless-doubt").await;
    let read = ChannelId(READ_CHANNEL.to_owned());
    let root = d.fake.seed_thread_at(
        &read,
        "Ada",
        "a root nobody opened",
        "headless-thread",
        true,
        None,
        Some(T0 + 20 * MINUTE),
    );
    let reply = d.fake.seed_thread_at(
        &read,
        "Ada",
        "a reply only a lookup saw",
        "headless-thread",
        false,
        Some(&root),
        Some(T0 + 21 * MINUTE),
    );
    ok(
        &d.state,
        &path(READ_CHANNEL, &format!("/messages/{}", reply.as_str())),
        WRITE_TOKEN,
    )
    .await;
    settled(&d.state).await;

    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(
                READ_CHANNEL,
                "/timeline?view=thread&thread_id=headless-thread&limit=50&reason=enter",
            ),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the headless view answered at once, upstream held")
        .expect("the request ran");
    assert_eq!(texts(&body), ["a reply only a lookup saw"], "{body}");
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(
        why.contains("has not been read from the chat service yet"),
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
}

#[tokio::test]
async fn a_fresh_window_is_served_and_checked_against_upstream() {
    let d = deployment("cache-serve-window").await;
    d.fill_window().await;
    // Five seconds on: a window's head is still fresh, so the window may be answered as it
    // stands. The refresh behind it is the read held here.
    d.clock.advance(5 * SECOND);

    let held = d.chat.hold_next_recent();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(READ_CHANNEL, "/messages?limit=5"),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the window answered within a second, from the cache")
        .expect("the request ran");
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ]
    );

    held.entered
        .await
        .expect("the refresh reached the provider");
    held.release.send(()).expect("the refresh is waiting");
    settled(&d.state).await;
    let messages = counts(&d.state, "messages");
    assert_eq!(messages.served, 1, "{messages:?}");
    assert!(
        messages.compared >= 1 && messages.agreed >= 1,
        "the served window was checked against upstream: {messages:?}"
    );
}

#[tokio::test]
async fn with_no_cache_open_a_reload_is_dated_empty_and_the_read_behind_lands_it() {
    // No copy open (the Locked/pre-open state), `#3204`: a reload
    // answers dated and empty at once, naming the unavailable copy —
    // never a wait on the provider, never a settled claim — and the
    // one read behind it lands the provider page for the next read.
    let d = deployment("cache-serve-off").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    d.state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");

    let held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(WAIT, d.spawn_timeline(5))
        .await
        .expect("answered while the provider was held")
        .expect("the request ran");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"],
        "This server's saved messages are unavailable right now; this view is being read.",
        "{body}"
    );
    assert_eq!(body["has_more"], true, "unknown, never the end: {body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert!(body.get("settled_below_ms").is_none(), "{body}");
    held.entered
        .await
        .expect("the read behind it reached the provider");
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &newest_key(READ_CHANNEL, TimelineView::Main, 5),
        None,
    )
    .await;
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=5"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ],
        "the landed provider page, no copy needed: {body}"
    );
    assert!(body.get("refresh_failed").is_none(), "{body}");
    settled(&d.state).await;
    assert_eq!(counts(&d.state, "timeline_fallback").served, 0);
}
#[tokio::test]
async fn a_read_token_reload_is_served_like_a_write_one() {
    // Serving is scope-blind (`#2846`): the read token's reload is
    // answered from the copy at once, and the refresh behind it fills
    // under the server's refresher grant.
    let d = deployment("cache-serve-read-scope").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);

    let held = d.chat.hold_next_timeline();
    let request = d.spawn_timeline_as(5, READ_TOKEN);
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("a read-token reload answered at once, from the cache")
        .expect("the request ran");
    held.entered
        .await
        .expect("the refresh behind it reached the provider");
    held.release.send(()).expect("the refresh is waiting");
    assert_eq!(
        texts(&body),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ]
    );
    settled(&d.state).await;
    assert_eq!(counts(&d.state, "timeline_fallback").served, 1);
}

impl Deployment {
    /// One reload served from the cache while the provider is held, its refresh then released
    /// and settled: the served body.
    async fn served_reload(&self, limit: u16) -> Value {
        let held = self.chat.hold_next_timeline();
        let body = tokio::time::timeout(AT_ONCE, self.spawn_timeline(limit))
            .await
            .expect("the reload answered at once, from the cache")
            .expect("the request ran");
        held.entered
            .await
            .expect("the refresh reached the provider");
        held.release.send(()).expect("the refresh is waiting");
        settled(&self.state).await;
        self.refreshed(limit).await;
        body
    }

    /// [`refreshed`] for the read channel.
    async fn refreshed(&self, limit: u16) {
        refreshed(&self.state, READ_CHANNEL, limit).await;
    }

    /// A write-token step back in `main` from `cursor`.
    async fn step_back(&self, limit: u16, cursor: &str) -> Value {
        let body = ok(
            &self.state,
            &path(
                READ_CHANNEL,
                &format!(
                    "/timeline?view=main&limit={limit}&before={}",
                    url_encode(cursor)
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
        settled(&self.state).await;
        body
    }

    /// [`Self::step_back`] taken through pending to its landed page.
    async fn step_landed(&self, limit: u16, cursor: &str) -> Value {
        let body = step_landed(
            &self.state,
            &path(
                READ_CHANNEL,
                &format!(
                    "/timeline?view=main&limit={limit}&before={}",
                    url_encode(cursor)
                ),
            ),
            cursor,
        )
        .await;
        settled(&self.state).await;
        body
    }
}

/// Wait until no refresh of `channel`'s newest `main` page of `limit` is running: its read
/// offered, its corrections published and its claim given up, so the next serve starts a refresh
/// of its own and reads what this one wrote.
async fn refreshed(state: &AppState, channel: &str, limit: u16) {
    let key = || {
        RefreshKey::timeline(
            ChannelId(channel.to_owned()),
            TimelineView::Main,
            None,
            limit,
        )
    };
    tokio::time::timeout(WAIT, async {
        while state.message_cache.claim_refresh(key()).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the refresh finished");
    settled(state).await;
}

/// The backward cursor a served page carries, which only this server mints.
fn served_cursor(body: &Value) -> String {
    let cursor = body["next_before"]
        .as_str()
        .unwrap_or_else(|| panic!("a served page carries a backward cursor: {body}"))
        .to_owned();
    assert!(
        cursor.starts_with(vibe_talk::timeline_served::PREFIX),
        "the server's own cursor, not a provider's: {body}"
    );
    cursor
}

/// Wait until no step back of `channel`'s `view` is being read upstream behind an answer from the
/// cache (`#650 cache-first-older-reads`), and for the cache's writer.
async fn stepped_behind(state: &AppState, channel: &str, view: TimelineView) {
    let key = || RefreshKey::timeline_backward(ChannelId(channel.to_owned()), view, None);
    tokio::time::timeout(WAIT, async {
        while state.message_cache.claim_refresh(key()).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the step behind finished");
    settled(state).await;
}

#[tokio::test]
async fn back_to_back_reloads_are_each_served_and_a_step_back_still_reaches_older_history() {
    // `#510 cache-serve-every-read`: a served page used to leave its view owing the provider's
    // own page, so every other reload went upstream. Now each reload the rule allows is served,
    // and the served page's own cursor walks back into the provider's history.
    let d = deployment("cache-serve-cursor").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);

    let mut cursor = String::new();
    for round in 1..=3_u64 {
        // Time passes between reloads, as it would: a snapshot holding what the refresh just
        // wrote, at the very instant of the ask, is counted late and never served on.
        d.clock.advance(SECOND);
        let body = d.served_reload(5).await;
        assert_eq!(
            texts(&body),
            [
                "message 7",
                "message 8",
                "message 9",
                "message 10",
                "message 11"
            ],
            "reload {round}"
        );
        assert_eq!(body["has_more"], true, "{body}");
        assert_eq!(body["has_threads"], false, "{body}");
        cursor = served_cursor(&body);
        assert_eq!(
            counts(&d.state, "timeline_fallback").served,
            round,
            "reload {round} was served"
        );
    }

    // The forward cursor a served page hands out is one a delta can continue from.
    d.clock.advance(SECOND);
    let held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(AT_ONCE, d.spawn_timeline(5))
        .await
        .expect("served")
        .expect("the request ran");
    held.release.send(()).expect("the refresh is waiting");
    d.refreshed(5).await;
    let after = body["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    // Decoupled (`#3204`): the catch-up answers the held copy dated
    // at once, and the delta its read behind lands is the next read
    // from the same cursor.
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let poll = path(
        READ_CHANNEL,
        &format!("/timeline?view=main&limit=5&after={}", url_encode(&after)),
    );
    let dated = ok(&d.state, &poll, WRITE_TOKEN).await;
    assert_eq!(texts(&dated).len(), 5, "{dated}");
    assert!(dated["refresh_failed"].is_string(), "{dated}");
    assert!(dated.get("settled_below_ms").is_none(), "{dated}");
    landed(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
        Some(&after),
    )
    .await;
    let delta = ok(&d.state, &poll, WRITE_TOKEN).await;
    assert!(delta["delta"].is_object(), "a delta answer: {delta}");
    assert!(delta.get("refresh_failed").is_none(), "{delta}");
    settled(&d.state).await;

    // After those serves, the first one's cursor still steps back. `#650 cache-first-older-reads`:
    // the file proves the five messages below the served page, so they are the answer, at once,
    // with the provider held, and this server's cursor again for the next step.
    let held = d.chat.hold_next_timeline();
    let older = tokio::time::timeout(AT_ONCE, d.step_back(5, &cursor))
        .await
        .expect("the step back answered at once, from the cache");
    // The provider's step, read behind it: its claims were listed two hours ago.
    held.entered
        .await
        .expect("the step is read behind the answer");
    held.release.send(()).expect("the read behind is waiting");
    stepped_behind(&d.state, READ_CHANNEL, TimelineView::Main).await;
    assert_eq!(
        texts(&older),
        [
            "message 2",
            "message 3",
            "message 4",
            "message 5",
            "message 6"
        ],
        "{older}"
    );
    assert_eq!(older["has_more"], true, "{older}");
    assert!(
        older["next_after"].is_null(),
        "a step back says nothing of the newest end"
    );
    let next = served_cursor(&older);
    // Below them the file holds two messages, and a full history's
    // claims reach the channel's start (`#2846`): the step proves the
    // end itself, so there is no next step to take.
    let oldest = d.step_back(5, &next).await;
    assert_eq!(texts(&oldest), ["message 0", "message 1"], "{oldest}");
    assert_eq!(oldest["has_more"], false, "{oldest}");
    assert!(oldest["next_before"].is_null(), "{oldest}");

    // And the step back held nothing back either: the next reload is served too.
    d.clock.advance(SECOND);
    let body = d.served_reload(5).await;
    served_cursor(&body);
    assert_eq!(counts(&d.state, "timeline_fallback").served, 5);
}

#[tokio::test]
async fn a_step_back_from_a_served_page_walks_past_what_arrived_since() {
    // More messages arrived after the serve than one page holds: the provider's newest page no
    // longer reaches the served rows, and the step walks back on its cursors until it does,
    // answering only what lies below the oldest message served.
    let d = deployment("cache-serve-walk").await;
    d.fill_newest(5).await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(5).await;
    let cursor = served_cursor(&body);

    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 12..19 {
        d.fake
            .seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    let mut older = d.step_landed(5, &cursor).await;
    if texts(&older).is_empty() {
        // The walk spent its pages first this time; its cursor goes on.
        older = d.step_landed(5, &served_cursor(&older)).await;
    }
    assert_eq!(
        texts(&older),
        ["message 4", "message 5", "message 6"],
        "only what lies below the served page: {older}"
    );
    assert_eq!(older["has_more"], true, "{older}");
    let next = older["next_before"]
        .as_str()
        .expect("the provider's own backward cursor")
        .to_owned();
    let below = d.step_landed(5, &next).await;
    assert_eq!(
        texts(&below),
        ["message 0", "message 1", "message 2", "message 3"],
        "{below}"
    );
}

#[tokio::test]
async fn a_walk_that_spends_its_pages_resumes_and_never_hands_back_a_newer_message() {
    // Twenty-five messages arrived after a page of five was served: four provider pages hold
    // none of what lies below it. The step answers nothing yet, with a served cursor that goes
    // on from where it stopped, not the provider's bare one, whose pages would carry the
    // twenty-five newer messages up above the ones on the page.
    let d = deployment("cache-serve-walk-cap").await;
    d.fill_newest(5).await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(5).await;
    let cursor = served_cursor(&body);

    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 12..37 {
        d.fake
            .seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    // `#3235`: the copy holds what lies below, so it answers those rows
    // rather than making the reader wait out a walk for them.
    let mut older = d.step_landed(5, &cursor).await;
    if texts(&older).is_empty() {
        // The walk spent its pages first this time; its cursor goes on.
        older = d.step_landed(5, &served_cursor(&older)).await;
    }
    assert_eq!(
        texts(&older),
        [
            "message 2",
            "message 3",
            "message 4",
            "message 5",
            "message 6"
        ],
        "only what lies below the served page: {older}"
    );
    let next = older["next_before"]
        .as_str()
        .expect("the provider's own backward cursor")
        .to_owned();
    let _ = &next;
    let mut last = d.step_landed(5, &next).await;
    for _ in 0..3 {
        if !texts(&last).is_empty() {
            break;
        }
        last = d.step_landed(5, &served_cursor(&last)).await;
    }
    assert_eq!(texts(&last), ["message 0", "message 1"]);
}

#[tokio::test]
async fn a_reload_while_the_last_serves_refresh_runs_is_served_and_shares_that_refresh() {
    // Every served page is refreshed, to compare and correct it. While one refresh is still
    // reading the provider, a reload of the same page is served too, and starts no second read:
    // the running refresh corrects the page by live event, which reaches every reader of the
    // channel. `#611 timeline-read-failures`: it used to go upstream beside the refresh, and a
    // provider slow enough to hold the refresh failed it.
    let d = deployment("cache-serve-overlap").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);

    let held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(AT_ONCE, d.spawn_timeline(5))
        .await
        .expect("served at once")
        .expect("the request ran");
    served_cursor(&body);
    held.entered
        .await
        .expect("the refresh reached the provider");
    let reads = d.chat.timeline_reads();

    d.clock.advance(SECOND);
    let again = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=5"),
        WRITE_TOKEN,
    )
    .await;
    served_cursor(&again);
    assert_eq!(d.chat.timeline_reads(), reads, "no second read upstream");
    held.release.send(()).expect("the refresh is waiting");
    d.refreshed(5).await;
    let timeline = counts(&d.state, "timeline_fallback");
    assert_eq!(timeline.served, 2, "{timeline:?}");

    // With that refresh done, the next reload is served again, with a refresh of its own.
    d.clock.advance(SECOND);
    served_cursor(&d.served_reload(5).await);
    assert_eq!(counts(&d.state, "timeline_fallback").served, 3);
}

#[tokio::test]
async fn a_served_cursor_is_refused_for_any_other_view() {
    let d = deployment("cache-serve-cursor-bound").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(5).await;
    let cursor = served_cursor(&body);
    let (status, refused) = call(
        &d.state,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=flat&limit=5&before={}", url_encode(&cursor)),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
}

#[tokio::test]
async fn a_second_serve_in_a_row_is_corrected_by_its_own_refresh() {
    // Serving back to back keeps every correction: what changed upstream after the first
    // serve's refresh is shown by the second, provisionally, and put right by its refresh.
    let d = deployment("cache-serve-correct-again").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    d.served_reload(5).await;

    d.fake.edit(&d.ids[10], "message 10, corrected");
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut subscription = d.state.live.subscribe(&channel, None);
    while subscription.receiver.try_recv().is_ok() {}
    d.clock.advance(SECOND);
    let body = d.served_reload(5).await;
    assert_eq!(
        texts(&body)[3],
        "message 10",
        "the provisional page is the cache as it stood"
    );
    // Only the row that changed is corrected: a row merely seen again by a refresh is no
    // change, though its served copy carries a version the held copy keeps beside it.
    let corrected = async {
        let mut seen = Vec::new();
        loop {
            let live = subscription
                .receiver
                .recv()
                .await
                .expect("a live correction");
            seen.push((
                live.kind,
                live.message.id.clone(),
                live.message.content.clone(),
            ));
            if live.kind == LiveKind::Update && live.message.id == d.ids[10] {
                return seen;
            }
        }
    };
    let seen = tokio::time::timeout(Duration::from_secs(10), corrected)
        .await
        .expect("the second serve's refresh corrected it");
    assert_eq!(
        seen,
        [(
            LiveKind::Update,
            d.ids[10].clone(),
            "message 10, corrected".to_owned()
        )]
    );
    assert_eq!(counts(&d.state, "timeline_fallback").served, 2);
}

/// Percent-encode a cursor for a query string: enough for the envelope's own characters.
fn url_encode(raw: &str) -> String {
    raw.chars()
        .flat_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => vec![c],
            _ => format!("%{:02X}", u32::from(c)).chars().collect(),
        })
        .collect()
}

#[tokio::test]
async fn a_flat_page_off_a_bridge_is_never_served() {
    // Only a bridge's Flat list is a scope the cache can vouch for whole; Discord's own Flat
    // view is never answered from it, however fresh its Main scope is.
    let d = deployment("cache-serve-flat").await;
    d.fill_timeline().await;

    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    // Internal: HTTP Flat answers the held copy dated (`#3204`); never
    // proven-served is the in-band serve rule's claim.
    let mut request =
        tokio::spawn(
            async move { in_band(&state, READ_CHANNEL, ask(TimelineView::Flat, 5)).await },
        );
    assert!(
        tokio::time::timeout(AT_ONCE, &mut request).await.is_err(),
        "a Flat page here waits for the provider"
    );
    held.release.send(()).expect("the read is waiting");
    request.await.expect("the request ran");
    settled(&d.state).await;
    assert_eq!(counts(&d.state, "timeline_fallback").served, 0);
}

#[tokio::test]
async fn a_provider_whose_account_is_unchecked_is_not_served() {
    // Rows read as one account must never be handed back as another's: between a credential
    // swap and the new account being checked against the file, every read goes upstream,
    // however well the cache would otherwise serve it.
    let dir = TempDir::new("cache-serve-unverified");
    let (mut state, fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 0..12 {
        fake.seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    let chat = Arc::new(TimelineChat::new(fake));
    let counting = Arc::new(CountingChat::new(chat.clone()));
    state.replace_chat(counting.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    clock.advance(2 * HOUR);

    // The provider stops answering which account it is, and the check starts over.
    for _ in 0..8 {
        counting.fail_next(
            "identity",
            None,
            ChatError::Transport("the identity read is down".to_owned()),
        );
    }
    state.message_cache.reverify();
    assert_ne!(
        state.message_cache.verification(LEGACY),
        Verification::Verified,
        "unchecked again from this start of the check"
    );

    let held = chat.hold_next_timeline();
    let request_state = state.clone();
    // Internal: HTTP answers the unverified gate dated at once; the
    // serve rule is held to the in-band path.
    let mut request = tokio::spawn(async move {
        in_band(&request_state, READ_CHANNEL, ask(TimelineView::Main, 5)).await
    });
    assert!(
        tokio::time::timeout(AT_ONCE, &mut request).await.is_err(),
        "unchecked, the reload waits for the provider"
    );
    held.release.send(()).expect("the read is waiting");
    request.await.expect("the request ran");
    settled(&state).await;
    assert_eq!(counts(&state, "timeline_fallback").served, 0);
}

const SLACK: &str = "slack";
const SLACK_CH: &str = "C0000MAIN1";

fn slack_ms(seconds: i64) -> i64 {
    (slack_fake::BASE_SECS + seconds) * 1_000
}

/// A Slack channel of six messages a minute apart, filled into a cache read by `clock`.
async fn slack_deployment(tag: &str) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    fixture.history.insert(
        SLACK_CH.to_owned(),
        (0..6)
            .map(|n| {
                slack_fake::profiled(
                    &slack_fake::ts(n * 60, 0),
                    "UADA00001",
                    "Ada",
                    &format!("message {n}"),
                )
            })
            .collect(),
    );
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    (state, fake, clock, dir)
}

/// Rewrite one held message's text upstream, in the fake's history: the cache hears nothing.
fn slack_edit(fake: &slack_fake::Fake, at_seconds: i64, text: &str) {
    let mut state = fake.state.lock().expect("the fake's state");
    let history = state.history.get_mut(SLACK_CH).expect("the channel");
    let message = history
        .iter_mut()
        .find(|message| message["ts"] == slack_fake::ts(at_seconds, 0))
        .expect("the message");
    message["text"] = Value::String(text.to_owned());
}

#[tokio::test]
async fn a_slack_window_is_never_served_and_a_slack_main_page_is() {
    // Requirement (c) of #297 cache-coverage-races: a Slack window upstream carries thread
    // replies the cache keeps in their threads alone, so it is not served at all in this
    // build, while a Main timeline page is the conversation's own history and may be.
    let (state, fake, clock, _dir) = slack_deployment("cache-serve-slack").await;

    // The window, five seconds after the fill — fresh enough to serve on any other shape.
    // An edit upstream since the fill settles which answer came back.
    clock.advance(5 * SECOND);
    slack_edit(&fake, 300, "message 5, edited upstream");
    let body = ok(&state, &path(SLACK_CH, "/messages?limit=2"), WRITE_TOKEN).await;
    assert_eq!(
        texts(&body),
        ["message 4", "message 5, edited upstream"],
        "the window was the provider's own answer"
    );
    settled(&state).await;
    assert_eq!(counts(&state, "messages").served, 0);

    // The Main page, against an edit the cache has not heard of: provisional first, and the
    // refresh behind it brings the correction, which the next reload, served again, shows.
    clock.advance(HOUR);
    slack_edit(&fake, 240, "message 4, edited upstream");
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=2"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body),
        ["message 4", "message 5, edited upstream"],
        "the Main page as the cache holds it, before its refresh lands"
    );
    refreshed(&state, SLACK_CH, 2).await;
    assert_eq!(counts(&state, "timeline_fallback").served, 1);
    clock.advance(SECOND);
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=2"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body),
        ["message 4, edited upstream", "message 5, edited upstream"]
    );
    settled(&state).await;
    assert_eq!(
        counts(&state, "timeline_fallback").served,
        2,
        "`#510 cache-serve-every-read`: served again, back to back"
    );

    // Its own cursor steps back past the provider's newest page into Slack's history. (`#650
    // cache-first-older-reads`: the copy proves nothing between the fill's settled stretch and
    // this page, so the step is the provider's.)
    let cursor = served_cursor(&body);
    let older = step_landed(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=main&limit=2&before={}", url_encode(&cursor)),
        ),
        &cursor,
    )
    .await;
    assert_eq!(texts(&older), ["message 2", "message 3"], "{older}");
    assert_eq!(older["has_more"], true, "{older}");
    // The walk behind the pending step re-lists, as an `older` step's
    // does, so the landed page carries this server's cursor — and it
    // walks on to the start, nothing skipped or repeated.
    let next = served_cursor(&older);
    let oldest = step_landed(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=main&limit=2&before={}", url_encode(&next)),
        ),
        &next,
    )
    .await;
    assert_eq!(texts(&oldest), ["message 0", "message 1"], "{oldest}");
}

// --- `#605 server-side-search`: the server's own copy, searched ---------------------------------

fn search_path(channel: &str, query: &str) -> String {
    path(channel, &format!("/search?q={}&tz=UTC", url_encode(query)))
}

fn hit_texts(body: &Value) -> Vec<String> {
    body["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|m| m["content"].as_str().expect("content").to_owned())
        .collect()
}

#[tokio::test]
async fn a_search_of_the_servers_copy_finds_what_it_holds_newest_first_and_pages_on() {
    let d = deployment("cache-search-hits").await;
    d.fill_timeline().await;

    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "MESSAGE 1"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        hit_texts(&body),
        ["message 11", "message 10", "message 1"],
        "case-insensitive substrings, newest first: {body}"
    );
    assert_eq!(body["upstream"], "none");
    let scope = &body["scopes"][0];
    assert_eq!(scope["state"], "searched", "{scope}");
    assert_eq!(scope["channel"]["id"], READ_CHANNEL);
    assert_eq!(scope["examined"], 12, "{scope}");
    assert!(
        scope["resume_below_ms"].is_null(),
        "the whole copy was searched"
    );
    assert!(body["resume_below_ms"].is_null());
    let timeline = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let read = timeline["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["id"] == body["hits"][0]["id"])
        .expect("the timeline holds the hit");
    for field in ["content_html", "spoken_time", "spoken_content", "noise"] {
        assert_eq!(
            body["hits"][0][field], read[field],
            "{field}: rendered as a timeline's messages are"
        );
    }
    assert!(
        body["hits"][0]["observed_ms"].is_i64(),
        "a copy says when it was read"
    );

    // The language: OR, a phrase, and a negation.
    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "\"message 2\" OR \"message 3\" -ada"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        hit_texts(&body),
        Vec::<String>::new(),
        "every author is Ada"
    );
    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "\"message 2\" OR \"message 3\""),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&body), ["message 3", "message 2"]);

    // A limit cuts on a whole millisecond and says where to resume; the next answer, below it,
    // goes on with nothing skipped and nothing repeated.
    let first = ok(
        &d.state,
        &format!("{}&limit=2", search_path(READ_CHANNEL, "message")),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&first), ["message 11", "message 10"]);
    let resume = first["resume_below_ms"].as_i64().expect("more to search");
    let next = ok(
        &d.state,
        &format!(
            "{}&limit=2&below={resume}",
            search_path(READ_CHANNEL, "message")
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&next), ["message 9", "message 8"]);
}

#[tokio::test]
async fn a_search_names_which_of_its_hits_the_reader_has_dismissed() {
    // `#3506 mobile-search-unread-only`: the page's own dismissal
    // set only covers its window, so a far hit would stand under Unread only
    // as a guess. Each scope names the marks among the hits it actually
    // hands out, an empty list included, and the search records nothing.
    let d = deployment("cache-search-dismissed").await;
    d.fill_timeline().await;
    let all = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    let id_of = |text: &str| {
        all["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .find(|m| m["content"] == text)
            .and_then(|m| m["id"].as_str())
            .expect("the message")
            .to_owned()
    };
    let channel = ChannelId(READ_CHANNEL.to_owned());
    // One hit of the search below, and one message that search won't hand out.
    d.state
        .store
        .dismiss(
            &channel,
            &[
                MessageId(id_of("message 10")),
                MessageId(id_of("message 5")),
            ],
        )
        .await
        .expect("the marks are stored");
    let before = d.state.store.dismissals(&channel).await.expect("reads");
    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "MESSAGE 1"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&body), ["message 11", "message 10", "message 1"]);
    assert_eq!(
        body["scopes"][0]["dismissed"],
        serde_json::json!([id_of("message 10")]),
        "the scope didn't name exactly the dismissed hits it handed out: {body}"
    );
    // A searched channel whose hits are all waiting says so with an empty
    // list, which is how the page tells it from a server that can't say.
    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "message 3"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        body["scopes"][0]["dismissed"],
        serde_json::json!([]),
        "{body}"
    );
    // The page asks as a reader too, and searching the copy decided nothing.
    let body = ok(
        &d.state,
        &search_path(READ_CHANNEL, "MESSAGE 1"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        body["scopes"][0]["dismissed"],
        serde_json::json!([id_of("message 10")]),
        "{body}"
    );
    assert_eq!(
        d.state.store.dismissals(&channel).await.expect("reads"),
        before,
        "a search recorded read state"
    );
}

#[tokio::test]
async fn a_search_answers_an_undecided_own_message_as_read() {
    // `#3506 mobile-search-unread-only`: the claim the page rests on when
    // an old own message doesn't stand under Unread only. Ada is the owner
    // here and no read has met her messages — the cache was filled as a
    // reader, who decides nothing — so the search itself is the first thing
    // to meet them, apart from the sightings the background fill queued.
    // That queue is exactly where this went wrong: `dismissed_within` read
    // the store's marks first, settling then decided the queued sightings
    // and left nothing undecided to answer, so the search called the
    // owner's own messages waiting from both sides at once.
    let text = testing::config_toml().replace(
        "[discord]\n",
        "[discord]\nowner_user_id = \"2000000000000000001\"\n",
    );
    let d = deployment_from("cache-search-own", &text).await;
    let channel = ChannelId(READ_CHANNEL.to_owned());
    ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
        READ_TOKEN,
    )
    .await;
    filled(&d.state).await;
    assert!(
        d.state
            .store
            .dismissals(&channel)
            .await
            .expect("reads")
            .is_empty(),
        "the premise: a reader's fill decided the owner's messages"
    );
    for token in [READ_TOKEN, WRITE_TOKEN] {
        let body = ok(&d.state, &search_path(READ_CHANNEL, "MESSAGE 1"), token).await;
        assert_eq!(hit_texts(&body), ["message 11", "message 10", "message 1"]);
        let hits: Vec<&str> = body["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .filter_map(|hit| hit["id"].as_str())
            .collect();
        let named: Vec<&str> = body["scopes"][0]["dismissed"]
            .as_array()
            .unwrap_or_else(|| panic!("no dismissed list: {body}"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            named.len(),
            hits.len(),
            "an undecided own hit wasn't answered as read: {body}"
        );
        assert!(
            hits.iter().all(|id| named.contains(id)),
            "the scope named other ids than its hits: {body}"
        );
        // The hub's queued sightings are the server's own, and any read
        // lets it decide them (`own_read`); what the search mustn't do is
        // decide a message on its own account, which the lowered caller
        // is what holds. Either token therefore leaves the same store.
        assert_eq!(
            d.state
                .store
                .dismissals(&channel)
                .await
                .expect("reads")
                .len(),
            d.ids.len(),
            "the queued sightings weren't the ones decided"
        );
    }
}

#[tokio::test]
async fn a_search_of_the_servers_copy_keeps_the_serving_rules_and_says_which_refused() {
    let d = deployment("cache-search-gates").await;
    d.fill_timeline().await;
    let reason = |body: &Value| body["scopes"][0]["reason"].as_str().map(str::to_owned);

    // Serving is always on (`#2846`): the copy is searched.
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(body["scopes"][0]["state"], "searched", "{body}");
    assert_eq!(hit_texts(&body).len(), 12, "{body}");

    // `#1338 vibe-talk-search-cli`: search is a read, so the read token is answered from the
    // copy exactly as the write token is — and the search records no heading tags doing it.
    let headings_before = d.state.headings.authors();
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), READ_TOKEN).await;
    assert_eq!(body["scopes"][0]["state"], "searched", "{body}");
    assert_eq!(hit_texts(&body).len(), 12, "{body}");
    assert_eq!(
        d.state.headings.authors(),
        headings_before,
        "a read-scope search left the heading record untouched"
    );

    // A channel in doubt is not searched.
    let cache = d.state.message_cache.cache().expect("installed");
    let chan = ChanKey::new(LEGACY, READ_CHANNEL);
    cache.block_channel(&chan);
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(reason(&body).as_deref(), Some("in_doubt"), "{body}");
    assert!(hit_texts(&body).is_empty());
    cache.unblock(&chan, None);
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(
        hit_texts(&body).len(),
        12,
        "searched again once the doubt is gone"
    );

    // An offer for the channel dropped: what was seen before it may be an edit or a deletion
    // behind, so it is handed out flagged stale with the drop's time until a read sees it
    // again (`#1533 vibe-talk-record-completeness`) — never hidden, never vouched for.
    d.clock.advance(SECOND);
    cache.mark_suspect(&chan);
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(hit_texts(&body).len(), 12, "{body}");
    assert_eq!(body["scopes"][0]["stale"], 12, "{body}");
    assert_eq!(body["scopes"][0]["withheld"], 0, "{body}");
    d.clock.advance(SECOND);
    d.fill_timeline().await;
    let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(
        hit_texts(&body).len(),
        12,
        "a read since the drop vouches for them again: {body}"
    );

    // An account not checked against the file: nothing of it is handed out.
    d.state.message_cache.reverify();
    if d.state.message_cache.verification(LEGACY) != Verification::Verified {
        let body = ok(&d.state, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
        assert_eq!(reason(&body).as_deref(), Some("unverified"), "{body}");
    }

    // What is not a search, and what is not a channel here.
    let (status, _) = call(&d.state, &search_path(READ_CHANNEL, "  "), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a query with no term");
    let (status, _) = call(&d.state, &search_path("9999999999", "message"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // No cache at all.
    let (bare, _fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let body = ok(&bare, &search_path(READ_CHANNEL, "message"), WRITE_TOKEN).await;
    assert_eq!(reason(&body).as_deref(), Some("no_cache"), "{body}");
}

#[tokio::test]
async fn all_channels_searches_every_channel_the_server_answers_for() {
    let d = deployment("cache-search-all").await;
    d.fill_timeline().await;
    let body = ok(&d.state, "/api/v1/search?q=message%205&tz=UTC", WRITE_TOKEN).await;
    assert_eq!(hit_texts(&body), ["message 5"], "{body}");
    assert_eq!(body["hits"][0]["channel_id"], READ_CHANNEL);
    let scopes = body["scopes"].as_array().expect("scopes");
    assert!(
        scopes.len() >= 2,
        "every configured channel has a scope: {body}"
    );
    assert!(scopes
        .iter()
        .any(|scope| scope["channel"]["id"] == READ_CHANNEL && scope["state"] == "searched"));
}

#[tokio::test]
async fn a_channel_hidden_from_the_picker_still_searches_and_reads_in_the_cli() {
    // `#3418 hide-channel`, over a real cache: hiding is a synced setting about the
    // picker, so the server's search finds the channel's messages and the cache-only
    // CLI reads them, exactly as before. Removing the same channel then sweeps its
    // rows (`#208`), and neither surface can find it — which is the owner's whole
    // distinction, proved on one channel in one test.
    let d = deployment("cache-search-picker-hidden").await;
    d.fill_timeline().await;
    let send = |method: &str, uri: String, body: Option<Value>| {
        let state = d.state.clone();
        let method = method.to_owned();
        async move {
            let mut builder = Request::builder()
                .method(method.as_str())
                .uri(uri)
                .header("authorization", format!("Bearer {WRITE_TOKEN}"));
            let request = match body {
                Some(json) => builder
                    .header("content-type", "application/json")
                    .body(Body::from(json.to_string()))
                    .expect("request"),
                None => {
                    builder = builder.header("accept", "application/json");
                    builder.body(Body::empty()).expect("request")
                }
            };
            let response = vibe_talk::http::router(state)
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
                serde_json::from_slice::<Value>(&bytes).expect("JSON"),
            )
        }
    };
    let (status, body) = send(
        "PUT",
        "/api/v1/client-settings".to_owned(),
        Some(serde_json::json!({
            "set": [{ "key": "vibe-talk.voice.picker-hidden-channels",
                      "value": format!("[\"{READ_CHANNEL}\"]"), "updated_ms": 0 }],
            "seed": [],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let body = ok(&d.state, "/api/v1/search?q=message%205&tz=UTC", WRITE_TOKEN).await;
    assert_eq!(
        hit_texts(&body),
        ["message 5"],
        "search lost a hidden channel: {body}"
    );
    assert!(body["scopes"]
        .as_array()
        .expect("scopes")
        .iter()
        .any(|scope| { scope["channel"]["id"] == READ_CHANNEL && scope["state"] == "searched" }));

    // The CLI, over this deployment's own cache file.
    let config = d._dir.path().join("app.toml");
    std::fs::write(
        &config,
        format!(
            "[[channels]]\nid = \"{READ_CHANNEL}\"\nlabel = \"build noise\"\n\n[owner]\nuser_ids = [\"UOWNER\"]\n"
        ),
    )
    .expect("config");
    let cache = d
        ._dir
        .path()
        .join("message-cache")
        .join("message-cache.sqlite3");
    let cli = |config: &std::path::Path, cache: &std::path::Path| {
        let options = vibe_talk::read_cli::parse_search(vec![
            "message 5".to_owned(),
            "--hours".to_owned(),
            "24".to_owned(),
            "--config".to_owned(),
            config.display().to_string(),
            "--cache".to_owned(),
            cache.display().to_string(),
        ])
        .expect("parse")
        .expect("options");
        async move {
            vibe_talk::read_cli::search_at(options, T0 + HOUR)
                .await
                .expect("the CLI searches")
        }
    };
    let found = cli(&config, &cache).await;
    assert!(
        found.contains("message 5"),
        "the CLI lost a hidden channel: {found}"
    );

    let (status, body) = send("DELETE", format!("/api/v1/channels/{READ_CHANNEL}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    settled(&d.state).await;
    let body = ok(&d.state, "/api/v1/search?q=message%205&tz=UTC", WRITE_TOKEN).await;
    assert!(
        hit_texts(&body).is_empty(),
        "search kept a removed channel: {body}"
    );
    assert!(!body["scopes"]
        .as_array()
        .expect("scopes")
        .iter()
        .any(|scope| { scope["channel"]["id"] == READ_CHANNEL }));
    let found = cli(&config, &cache).await;
    assert!(
        !found.contains("message 5"),
        "the CLI kept a removed channel: {found}"
    );
}

/// `#2425 vibe-talk-search-date-filter`: what one channel's scope says it examined.
fn examined(body: &Value) -> i64 {
    body["scopes"][0]["examined"].as_i64().expect("examined")
}

#[tokio::test]
async fn a_dated_search_reads_only_its_window_and_counts_only_what_it_read() {
    // `#2425 vibe-talk-search-date-filter`: the query's dates bound the rows the server reads,
    // on the one-channel route and the all-channels route alike: a row outside the window is
    // not a hit, is not counted in `examined`, and paging never crosses the bound.
    const DAY: i64 = 24 * HOUR;
    let d = deployment("cache-search-window").await;
    let read = ChannelId(READ_CHANNEL.to_owned());
    // The fixture's twelve rows are on 2026-08-18; three older ones, 3, 9 and 30 days back.
    for back in [3, 9, 30] {
        d.fake.seed_at(
            &read,
            "Ada",
            &format!("message old {back}"),
            T0 - back * DAY,
        );
    }
    d.fill_timeline().await;
    let search = |query: &str| {
        let uri = search_path(READ_CHANNEL, query);
        let state = d.state.clone();
        async move { ok(&state, &uri, WRITE_TOKEN).await }
    };

    let body = search("message").await;
    assert_eq!(
        (hit_texts(&body).len(), examined(&body)),
        (15, 15),
        "{body}"
    );

    // after: includes its day; the two rows older than 2026-08-10 are never read.
    let body = search("message after:2026-08-10").await;
    assert_eq!(examined(&body), 13, "{body}");
    assert_eq!(
        hit_texts(&body).last().map(String::as_str),
        Some("message old 3")
    );
    assert!(body["scopes"][0]["resume_below_ms"].is_null(), "{body}");
    // before: excludes its day.
    let body = search("message before:2026-08-18").await;
    assert_eq!(
        hit_texts(&body),
        ["message old 3", "message old 9", "message old 30"]
    );
    assert_eq!(examined(&body), 3, "{body}");
    // Both: a closed range; a negated date bounds the other side.
    let body = search("message after:2026-08-10 before:2026-08-18").await;
    assert_eq!(
        (hit_texts(&body), examined(&body)),
        (vec!["message old 3".to_owned()], 1)
    );
    let body = search("message -after:2026-08-10").await;
    assert_eq!(hit_texts(&body), ["message old 9", "message old 30"]);
    assert_eq!(examined(&body), 2, "{body}");
    // A date alone is a search (Q3), and a date under OR bounds nothing.
    let body = search("after:2026-08-18").await;
    assert_eq!(
        (hit_texts(&body).len(), examined(&body)),
        (12, 12),
        "{body}"
    );
    let body = search("zzz OR after:2026-08-18").await;
    assert_eq!(
        (hit_texts(&body).len(), examined(&body)),
        (12, 15),
        "{body}"
    );
    // An empty window answers empty, having read nothing; it is not an error.
    let body = search("message after:2026-08-18 before:2026-08-10").await;
    assert_eq!((hit_texts(&body).len(), examined(&body)), (0, 0), "{body}");
    // A relative day is read against the server's today, months after every row here.
    let body = search("message after:7d").await;
    assert_eq!((hit_texts(&body).len(), examined(&body)), (0, 0), "{body}");
    let body = search("message before:yesterday").await;
    assert_eq!(
        (hit_texts(&body).len(), examined(&body)),
        (15, 15),
        "{body}"
    );
    // An invalid date is a word, never an error (and no row holds that word).
    let body = search("message after:7w").await;
    assert!(hit_texts(&body).is_empty(), "{body}");
    assert_eq!(body["scopes"][0]["state"], "searched", "{body}");

    // Paging stays inside the window: a limit cuts, and the next answer goes on below it,
    // never past the bound.
    let first = ok(
        &d.state,
        &format!(
            "{}&limit=12",
            search_path(READ_CHANNEL, "message after:2026-08-10")
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&first).len(), 12);
    let resume = first["resume_below_ms"].as_i64().expect("more to search");
    let next = ok(
        &d.state,
        &format!(
            "{}&below={resume}",
            search_path(READ_CHANNEL, "message after:2026-08-10")
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&next), ["message old 3"], "{next}");
    assert_eq!(examined(&next), 1, "{next}");
    assert!(next["resume_below_ms"].is_null(), "{next}");

    // The all-channels route bounds every channel the same way.
    let body = ok(
        &d.state,
        &format!(
            "/api/v1/search?q={}&tz=UTC",
            url_encode("message after:2026-08-10 before:2026-08-18")
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&body), ["message old 3"], "{body}");
    let scope = body["scopes"]
        .as_array()
        .expect("scopes")
        .iter()
        .find(|scope| scope["channel"]["id"] == READ_CHANNEL)
        .expect("the read channel's scope");
    assert_eq!(scope["examined"], 1, "{scope}");
}

#[tokio::test]
async fn a_slack_search_finds_replies_in_their_threads_and_withholds_a_thread_in_doubt() {
    let (state, fake, clock, _dir) = slack_deployment("cache-search-slack").await;
    // Message 2 becomes the root of a thread with two replies, read in the thread view.
    let root = slack_fake::ts(120, 0);
    {
        let mut fixture = fake.state.lock().expect("the fake's state");
        let mut message = fixture.history[SLACK_CH][2].clone();
        let replies = [
            (slack_fake::ts(130, 0), "a heron by the river".to_owned()),
            (slack_fake::ts(140, 0), "and a kingfisher".to_owned()),
        ];
        slack_fake::thread(&mut fixture, SLACK_CH, &mut message, &replies);
        fixture.history.get_mut(SLACK_CH).expect("the channel")[2] = message;
    }
    clock.advance(SECOND);
    ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;

    let body = ok(&state, &search_path(SLACK_CH, "HERON"), WRITE_TOKEN).await;
    assert_eq!(hit_texts(&body), ["a heron by the river"], "{body}");
    assert_eq!(body["hits"][0]["thread"]["id"], root.as_str());
    let scope = &body["scopes"][0];
    assert_eq!(
        scope["top_level_only"], true,
        "replies are not covered by Main's claims"
    );
    assert_eq!(scope["withheld"], 0);

    // The thread in doubt: its replies are not handed out, and the scope says how many.
    let cache = state.message_cache.cache().expect("installed");
    let chan = ChanKey::new(SLACK, SLACK_CH);
    let thread = vibe_talk::cache::Scope::Thread(root.clone());
    cache.block_scope(&chan, &thread);
    let body = ok(&state, &search_path(SLACK_CH, "heron"), WRITE_TOKEN).await;
    assert!(hit_texts(&body).is_empty(), "{body}");
    assert_eq!(body["scopes"][0]["withheld"], 1, "{body}");
    assert_eq!(body["scopes"][0]["state"], "searched");
    cache.unblock(&chan, Some(&thread));
}

#[tokio::test]
async fn a_search_partitions_main_and_threads_disjointly_and_themes_is_a_subset_of_theme() {
    // `#2200 vibe-talk-search-tab-counts-match-cards`, through the real
    // route: Main is top-level messages, Threads is replies only, the two
    // are disjoint, and "themes" (substring) is a strict subset of "theme"
    // on the server exactly as on the page.
    let (state, fake, clock, _dir) = slack_deployment("cache-search-2200").await;
    slack_edit(&fake, 0, "theme announcement");
    slack_edit(&fake, 60, "unrelated words");
    slack_edit(&fake, 120, "themes root");
    slack_edit(&fake, 180, "themes on main");
    slack_edit(&fake, 240, "plain answer");
    let root = slack_fake::ts(120, 0);
    {
        let mut fixture = fake.state.lock().expect("the fake's state");
        let mut message = fixture.history[SLACK_CH][2].clone();
        let replies = [
            (slack_fake::ts(130, 0), "a theme reply".to_owned()),
            (slack_fake::ts(140, 0), "more themes reply".to_owned()),
        ];
        slack_fake::thread(&mut fixture, SLACK_CH, &mut message, &replies);
        fixture.history.get_mut(SLACK_CH).expect("the channel")[2] = message;
    }
    clock.advance(SECOND);
    // A re-read of Main, so the cache holds the edited texts, then the
    // thread read that fills the replies.
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;

    let partition = |body: &Value| {
        let mut main = Vec::new();
        let mut threads = Vec::new();
        for hit in body["hits"].as_array().expect("hits") {
            let text = hit["content"].as_str().expect("content").to_owned();
            match hit["thread"].as_object() {
                Some(thread) if thread["is_root"] == Value::Bool(false) => threads.push(text),
                _ => main.push(text),
            }
        }
        (main, threads)
    };
    let theme = ok(&state, &search_path(SLACK_CH, "theme"), WRITE_TOKEN).await;
    let (main, threads) = partition(&theme);
    assert_eq!(
        main.len(),
        3,
        "top-level theme hits (root included): {theme}"
    );
    assert_eq!(threads.len(), 2, "reply theme hits: {theme}");
    let ids: Vec<&str> = theme["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|hit| hit["id"].as_str().expect("id"))
        .collect();
    let mut deduped = ids.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(
        ids.len(),
        deduped.len(),
        "a hit stands in both buckets: {theme}"
    );
    assert_eq!(
        ids.len(),
        main.len() + threads.len(),
        "the buckets do not sum to the total: {theme}"
    );

    let themes = ok(&state, &search_path(SLACK_CH, "themes"), WRITE_TOKEN).await;
    let (main_s, threads_s) = partition(&themes);
    assert_eq!(main_s.len(), 2, "top-level themes hits: {themes}");
    assert_eq!(threads_s.len(), 1, "reply themes hits: {themes}");
    for text in main_s.iter().chain(threads_s.iter()) {
        assert!(
            main.iter().chain(threads.iter()).any(|hit| hit == text),
            "a themes hit is not a theme hit (the rules differ): {text}"
        );
    }
}

#[tokio::test]
async fn a_thread_scope_search_asks_from_the_newest_and_never_reads_upstream() {
    // `#2251 vibe-talk-search-current-view-scope`, through the real route
    // with the page's exact request for a thread view: no `below` floor, so
    // main and the other threads answer whole (a main message newer than the
    // thread's root included) — and the answer comes from the server's own
    // copy alone: not one call to the chat service, however often it is
    // asked (owner quota; the poll storm of 2026-11-10).
    let (state, fake, clock, _dir) = slack_deployment("cache-search-2251").await;
    slack_edit(&fake, 0, "an early quokka on main");
    slack_edit(&fake, 60, "unrelated words");
    slack_edit(&fake, 120, "thread one root: the quokka plan");
    slack_edit(&fake, 180, "thread two root");
    slack_edit(&fake, 240, "a late quokka on main");
    let one = slack_fake::ts(120, 0);
    let two = slack_fake::ts(180, 0);
    {
        let mut fixture = fake.state.lock().expect("the fake's state");
        for (index, replies) in [
            (
                2,
                vec![
                    (
                        slack_fake::ts(130, 0),
                        "a quokka reply in thread one".to_owned(),
                    ),
                    (
                        slack_fake::ts(140, 0),
                        "a plain reply in thread one".to_owned(),
                    ),
                ],
            ),
            (
                3,
                vec![(
                    slack_fake::ts(190, 0),
                    "a quokka reply in thread two".to_owned(),
                )],
            ),
        ] {
            let mut message = fixture.history[SLACK_CH][index].clone();
            slack_fake::thread(&mut fixture, SLACK_CH, &mut message, &replies);
            fixture.history.get_mut(SLACK_CH).expect("the channel")[index] = message;
        }
    }
    clock.advance(SECOND);
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    for root in [&one, &two] {
        ok(
            &state,
            &path(
                SLACK_CH,
                &format!("/timeline?view=thread&thread_id={root}&limit=50"),
            ),
            WRITE_TOKEN,
        )
        .await;
        filled(&state).await;
    }

    let upstream = || {
        fake.state
            .lock()
            .expect("the fake's state")
            .calls
            .values()
            .sum::<usize>()
    };
    let before = upstream();
    // The page's thread-view ask: `q` and `tz`, no `below`.
    let ask = search_path(SLACK_CH, "quokka");
    assert!(!ask.contains("below="), "{ask}");
    let body = ok(&state, &ask, WRITE_TOKEN).await;
    let mut texts = hit_texts(&body);
    texts.sort();
    assert_eq!(
        texts,
        [
            "a late quokka on main",
            "a quokka reply in thread one",
            "a quokka reply in thread two",
            "an early quokka on main",
            "thread one root: the quokka plan",
        ],
        "{body}"
    );
    // Asked again (entering another thread, a reload), still nothing upstream.
    for _ in 0..3 {
        ok(&state, &ask, WRITE_TOKEN).await;
    }
    settled(&state).await;
    assert_eq!(
        upstream(),
        before,
        "a thread-scope search called the chat service"
    );
    // NEGATIVE CONTROL: the counter does count — with no copy open, a
    // timeline read is dated empty (`#3204`) and the read behind it
    // reaches the chat service and moves it.
    state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");
    state.read_ahead.clear();
    clock.advance(SECOND);
    state.refresh_schedule.age(Duration::from_secs(3600));
    state.landed.age(Duration::from_secs(3600));
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    assert!(
        upstream() > before,
        "the upstream counter missed a real read"
    );
}

// --- `#611 timeline-read-failures`: the cache stands in for a provider that fails or is slow ----

/// A rate limit that did not clear in its budget, as the Slack client reports one.
fn rate_limited() -> ChatError {
    ChatError::RateLimited(vibe_talk::chat::RateLimitExhausted {
        provider: "slack",
        route: "conversations.history".to_owned(),
        attempts: 5,
        waited: Duration::from_secs(5),
        budget: Duration::from_secs(30),
        retry_after: Duration::from_secs(1),
        global: false,
    })
}

/// The forward cursor a newest read of the read channel's Main hands back.
async fn forward_cursor(d: &Deployment) -> String {
    // Cold and decoupled (`#3204`): the first read is the dated miss,
    // the read behind it lands the provider page, and the next read
    // takes it. Neither its landed page nor its schedule slot is left
    // behind, as an in-band fill left neither.
    let newest = path(READ_CHANNEL, "/timeline?view=main&limit=50");
    ok(&d.state, &newest, WRITE_TOKEN).await;
    landed(
        &d.state,
        &newest_key(READ_CHANNEL, TimelineView::Main, 50),
        None,
    )
    .await;
    let body = ok(&d.state, &newest, WRITE_TOKEN).await;
    assert!(
        body.get("refresh_failed").is_none(),
        "the provider page that filled the copy: {body}"
    );
    filled(&d.state).await;
    body["next_after"]
        .as_str()
        .expect("a newest page hands back a forward cursor")
        .to_owned()
}

#[tokio::test]
async fn a_read_the_provider_fails_is_answered_from_the_cache_and_says_it_could_not_refresh() {
    let d = deployment("stand-in-failed").await;
    let after = forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    d.chat.fail_timelines(Some(rate_limited()));
    let reads = d.chat.timeline_reads();

    // A catch-up read, which the cache never proven-serves: it used to be a 502. Untagged
    // HTTP is page-shaped now (`#3204`), so the held copy answers dated at once and the
    // failing read runs behind it.
    let capture = vibe_talk::testing::LogCapture::start();
    let body = ok(
        &d.state,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=main&limit=50&after={after}"),
        ),
        WRITE_TOKEN,
    )
    .await;
    quiet(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
    )
    .await;
    assert_eq!(d.chat.timeline_reads(), reads + 1, "one read went upstream");
    assert_eq!(
        texts(&body).len(),
        12,
        "every message the cache holds of Main: {body}"
    );
    assert!(
        body.get("delta").is_none(),
        "a newest page, not a delta: {body}"
    );
    assert!(
        body["refresh_failed"].is_string(),
        "the page is told it stands in while the provider is read: {body}"
    );
    assert!(body["as_of"].is_string(), "and how old the copy is: {body}");
    assert!(
        body.get("settled_below_ms").is_none(),
        "a stand-in proves nothing by what it lacks: {body}"
    );
    assert!(
        body["next_after"].is_string(),
        "it can be continued forward: {body}"
    );
    assert!(
        body["next_before"].is_null(),
        "a full history proves the start, so no way back stands: {body}"
    );
    settled(&d.state).await;
    let text = capture.text();
    assert!(
        text.contains("served_from=\"cache-first\""),
        "the dated answer is logged as the copy's: {text}"
    );
    assert!(
        text.contains("the read behind a page answered from the message cache failed"),
        "and its failing read behind is logged: {text}"
    );
    assert!(
        !text.contains("server error"),
        "no 5xx was answered: {text}"
    );
}

#[tokio::test]
async fn a_read_no_copy_can_answer_is_dated_empty_and_the_log_says_the_read_behind_failed() {
    let d = deployment("stand-in-off").await;
    let after = forward_cursor(&d).await;
    // No cache open and the provider failing (`#3204`): not a 502 the
    // reader waits for, but a dated empty incomplete delta naming the
    // unavailable copy; the failure behind it is logged, once, with
    // no server-error line for the request it did not fail.
    d.state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");
    d.chat.fail_timelines(Some(rate_limited()));
    let capture = vibe_talk::testing::LogCapture::start();
    let (status, body) = call(
        &d.state,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=main&limit=50&after={after}&reason=side"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"],
        "This server's saved messages are unavailable right now; this view is being read.",
        "{body}"
    );
    assert_eq!(body["delta"]["complete"], false, "{body}");
    assert_eq!(body["has_more"], true, "{body}");
    assert!(body.get("settled_below_ms").is_none(), "{body}");
    quiet(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
    )
    .await;
    let text = capture.text();
    assert!(
        text.contains("the read behind a page answered from the message cache failed"),
        "the behind failure is logged: {text}"
    );
    assert!(
        !text.contains("server error"),
        "no 5xx was answered: {text}"
    );
}
#[tokio::test]
async fn an_access_answer_is_never_hidden_behind_the_cache() {
    let d = deployment("stand-in-forbidden").await;
    let after = forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    d.chat.fail_timelines(Some(ChatError::Status {
        status: 403,
        body: "conversations.history answered not_in_channel".to_owned(),
    }));
    let poll = path(
        READ_CHANNEL,
        &format!("/timeline?view=main&limit=50&after={after}"),
    );
    // Decoupled (`#3204`): the held copy answers dated first, claiming
    // no proof — and the access answer the read behind it meets is
    // kept, so the very next read is that refusal, never hidden.
    let body = ok(&d.state, &poll, WRITE_TOKEN).await;
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert!(body["refresh_failed"].is_string(), "{body}");
    assert!(body.get("settled_below_ms").is_none(), "{body}");
    landed(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
        Some(&after),
    )
    .await;
    let (status, body) = call(&d.state, &poll, WRITE_TOKEN).await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(body.get("refresh_failed").is_none(), "{body}");
}
#[tokio::test]
async fn a_slow_provider_is_answered_from_the_cache_at_once_one_read_at_a_time_and_its_read_runs_on(
) {
    let d = deployment("stand-in-slow").await;
    let after = forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    let reads = d.chat.timeline_reads();

    // Two placing catch-ups of one view behind a provider that does
    // not answer (`#2849` residual): both are answered from the held
    // copy dated while it is still held — the provider is given no
    // time first — and only one read goes upstream between them.
    let mut held = d.chat.hold_next_timeline();
    for reason in ["place", "reply-place"] {
        let body = tokio::time::timeout(
            WAIT,
            ok(
                &d.state,
                &path(
                    READ_CHANNEL,
                    &format!("/timeline?view=main&limit=50&after={after}&reason={reason}"),
                ),
                WRITE_TOKEN,
            ),
        )
        .await
        .expect("answered while the provider was held");
        assert!(body["refresh_failed"].is_string(), "{body}");
        assert!(body.get("settled_below_ms").is_none(), "{body}");
        assert_eq!(texts(&body).len(), 12, "{body}");
        if reason == "place" {
            (&mut held.entered)
                .await
                .expect("the one read behind reached the provider");
        }
    }
    assert_eq!(
        d.chat.timeline_reads(),
        reads + 1,
        "one read upstream, not one per reader"
    );

    // The read upstream was not abandoned: released, its delta lands
    // for the next read from the same cursor.
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
        Some(&after),
    )
    .await;
    let body = ok(
        &d.state,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=main&limit=50&after={after}&reason=poll"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(body["delta"].is_object(), "{body}");
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert_eq!(d.chat.timeline_reads(), reads + 1);
}

// --- `#614 timeline-read-failures`: side and counts reads under Slack's rate limits -------------

/// A Slack channel of six messages a minute apart, the second and fourth the roots of threads
/// (two replies and one), filled into a cache read by `clock` through a read of Main and of each
/// thread. `live_poll` makes the channel live-fed (its provider is polled; no poller runs here).
async fn slack_threads_deployment(
    tag: &str,
    live_poll: bool,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    slack_threads_deployment_with(tag, live_poll, "").await
}

/// [`slack_threads_deployment`] with `table` added to its configuration.
async fn slack_threads_deployment_with(
    tag: &str,
    live_poll: bool,
    table: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    slack_threads_deployment_opening(tag, live_poll, table, &[60, 180]).await
}

/// [`slack_threads_deployment_with`], reading only the threads rooted at `opened` (seconds into the
/// fixture) after Main: the others are known by their roots and reply counts alone, as a thread
/// live ingestion or Main brought is until someone opens it.
async fn slack_threads_deployment_opening(
    tag: &str,
    live_poll: bool,
    table: &str,
    opened: &[i64],
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let mut history: Vec<Value> = (0..6)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut history[1],
        &[
            (slack_fake::ts(70, 0), "first reply".to_owned()),
            (slack_fake::ts(80, 0), "second reply".to_owned()),
        ],
    );
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut history[3],
        &[(slack_fake::ts(200, 0), "only reply".to_owned())],
    );
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"
{poll}

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
{table}
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
        poll = if live_poll {
            "live_poll_seconds = 30"
        } else {
            ""
        },
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    for &root in opened {
        ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=thread&thread_id={}&limit=50",
                    slack_fake::ts(root, 0)
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
    }
    filled(&state).await;
    (state, fake, clock, dir)
}

/// A Slack channel narrowed to one thread (`#2849 slackthread-place-cache-first`):
/// the root and `replies` replies, filled by one enter read.
async fn slack_narrowed_deployment(
    tag: &str,
    replies: i64,
) -> (
    AppState,
    slack_fake::Fake,
    Arc<ManualClock>,
    TempDir,
    String,
    String,
) {
    let mut fixture = slack_fake::FakeState::default();
    let root_ts = slack_fake::ts(60, 0);
    let mut root = slack_fake::profiled(&root_ts, "UADA00001", "Ada", "topic");
    let replies: Vec<(String, String)> = (0..replies)
        .map(|j| (slack_fake::ts(120 + j * 60, 0), format!("reply {j}")))
        .collect();
    slack_fake::thread(&mut fixture, SLACK_CH, &mut root, &replies);
    fixture.history.insert(SLACK_CH.to_owned(), vec![root]);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let channel = format!("{SLACK_CH}~{root_ts}");
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"

[[channels]]
id = "{channel}"
label = "team"
writable = true
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(&channel, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    (state, fake, clock, dir, channel, root_ts)
}

/// `#2849 slackthread-place-cache-first`: a narrowed channel's warm copy
/// answers dated at once while the provider's thread read is held; the
/// read behind it lands the new reply.
#[tokio::test]
async fn a_narrowed_slack_thread_answers_dated_at_once() {
    let (state, fake, clock, _dir, channel, root_ts) =
        slack_narrowed_deployment("narrowed-stale", 3).await;
    fake.with(|fixture| {
        fixture
            .replies
            .get_mut(&(SLACK_CH.to_owned(), root_ts.clone()))
            .expect("the thread")
            .push(serde_json::json!({"type": "message", "ts": slack_fake::ts(400, 0), "thread_ts": root_ts,
                "user": "UREPLIER1", "text": "reply 3", "user_profile": {"display_name": "Replier"}}));
    });
    clock.advance(15 * MINUTE);
    let hold = slack_fake::Hold::new(&root_ts);
    let arrived = Arc::clone(&hold.arrived);
    let release = Arc::clone(&hold.release);
    fake.with(|fixture| fixture.hold_replies = Some(hold));

    let reader = state.clone();
    let uri = path(&channel, "/timeline?view=main&limit=50&reason=enter");
    let request = tokio::spawn(async move { ok(&reader, &uri, WRITE_TOKEN).await });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the narrowed thread answered at once, upstream held")
        .expect("the request ran");
    assert_eq!(
        texts(&body),
        ["topic", "reply 0", "reply 1", "reply 2"],
        "{body}"
    );
    assert!(body["refresh_failed"].is_string(), "dated: {body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    tokio::time::timeout(AT_ONCE, arrived.notified())
        .await
        .expect("the read behind the answer reached the provider");
    release.notify_one();

    // The behind read landed: the next read carries the new reply.
    let mut landed = false;
    for _ in 0..50 {
        let body = ok(
            &state,
            &path(&channel, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        )
        .await;
        if texts(&body).contains(&"reply 3".to_owned()) {
            landed = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(landed, "the behind read landed reply 3");
}

/// `#2849 slackthread-place-cache-first` + `#2847`: a suspect narrowed
/// stretch answers dated partial with the doubt named.
#[tokio::test]
async fn a_suspect_narrowed_thread_names_its_doubt() {
    let (state, fake, clock, _dir, channel, root_ts) =
        slack_narrowed_deployment("narrowed-suspect", 2).await;
    clock.advance(SECOND);
    let cache = state.message_cache.cache().expect("installed");
    cache.mark_suspect(&ChanKey::new(SLACK, &channel));
    let hold = slack_fake::Hold::new(&root_ts);
    let release = Arc::clone(&hold.release);
    fake.with(|fixture| fixture.hold_replies = Some(hold));

    let reader = state.clone();
    let uri = path(&channel, "/timeline?view=main&limit=50&reason=enter");
    let request = tokio::spawn(async move { ok(&reader, &uri, WRITE_TOKEN).await });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the suspect narrowed thread answered at once")
        .expect("the request ran");
    assert_eq!(texts(&body), ["topic", "reply 0", "reply 1"], "{body}");
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(why.contains("could not be kept"), "{body}");
    release.notify_one();
}

/// `#2849 slackthread-place-cache-first`: the narrowed layout declines
/// without a held record (empty layout, total null) and prices with one.
#[tokio::test]
async fn a_narrowed_layout_declines_without_a_record_and_prices_with_one() {
    let (state, _fake, _clock, _dir, channel, root_ts) =
        slack_narrowed_deployment("narrowed-layout", 3).await;
    let chan_id = ChannelId(channel.clone());
    let (record, rows) = state
        .message_cache
        .thread_layout_rows(&chan_id, &root_ts, 50)
        .await
        .expect("the layout answers");
    let answer =
        vibe_talk::thread_layout::answer(chan_id.clone(), &root_ts, record.as_ref(), rows, 50);
    assert_eq!(answer.entries.len(), 3, "{answer:?}");
    assert_eq!(answer.total, Some(3), "{answer:?}");

    // Rows held, record dropped: the layout declines to empty. A fresh
    // deployment whose copy holds only offered rows (no listing, so no
    // record) declines the same way.
    let (state, _fake, _clock, _dir, channel, root_ts) =
        slack_narrowed_deployment("narrowed-layout-decline", 0).await;
    let cache = state.message_cache.cache().expect("installed");
    let chan = ChanKey::new(SLACK, &channel);
    let row = |ts: &str, text: &str| {
        vibe_talk::cache::Incoming::new(
            vibe_talk::model::Message {
                system: None,
                edited_timestamp: None,
                mentions: Vec::new(),
                upstream_url: None,
                upstream_app_url: None,
                op_key: None,
                observed_ms: None,
                thread: None,
                id: vibe_talk::slack::message_id_from_ts(ts).expect("an encodable ts"),
                channel_id: ChannelId(channel.clone()),
                author: "Ada".to_owned(),
                author_id: vibe_talk::model::UserId("UADA00001".to_owned()),
                author_is_bot: false,
                timestamp: vibe_talk::clock::iso_from_ms(slack_ms(120)),
                spoken_time: String::new(),
                reply_to: None,
                content: text.to_owned(),
                spoken_content: String::new(),
                content_html: String::new(),
                noise: false,
                bridge_warning: false,
                labels: Vec::new(),
                plain_labels: Vec::new(),
                manual_labels: Vec::new(),
                reactions: None,
                heading: None,
                sent_refs: Vec::new(),
                sent_vestigial: false,
            },
            vibe_talk::cache::Scope::Main,
        )
    };
    cache.offer(
        chan.clone(),
        cache.stamp(&chan),
        vibe_talk::cache::Observation::Rows {
            rows: vec![
                row(&root_ts, "topic"),
                row(&slack_fake::ts(120, 0), "reply 0"),
            ],
            scope: None,
            observed_ms: slack_ms(3_600),
        },
    );
    settled(&state).await;
    assert!(
        state
            .message_cache
            .thread_record(&ChannelId(channel.clone()), &root_ts)
            .await
            .is_none(),
        "offered rows alone write no record"
    );
    let (record, rows) = state
        .message_cache
        .thread_layout_rows(&ChannelId(channel.clone()), &root_ts, 50)
        .await
        .expect("the layout answers");
    let answer =
        vibe_talk::thread_layout::answer(ChannelId(channel), &root_ts, record.as_ref(), rows, 50);
    assert!(answer.entries.is_empty(), "{answer:?}");
    assert_eq!(answer.total, None, "{answer:?}");
}

/// `#2849 slackthread-place-cache-first`: a narrowed channel's step back
/// answers held rows at once while the provider is held.
#[tokio::test]
async fn a_narrowed_step_back_answers_held_rows_at_once() {
    let (state, fake, _clock, _dir, channel, root_ts) =
        slack_narrowed_deployment("narrowed-older", 5).await;
    // The step-back cursor is the one the newest page handed back.
    // `#2980 vibe-talk-at-once-tests-parallel-load`: limit=4, not 3.
    // Coverage here is [root, reply 2) — the listing claim stops at
    // the unsettled band — so a cursor at reply 2 misses the covered
    // suffix by a millisecond and the untagged step walks the provider
    // inline; the old test passed only when a behind refresh stole
    // its one-shot hold first, and never proved a cache answer. Reply
    // 1's cursor is inside the claim, so the file answers it.
    let newest = ok(
        &state,
        &path(&channel, "/timeline?view=main&limit=4&reason=enter"),
        WRITE_TOKEN,
    )
    .await;
    let cursor = newest["next_before"]
        .as_str()
        .expect("a way back")
        .to_owned();
    let hold = slack_fake::Hold::new(&root_ts);
    let arrived = Arc::clone(&hold.arrived);
    let release = Arc::clone(&hold.release);
    fake.with(|fixture| fixture.hold_replies = Some(hold));
    let reader = state.clone();
    let uri = path(
        &channel,
        &format!("/timeline?view=main&limit=50&before={cursor}"),
    );
    let request = tokio::spawn(async move { ok(&reader, &uri, WRITE_TOKEN).await });
    // `#2980 vibe-talk-at-once-tests-parallel-load`: the release is never
    // sent before the answer, so answering at all proves the step did not
    // wait for the held provider; WAIT is a hang backstop, not a budget
    // a loaded host can spend scheduling this task.
    let body = tokio::time::timeout(WAIT, request)
        .await
        .expect("the step back answered while upstream was held")
        .expect("the request ran");
    assert_eq!(texts(&body), ["topic", "reply 0"], "{body}");
    assert!(
        body["refresh_failed"].is_string(),
        "the dated partial a cache answer carries, a provider page would not: {body}"
    );
    // A replies call is provably held, whichever task took the hold:
    // the unproven step reads behind its answer.
    tokio::time::timeout(WAIT, arrived.notified())
        .await
        .expect("a replies read reached the held provider");
    release.notify_one();
}

/// Offer one reply row into a Discord thread's held rows, as a feed
/// write would (`#2849` place tests).
fn offer_thread_reply(
    d: &Deployment,
    thread: &str,
    root: &MessageId,
    at_ms: i64,
    text: &str,
    with_thread_info: bool,
) -> MessageId {
    use vibe_talk::cache::{Incoming, Observation, Scope as CacheScope};
    let cache = d.state.message_cache.cache().expect("installed");
    let chan = ChanKey::new(LEGACY, READ_CHANNEL);
    let id = MessageId::at_time_ms(at_ms);
    let row = vibe_talk::model::Message {
        system: None,
        edited_timestamp: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        thread: with_thread_info.then_some(vibe_talk::threads::MessageThread {
            class: None,
            system: None,
            id: thread.to_owned(),
            root_message_id: Some(root.clone()),
            is_root: false,
            broadcast: false,
            reply_count: None,
            reply_count_exact: false,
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
        }),
        id: id.clone(),
        channel_id: ChannelId(READ_CHANNEL.to_owned()),
        author: "Ada".to_owned(),
        author_id: vibe_talk::model::UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(at_ms),
        spoken_time: String::new(),
        reply_to: None,
        content: text.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        reactions: None,
        heading: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    };
    cache.offer(
        chan.clone(),
        cache.stamp(&chan),
        Observation::Rows {
            rows: vec![Incoming::new(row, CacheScope::Thread(thread.to_owned()))],
            scope: None,
            observed_ms: T0 + HOUR,
        },
    );
    id
}

/// `#2849 slackthread-place-cache-first`: a supported place read answers
/// placed from held facts at once; a contradicting behind read deletes
/// the placement by event, and the true thread's place read places it.
#[tokio::test]
async fn a_supported_place_read_answers_at_once_and_is_corrected_by_event() {
    let d = deployment("cache-place-supported").await;
    let read = ChannelId(READ_CHANNEL.to_owned());
    let root_a = d.fake.seed_thread_at(
        &read,
        "Ada",
        "thread a root",
        "place-a",
        true,
        None,
        Some(T0 + 20 * MINUTE),
    );
    d.fake.seed_thread_at(
        &read,
        "Ada",
        "a reply",
        "place-a",
        false,
        Some(&root_a),
        Some(T0 + 21 * MINUTE),
    );
    // A newer reply upstream, so the behind listing's settled claim
    // reaches past the misplaced row and proves its absence.
    d.fake.seed_thread_at(
        &read,
        "Ada",
        "a newer reply",
        "place-a",
        false,
        Some(&root_a),
        Some(T0 + 23 * MINUTE),
    );
    // Thread A is opened: its record and rows are held.
    ok(
        &d.state,
        &path(
            READ_CHANNEL,
            "/timeline?view=thread&thread_id=place-a&limit=50",
        ),
        WRITE_TOKEN,
    )
    .await;
    // Untagged HTTP is decoupled now (`#3204`): wait for its behind
    // read, and spend the landed page it kept.
    quiet(
        &d.state,
        &RefreshKey::timeline(read.clone(), TimelineView::Thread, Some("place-a"), 50),
    )
    .await;
    settled(&d.state).await;
    d.state.landed.age(Duration::from_secs(3600));
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    // A live reply arrives in A by feed write; upstream's A does not
    // list it (it belongs to B).
    let misplaced = offer_thread_reply(
        &d,
        "place-a",
        &root_a,
        T0 + 22 * MINUTE,
        "misplaced reply",
        true,
    );
    settled(&d.state).await;
    // Past the refresh schedule's period, so the place read's behind
    // read really starts (the setup thread read spent the last slot).
    d.clock.advance(12 * HOUR);

    let mut subscription = d.state.live.subscribe(&read, None);
    while subscription.receiver.try_recv().is_ok() {}

    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(
                READ_CHANNEL,
                "/timeline?view=thread&thread_id=place-a&limit=50&reason=reply-place",
            ),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the place read answered at once, upstream held")
        .expect("the request ran");
    assert!(
        texts(&body).contains(&"misplaced reply".to_owned()),
        "placed from held facts: {body}"
    );
    assert!(body["refresh_failed"].is_string(), "dated: {body}");
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");

    // Step (a): the behind listing of A omits the reply; its tombstone
    // publishes a Delete correction, and A no longer shows it.
    let collect = async {
        loop {
            let live = subscription.receiver.recv().await.expect("a live event");
            if live.kind == LiveKind::Delete && live.message.id == misplaced {
                return live.event_id.clone();
            }
        }
    };
    let event_id = tokio::time::timeout(Duration::from_secs(10), collect)
        .await
        .expect("the Delete correction arrived");
    assert!(event_id.contains("~c"), "a correction's own id: {event_id}");
    let body = ok(
        &d.state,
        &path(
            READ_CHANNEL,
            "/timeline?view=thread&thread_id=place-a&limit=50&reason=enter",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        !texts(&body).contains(&"misplaced reply".to_owned()),
        "absent from A after the event: {body}"
    );

    // Step (b): thread B lists the reply upstream; its place read
    // renders it placed in B.
    let root_b = d.fake.seed_thread_at(
        &read,
        "Ada",
        "thread b root",
        "place-b",
        true,
        None,
        Some(T0 + 23 * MINUTE),
    );
    d.fake.seed_thread_at(
        &read,
        "Ada",
        "misplaced reply",
        "place-b",
        false,
        Some(&root_b),
        Some(T0 + 22 * MINUTE),
    );
    ok(
        &d.state,
        &path(
            READ_CHANNEL,
            "/timeline?view=thread&thread_id=place-b&limit=50",
        ),
        WRITE_TOKEN,
    )
    .await;
    quiet(
        &d.state,
        &RefreshKey::timeline(read.clone(), TimelineView::Thread, Some("place-b"), 50),
    )
    .await;
    settled(&d.state).await;
    let body = ok(
        &d.state,
        &path(
            READ_CHANNEL,
            "/timeline?view=thread&thread_id=place-b&limit=50&reason=reply-place",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&body).contains(&"misplaced reply".to_owned()),
        "placed in B: {body}"
    );
}

/// `#2849` residual: a place read whose thread root is unheld answers
/// the held replies dated at once (the support gate is gone), with the
/// correction behind; a cold one answers the dated miss at once.
#[tokio::test]
async fn a_place_read_with_its_root_unheld_answers_dated_at_once() {
    let d = deployment("cache-place-unsupported").await;
    let read = ChannelId(READ_CHANNEL.to_owned());
    // A lone held reply, no root row and no record the old support
    // predicate could stand on. Upstream holds the thread too, so the
    // correction behind the answer has somewhere to go.
    let root = d.fake.seed_thread_at(
        &read,
        "Ada",
        "unheld root",
        "place-ghost",
        true,
        None,
        Some(T0 + 20 * MINUTE),
    );
    d.fake.seed_thread_at(
        &read,
        "Ada",
        "ghost reply",
        "place-ghost",
        false,
        Some(&root),
        Some(T0 + 21 * MINUTE),
    );
    offer_thread_reply(
        &d,
        "place-ghost",
        &root,
        T0 + 21 * MINUTE,
        "ghost reply",
        true,
    );
    settled(&d.state).await;

    d.state.refresh_schedule.age(Duration::from_secs(3600));
    d.state.landed.age(Duration::from_secs(3600));
    let capture = vibe_talk::testing::LogCapture::start();
    let held = d.chat.hold_next_timeline();
    let (answer_tx, mut answer_rx) = tokio::sync::oneshot::channel();
    let state = d.state.clone();
    tokio::spawn(async move {
        let _ = answer_tx.send(
            ok(
                &state,
                &path(
                    READ_CHANNEL,
                    "/timeline?view=thread&thread_id=place-ghost&limit=50&reason=reply-place",
                ),
                WRITE_TOKEN,
            )
            .await,
        );
    });
    let body = tokio::time::timeout(WAIT, &mut answer_rx)
        .await
        .expect("the place read answered while upstream was held")
        .expect("the request ran");
    assert!(
        texts(&body).contains(&"ghost reply".to_owned()),
        "the held replies, root or no root: {body}"
    );
    let why = body["refresh_failed"].as_str().expect("dated words");
    assert!(
        !why.contains("did not answer in time") && !why.contains("still answering"),
        "cache-first, not the fallback stand-in: {body}"
    );
    assert!(
        capture.text().contains(
            "read_reason=\"reply-place\" read_view=\"thread\" read_cursor=\"newest\" served_from=\"cache-first\""
        ),
        "the access line names the cache-first answer: {}",
        capture.text()
    );
    held.entered
        .await
        .expect("the correction read behind the answer reached upstream");
    held.release.send(()).expect("the read is still out");

    // Cold: a thread nothing holds answers the dated miss at once.
    let held = d.chat.hold_next_timeline();
    let state = d.state.clone();
    let request = tokio::spawn(async move {
        ok(
            &state,
            &path(
                READ_CHANNEL,
                "/timeline?view=thread&thread_id=place-never&limit=50&reason=reply-place",
            ),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the cold place read answered at once")
        .expect("the request ran");
    assert!(texts(&body).is_empty(), "{body}");
    assert!(
        body["refresh_failed"].is_string(),
        "dated miss words: {body}"
    );
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
}

/// `#2849` + `#2847`: a gated place read answers the gated dated shape
/// at once, placing nothing.
#[tokio::test]
async fn a_gated_place_read_answers_gated_at_once() {
    let dir = TempDir::new("cache-place-gated");
    let (mut state, fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 0..12 {
        fake.seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    let chat = Arc::new(TimelineChat::new(fake));
    state.replace_chat(chat.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache_unverified(state, dir.path(), clock.clone());

    let held = chat.hold_next_timeline();
    let reader = state.clone();
    let request = tokio::spawn(async move {
        ok(
            &reader,
            &path(
                READ_CHANNEL,
                "/timeline?view=thread&thread_id=place-gated&limit=50&reason=reply-place",
            ),
            WRITE_TOKEN,
        )
        .await
    });
    let body = tokio::time::timeout(AT_ONCE, request)
        .await
        .expect("the gated place read answered at once")
        .expect("the request ran");
    assert!(
        texts(&body).is_empty(),
        "nothing placed across the gate: {body}"
    );
    let why = body["refresh_failed"].as_str().expect("the gate is named");
    assert!(why.contains("still being checked"), "{body}");
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
}

/// The thread ids a thread list answer carries, oldest activity first.
fn thread_ids(body: &Value) -> Vec<String> {
    body["threads"]
        .as_array()
        .unwrap_or_else(|| panic!("a thread list: {body}"))
        .iter()
        .map(|thread| thread["id"].as_str().expect("an id").to_owned())
        .collect()
}

/// Every request of `method` from now on answered 429 with a thirty-second `Retry-After`.
fn rate_limit(fake: &slack_fake::Fake, method: &str) {
    fake.with(|state| {
        state
            .rate_limit_many
            .insert(method.to_owned(), (30, usize::MAX));
    });
}

#[tokio::test]
async fn a_side_read_under_a_rate_limited_history_is_answered_from_the_cache_at_once() {
    let (state, fake, _clock, _dir) = slack_threads_deployment("side-rate-limited", false).await;
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    let history = fake.calls("conversations.history");
    let capture = vibe_talk::testing::LogCapture::start();

    // The right column's thread list: it used to wait out Slack's thirty-second budget and answer
    // 502 after 16-47 s, since the cache would not stand in for a thread list at all.
    let began = std::time::Instant::now();
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50&reason=side"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        began.elapsed() < AT_ONCE * 5,
        "answered at the first rate limit, not after the budget: {:?}",
        began.elapsed()
    );
    assert_eq!(
        thread_ids(&body),
        [slack_fake::ts(60, 0), slack_fake::ts(180, 0)],
        "both threads, the latest activity last: {body}"
    );
    let first = &body["threads"][1];
    assert_eq!(first["reply_count"], 1, "{body}");
    assert_eq!(first["root"]["content"], "message 3", "{body}");
    assert_eq!(first["title"], "message 3", "{body}");
    // `#622 cache-first-reads`: answered from the cache first, the read upstream behind it.
    assert!(body["refresh_failed"].is_string(), "{body}");
    assert!(body["next_before"].is_null(), "{body}");
    quiet(&state, &threads_key(50)).await;
    assert_eq!(
        fake.calls("conversations.history"),
        history + 1,
        "one request, answered 429, and no retry"
    );

    // Again, with Slack's Retry-After still running: nothing is sent into it.
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50&reason=side"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&body).len(), 2, "{body}");
    quiet(&state, &threads_key(50)).await;
    assert_eq!(fake.calls("conversations.history"), history + 1);

    // The side column's thread, and All's counts read, the same way.
    let replies = fake.calls("conversations.replies");
    let began = std::time::Instant::now();
    let body = ok(
        &state,
        &path(
            SLACK_CH,
            &format!(
                "/timeline?view=thread&thread_id={}&limit=50&reason=side",
                slack_fake::ts(60, 0)
            ),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body),
        ["message 1", "first reply", "second reply"],
        "{body}"
    );
    assert!(body["refresh_failed"].is_string(), "{body}");
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=counts"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&body).contains(&"only reply".to_owned()),
        "All from the cache, replies included: {body}"
    );
    assert!(body["refresh_failed"].is_string(), "{body}");
    assert!(began.elapsed() < AT_ONCE * 5, "{:?}", began.elapsed());
    quiet(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50)).await;
    assert!(
        fake.calls("conversations.replies") <= replies + 1,
        "at most the one request Slack refused"
    );
    let text = capture.text();
    assert!(
        !text.contains("server error"),
        "no 5xx was answered: {text}"
    );
}

#[tokio::test]
async fn a_side_read_the_cache_cannot_answer_is_dated_empty_under_a_rate_limit() {
    // No thread in the channel: nothing to put a thread list together
    // from, and Slack limiting. `#3200`: not a fast 502 but the dated
    // being-read list at once — empty because this server holds no
    // list yet, said so, with no settled claim.
    let (state, fake, _clock, _dir) = slack_deployment("side-nothing-held").await;
    rate_limit(&fake, "conversations.history");
    let body = tokio::time::timeout(
        WAIT,
        ok(
            &state,
            &path(SLACK_CH, "/timeline?view=threads&limit=50&reason=side"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("dated at once, not after Slack's budget");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(body["threads"], serde_json::json!([]), "{body}");
    assert_eq!(
        body["refresh_failed"], "This server holds nothing of this view yet; it is being read.",
        "{body}"
    );
    assert_eq!(body["notice"], "Older threads are being read.", "{body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert!(body.get("settled_below_ms").is_none(), "{body}");
    quiet(&state, &newest_key(SLACK_CH, TimelineView::Threads, 50)).await;
}
#[tokio::test]
async fn a_counts_read_the_cache_cannot_answer_is_dated_empty_and_its_read_lands_behind() {
    // All's counts read of a view the cache holds nothing of, behind a
    // provider that does not answer (`#3200`): dated and empty at
    // once — `refresh_failed` says the counts are unknown, never zero
    // — and its one read behind lands the provider page.
    let d = deployment("side-slow-nothing").await;
    let held = d.chat.hold_next_timeline();
    let counts = path(READ_CHANNEL, "/timeline?view=flat&limit=50&reason=counts");
    let body = tokio::time::timeout(WAIT, ok(&d.state, &counts, WRITE_TOKEN))
        .await
        .expect("answered while the provider was held, no wait given it");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"], "This server holds nothing of this view yet; it is being read.",
        "{body}"
    );
    assert_eq!(body["has_more"], true, "unknown, never the end: {body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert!(body.get("settled_below_ms").is_none(), "{body}");
    held.entered
        .await
        .expect("the read behind reached the provider");
    assert_eq!(d.chat.timeline_reads(), 1, "one read upstream");
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &newest_key(READ_CHANNEL, TimelineView::Flat, 50),
        None,
    )
    .await;
    let body = ok(&d.state, &counts, WRITE_TOKEN).await;
    assert_eq!(texts(&body).len(), 12, "the landed page: {body}");
    assert!(body.get("refresh_failed").is_none(), "{body}");
}
#[tokio::test]
async fn a_live_fed_channel_s_side_thread_list_spends_no_slack_call_between_upstream_reads() {
    let (state, fake, clock, _dir) = slack_threads_deployment("side-live-fed", true).await;
    let list = |extra: &str| {
        path(
            SLACK_CH,
            &format!("/timeline?view=threads&limit=1&reason=side{extra}"),
        )
    };

    // The first thread list is the cache's (`#622 cache-first-reads`), with the list read upstream
    // behind it; the next is that list: one card, and the way back to the other.
    let history = fake.calls("conversations.history");
    let body = ok(&state, &list(""), WRITE_TOKEN).await;
    assert!(body["refresh_failed"].is_string(), "{body}");
    upstream_list(&state).await;
    let body = ok(&state, &list(""), WRITE_TOKEN).await;
    assert_eq!(thread_ids(&body), [slack_fake::ts(180, 0)], "{body}");
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert_eq!(body["has_more"], true, "{body}");
    let way_back = body["next_before"].as_str().expect("a way back").to_owned();
    assert!(
        fake.calls("conversations.history") > history,
        "read upstream"
    );
    settled(&state).await;

    // A reply arrives in the other thread after that read, and reaches the cache (here through a
    // read of its thread; live ingestion brings it the same way).
    clock.advance(200 * SECOND);
    fake.with(|fixture| {
        slack_fake::add_reply(
            fixture,
            SLACK_CH,
            &slack_fake::ts(60, 0),
            &slack_fake::ts(3_700, 0),
            "news",
        );
    });
    ok(
        &state,
        &path(
            SLACK_CH,
            &format!(
                "/timeline?view=thread&thread_id={}&limit=50",
                slack_fake::ts(60, 0)
            ),
        ),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;

    // The next thread lists, newest and catch-up, are the cache's: no Slack call, no failure, the
    // thread that just moved is the latest, and the upstream list's own way back still stands.
    let (history, replies) = (
        fake.calls("conversations.history"),
        fake.calls("conversations.replies"),
    );
    let body = ok(&state, &list(""), WRITE_TOKEN).await;
    assert_eq!(
        thread_ids(&body),
        [slack_fake::ts(180, 0), slack_fake::ts(60, 0)],
        "{body}"
    );
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert_eq!(body["has_more"], true, "{body}");
    assert_eq!(body["next_before"], way_back.as_str(), "{body}");
    let after = body["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    let body = ok(
        &state,
        &list(&format!("&after={}", url_encode(&after))),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&body).len(), 2, "{body}");
    assert_eq!(fake.calls("conversations.history"), history);
    assert_eq!(fake.calls("conversations.replies"), replies);

    // "Older threads…" reads upstream, on that way back.
    let body = ok(
        &state,
        &path(
            SLACK_CH,
            &format!(
                "/timeline?view=threads&limit=1&reason=threads&before={}",
                url_encode(&way_back)
            ),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&body), [slack_fake::ts(60, 0)], "{body}");

    // All's counts read is not the thread list: it reads All upstream, for the replies the counts
    // say the page lacks, behind an answer from the cache (`#650 cache-first-older-reads`); the
    // page's next counts read takes what that read brought.
    let history = fake.calls("conversations.history");
    let counts_read = path(SLACK_CH, "/timeline?view=flat&limit=50&reason=counts");
    let body = ok(&state, &counts_read, WRITE_TOKEN).await;
    assert!(body["refresh_failed"].is_string(), "{body}");
    landed(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50), None).await;
    assert!(fake.calls("conversations.history") > history);
    let body = ok(&state, &counts_read, WRITE_TOKEN).await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
}

#[tokio::test]
async fn a_side_read_answers_from_the_copy_and_its_refresh_waits_out_a_short_rate_limit() {
    // The copy stands in at once (`#2846`); the read behind it waits
    // out the rate limit and lands, so the next read is clean.
    let (state, fake, clock, _dir) = slack_threads_deployment("side-serve-off", false).await;
    fake.with(|fixture| {
        fixture.rate_limit_once = Some(("conversations.history".to_owned(), 1));
    });
    let history = fake.calls("conversations.history");
    // The schedule's period and the upstream list's freshness have
    // passed, so the read behind the answer starts.
    state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_EVERY);
    state
        .message_cache
        .age_upstream_reads(vibe_talk::ops::LIVE_FED_UPSTREAM_EVERY + Duration::from_secs(1));
    let list = path(SLACK_CH, "/timeline?view=threads&limit=50&reason=side");
    let body = ok(&state, &list, WRITE_TOKEN).await;
    assert_eq!(thread_ids(&body).len(), 2, "{body}");
    // The refresh behind the answer is rate-limited once and retries
    // after its floor (60 s, `#2855`): advance paused time past it and
    // the retry is sent past the limit the first attempt spent.
    settled(&state).await;
    // A hurried behind read retries nothing itself; the next side read
    // starts it again once the failure back-off has passed. Age the
    // schedule past each back-off the failures set.
    // The landed answer goes to the first read that asks, and the next refresh is then an hour
    // away, so each read here is looked at: one that threw the clean answer away would wait on.
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        settled(&state).await;
        clock.advance(61_000);
        state.refresh_schedule.age(Duration::from_secs(61));
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::time::resume();
        let body = ok(&state, &list, WRITE_TOKEN).await;
        assert_eq!(thread_ids(&body).len(), 2, "{body}");
        if body.get("refresh_failed").is_none() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no clean answer after the Retry-After: {body}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        fake.calls("conversations.history") >= history + 2,
        "the refresh was sent again after the limit"
    );
}

// --- `#617 cold-load-first-paint` ---------------------------------------------------------------

#[tokio::test]
#[ignore = "#2794: wall-clock verdict (elapsed < 1 s, 20 s poll); re-enable when event-waited"]
async fn a_live_fed_side_read_past_the_interval_is_answered_at_once_and_refreshes_behind() {
    // `#617 cold-load-first-paint`: every fifth minute the side read went upstream itself and
    // waited the whole fallback for a scan slower than it.
    let (state, fake, _clock, _dir) = slack_threads_deployment("side-refresh-behind", true).await;
    let list = path(SLACK_CH, "/timeline?view=threads&limit=50&reason=side");
    ok(&state, &list, WRITE_TOKEN).await;
    upstream_list(&state).await;
    settled(&state).await;
    state
        .message_cache
        .age_upstream_reads(vibe_talk::ops::LIVE_FED_UPSTREAM_EVERY + Duration::from_secs(1));
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let history = fake.calls("conversations.history");
    let began = std::time::Instant::now();
    let body = ok(&state, &list, WRITE_TOKEN).await;
    assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
    assert_eq!(thread_ids(&body).len(), 2, "{body}");
    assert!(body.get("refresh_failed").is_none(), "{body}");
    // The read behind it, once, however many side reads come meanwhile.
    ok(&state, &list, WRITE_TOKEN).await;
    tokio::time::timeout(WAIT, async {
        while fake.calls("conversations.history") == history {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("an upstream read of the list began behind the answer");
    fake.with(|fixture| fixture.delay = None);
    tokio::time::timeout(WAIT, async {
        while state
            .message_cache
            .upstream_read_within(
                &RefreshKey::view(ChannelId(SLACK_CH.to_owned()), TimelineView::Threads, None),
                vibe_talk::ops::LIVE_FED_UPSTREAM_EVERY,
            )
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read behind it landed and was remembered");
    assert_eq!(
        fake.calls("conversations.history"),
        history + 1,
        "one read behind both answers"
    );
}

// --- `#622 cache-first-reads`: a page's read answered from the cache first ---------------------

/// The newest thread list key of the Slack channel at `limit`.
fn threads_key(limit: u16) -> RefreshKey {
    newest_key(SLACK_CH, TimelineView::Threads, limit)
}

/// Wait until no upstream read under `key` is running.
async fn quiet(state: &AppState, key: &RefreshKey) {
    tokio::time::timeout(WAIT, async {
        while state.message_cache.refresh_running(key) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read behind the answer ended");
}

/// Wait until the Slack channel's thread list has been read upstream in full.
async fn upstream_list(state: &AppState) {
    tokio::time::timeout(WAIT, async {
        while state
            .message_cache
            .upstream_read_within(
                &RefreshKey::view(ChannelId(SLACK_CH.to_owned()), TimelineView::Threads, None),
                Duration::from_secs(60),
            )
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the thread list was read upstream behind the answer");
}

/// The newest page key every read of `view` of `channel` at `limit` shares upstream.
fn newest_key(channel: &str, view: TimelineView, limit: u16) -> RefreshKey {
    RefreshKey::timeline(ChannelId(channel.to_owned()), view, None, limit)
}

/// Wait until the read begun behind an answer from the cache has landed for the next read.
async fn landed(state: &AppState, key: &RefreshKey, after: Option<&str>) {
    tokio::time::timeout(WAIT, async {
        while !state.landed.holds(key, after) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read behind the answer landed");
}

/// `#1227 poll-storm-stale-thread`: with the replies route rate-limited, repeated reads of an
/// open thread are answered from the cache at once, say so, and start ONE upstream read between
/// them — the server's schedule, not the read rate, sets the upstream rate. When the limit
/// lifts and the schedule's back-off passes, a later read brings what arrived, with no reload.
#[tokio::test]
async fn repeated_thread_reads_under_a_rate_limit_start_one_upstream_read_and_recover() {
    let (state, fake, clock, _dir) = slack_threads_deployment("thread-poll-storm", false).await;
    // Listed longer ago than a live-fed view reads nothing behind (`#695 vt-behind-reads`), so
    // these reads would each refresh behind their answers if the schedule let them.
    clock.advance(vibe_talk::ops::LISTED_FRESH.as_millis() as i64 + SECOND);
    let root = slack_fake::ts(60, 0);
    let thread_path = path(
        SLACK_CH,
        &format!("/timeline?view=thread&thread_id={root}&limit=50&reason=side"),
    );
    // A one-second Retry-After: long enough to fail every refresh behind these reads, short
    // enough that the recovery below need not wait it out in real time.
    fake.with(|fixture| {
        fixture
            .rate_limit_many
            .insert("conversations.replies".to_owned(), (1, usize::MAX));
    });
    let replies = fake.calls("conversations.replies");

    for _ in 0..5 {
        let body = ok(&state, &thread_path, WRITE_TOKEN).await;
        assert!(
            body["refresh_failed"].is_string(),
            "the stale copy says so: {body}"
        );
        settled(&state).await;
    }
    assert_eq!(
        fake.calls("conversations.replies"),
        replies + 1,
        "five page reads started one upstream thread read, not five"
    );
    quiet(
        &state,
        &RefreshKey::timeline(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(&root),
            50,
        ),
    )
    .await;

    // The limit lifts and a reply arrives upstream; past the back-off the next scheduled
    // refresh lands it, and the read after it shows it.
    fake.with(|fixture| {
        fixture.rate_limit_many.remove("conversations.replies");
        slack_fake::add_reply(
            fixture,
            SLACK_CH,
            &root,
            &slack_fake::ts(90, 0),
            "late reply",
        );
    });
    state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_BACKOFF_MAX);
    assert!(
        state.refresh_schedule.is_due(&RefreshKey::view(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(&root),
        )),
        "the back-off has passed"
    );
    let before_recovery = fake.calls("conversations.replies");
    let probe = ok(&state, &thread_path, WRITE_TOKEN).await;
    assert!(probe["messages"].is_array(), "probe read: {probe}");
    // Successive polls, each past the schedule's back-off (aged, as time passing would age
    // it): while the provider's budget still holds the route after its last rate limit
    // (`slack::budget::LIMITING_WINDOW`) a refresh fails without sending, and the next poll's
    // refresh is the one that lands the reply — no reload anywhere.
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let body = loop {
        state
            .refresh_schedule
            .age(vibe_talk::cache_first::REFRESH_BACKOFF_MAX);
        let _ = ok(&state, &thread_path, WRITE_TOKEN).await;
        settled(&state).await;
        let body = ok(&state, &thread_path, WRITE_TOKEN).await;
        if texts(&body).iter().any(|text| text == "late reply") {
            break body;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the thread never recovered: {body}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
    };
    assert!(
        fake.calls("conversations.replies") > before_recovery,
        "a scheduled refresh read upstream again"
    );
    let _ = body;
}

/// `#1227 poll-storm-stale-thread` (and `#617 cold-load-first-paint`'s guarantee on its new
/// path): a thread answered from the cache whose scheduled refresh finds a new reply has that
/// reply published by live event — the page is pushed it, with no read of its own in between.
#[tokio::test]
async fn a_refresh_behind_a_cached_thread_publishes_what_it_finds() {
    let (state, fake, _clock, _dir) = slack_threads_deployment("thread-refresh-push", false).await;
    let root = slack_fake::ts(60, 0);
    fake.with(|fixture| {
        slack_fake::add_reply(
            fixture,
            SLACK_CH,
            &root,
            &slack_fake::ts(90, 0),
            "pushed reply",
        );
    });
    let body = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50&reason=side"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        !texts(&body).iter().any(|text| text == "pushed reply"),
        "the cached answer predates the reply: {body}"
    );
    tokio::time::timeout(WAIT, async {
        loop {
            let events = state
                .live
                .subscribe(&ChannelId(SLACK_CH.to_owned()), None)
                .replay;
            if events
                .iter()
                .any(|event| event.message.content == "pushed reply")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the refresh published the reply it found");
}

#[tokio::test]
async fn slack_s_all_the_cache_holds_is_answered_at_once_and_the_read_behind_it_lands_for_the_next()
{
    let (state, fake, clock, _dir) = slack_threads_deployment("cache-first-all", true).await;
    // Listed longer ago than a poll reads nothing behind (`#695 vt-behind-reads`).
    clock.advance(vibe_talk::ops::LISTED_FRESH.as_millis() as i64 + SECOND);
    // Every Slack call now takes three seconds: an answer within one never waited on one.
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let history = fake.calls("conversations.history");
    let capture = vibe_talk::testing::LogCapture::start();
    let began = std::time::Instant::now();
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=enter"),
        WRITE_TOKEN,
    )
    .await;
    assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
    let said = texts(&body);
    for text in [
        "message 0",
        "first reply",
        "second reply",
        "only reply",
        "message 5",
    ] {
        assert!(said.iter().any(|said| said == text), "{text}: {body}");
    }
    assert!(
        body["refresh_failed"].is_string(),
        "the page lets it answer for nothing it lacks, and reads again soon: {body}"
    );
    assert!(
        body["as_of"].is_string(),
        "dated by when the copy was last brought up to date: {body}"
    );
    assert!(
        capture.text().contains(" served_from=\"cache-first\""),
        "{}",
        capture.text()
    );

    // The read behind it lands, and the page's next read is answered with it: the provider's own
    // page, which proves what it lacks, at no second read.
    landed(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50), None).await;
    let calls = fake.calls("conversations.history");
    assert_eq!(calls, history + 1, "one history read behind the answer");
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert!(body["settled_below_ms"].is_number(), "{body}");
    assert_eq!(texts(&body).len(), said.len(), "{body}");
    assert_eq!(fake.calls("conversations.history"), calls);
    assert!(
        capture.text().contains(" served_from=\"landed\""),
        "{}",
        capture.text()
    );
}

/// `#2433 slack-timeline-budget-drops-reads`: a Slack channel whose six messages each root a
/// thread of one reply, every thread opened once, so the cache holds All whole. Thread `n`'s reply
/// is "reply n"; thread 5 is the most recently active.
async fn slack_six_threads_deployment(
    tag: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let mut history: Vec<Value> = (0..6)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    for (n, root) in (0_i64..).zip(history.iter_mut()) {
        slack_fake::thread(
            &mut fixture,
            SLACK_CH,
            root,
            &[(slack_fake::ts(n * 60 + 10, 0), format!("reply {n}"))],
        );
    }
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"
request_timeout_seconds = 120

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    for n in 0..6 {
        ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=thread&thread_id={}&limit=50",
                    slack_fake::ts(n * 60, 0)
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
    }
    filled(&state).await;
    (state, fake, clock, dir)
}

#[tokio::test]
async fn slack_s_all_refresh_that_reaches_its_budget_mid_batch_lands_the_threads_it_read() {
    // `#2433 slack-timeline-budget-drops-reads`, end to end: the read behind a cache-first All
    // answer has its first four thread reads in flight, against a replies route that answers
    // nothing until the gate opens, when its 90 s budget runs out. It used to be cancelled
    // there: the four requests dropped, the page thrown away, and the timeout kept as the
    // page's next answer (an HTTP 400). Now the four run to their answers and land; the two
    // threads not begun are owed and re-read on the schedule.
    let (state, fake, clock, _dir) = slack_six_threads_deployment("budget-mid-batch").await;
    clock.advance(vibe_talk::ops::LISTED_FRESH.as_millis() as i64 + SECOND);
    // Every thread moved upstream since the cache filled: the read behind must read them all.
    fake.with(|fixture| {
        for n in 0..6_i64 {
            slack_fake::add_reply(
                fixture,
                SLACK_CH,
                &slack_fake::ts(n * 60, 0),
                &slack_fake::ts(1_000 + n, 0),
                &format!("new reply {n}"),
            );
        }
    });
    let gate = slack_fake::ReplyGate::new();
    fake.with(|fixture| {
        fixture
            .gates
            .insert("conversations.replies".to_owned(), gate.clone())
    });
    let all = path(SLACK_CH, "/timeline?view=flat&limit=50&reason=enter");
    let first = ok(&state, &all, WRITE_TOKEN).await;
    assert!(first["refresh_failed"].is_string(), "{first}");
    // Hang backstop only: All reads four threads at once.
    tokio::time::timeout(WAIT, async {
        while gate.arrived() < 4 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the read behind the answer has four thread reads in flight");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(91)).await;
    tokio::time::resume();
    gate.open();
    landed(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50), None).await;
    let (status, next) = call(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    let said = texts(&next);
    for n in [5, 4, 3, 2] {
        let reply = format!("new reply {n}");
        assert!(
            said.contains(&reply),
            "{reply} (read before the budget ran out): {next}"
        );
    }
    for n in [1, 0] {
        let reply = format!("new reply {n}");
        assert!(
            !said.contains(&reply),
            "{reply} was begun past the budget: {next}"
        );
    }

    // The two owed threads are re-read on the schedule, not dropped.
    state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_EVERY);
    let mut seen = Vec::new();
    tokio::time::timeout(WAIT, async {
        loop {
            let body = ok(
                &state,
                &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=poll"),
                WRITE_TOKEN,
            )
            .await;
            seen = texts(&body);
            if seen.iter().any(|text| text == "new reply 0")
                && seen.iter().any(|text| text == "new reply 1")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the owed threads were never re-read: {seen:?}"));
}

#[tokio::test]
async fn a_page_entering_a_view_the_cache_holds_never_waits_on_the_provider() {
    let d = deployment("cache-first-enter").await;
    forward_cursor(&d).await;
    // Too old for the serve rule: it used to wait FIRST_PAINT_WAIT on a provider that does not
    // answer.
    d.clock.advance(2 * HOUR);
    let reads = d.chat.timeline_reads();
    let held = d.chat.hold_next_timeline();
    let enter = path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter");
    let body = tokio::time::timeout(AT_ONCE, ok(&d.state, &enter, WRITE_TOKEN))
        .await
        .expect("answered from the cache at once");
    assert_eq!(texts(&body).len(), 12, "{body}");
    // A full history's claims prove this page (`#2846`): it is served,
    // saying how far it is complete, with the refresh behind it.
    assert!(
        body["as_of"].is_string(),
        "a channel nothing feeds says how old its copy is: {body}"
    );
    held.entered
        .await
        .expect("the read behind it reached the provider");
    // Another read while that one is out: from the cache, and no second read upstream.
    let body = tokio::time::timeout(AT_ONCE, ok(&d.state, &enter, WRITE_TOKEN))
        .await
        .expect("answered from the cache at once");
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert_eq!(d.chat.timeline_reads(), reads + 1);
    held.release.send(()).expect("the read is still out");
    // The served page's refresh compares and settles; no landed answer
    // is stored for a served refresh. Wait for its claim to free, so
    // the next enter is served clean rather than as already-refreshing.
    settled(&d.state).await;
    let key = newest_key(READ_CHANNEL, TimelineView::Main, 50);
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if let Some(claim) = d.state.message_cache.claim_refresh(key.clone()) {
            drop(claim);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the refresh claim never freed"
        );
        tokio::task::yield_now().await;
    }
    d.clock.advance(1);
    let body = ok(&d.state, &enter, WRITE_TOKEN).await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert_eq!(texts(&body).len(), 12, "{body}");
    // The third enter is served too, with its own refresh behind it.
    settled(&d.state).await;
    assert_eq!(
        d.chat.timeline_reads(),
        reads + 2,
        "one refresh per served enter"
    );
}

#[tokio::test]
async fn a_catch_up_read_the_cache_holds_is_answered_at_once_and_its_cursor_lands_once() {
    let d = deployment("cache-first-forward").await;
    let after = forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    let reads = d.chat.timeline_reads();
    let held = d.chat.hold_next_timeline();
    let poll = path(
        READ_CHANNEL,
        &format!("/timeline?view=main&limit=50&after={after}&reason=visible"),
    );
    let body = tokio::time::timeout(AT_ONCE, ok(&d.state, &poll, WRITE_TOKEN))
        .await
        .expect("answered from the cache at once");
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert!(body["refresh_failed"].is_string(), "{body}");
    held.entered
        .await
        .expect("the read behind it reached the provider");
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
        Some(&after),
    )
    .await;
    // The same cursor again (the page moved nothing for an answer from the cache): the delta.
    let body = ok(&d.state, &poll, WRITE_TOKEN).await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert!(body["delta"].is_object(), "{body}");
    assert_eq!(d.chat.timeline_reads(), reads + 1);
}

#[tokio::test]
async fn a_view_the_cache_has_never_seen_answers_at_once_and_the_read_lands_behind_it() {
    // `#2848 cache-miss-at-once`: a cold newest read answers dated and empty at once
    // instead of waiting for the provider; the one behind read lands for the next.
    let d = deployment("cache-first-miss").await;
    let reads = d.chat.timeline_reads();
    let held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the miss answered while upstream was held");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"].as_str(),
        Some("This server holds nothing of this view yet; it is being read."),
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    held.entered
        .await
        .expect("the read behind it reached the provider");
    held.release.send(()).expect("the read is still out");
    landed(
        &d.state,
        &newest_key(READ_CHANNEL, TimelineView::Main, 50),
        None,
    )
    .await;
    settled(&d.state).await;
    // The next read answers from the copy the behind read filled: at once,
    // while any refresh behind it is still held upstream. Which of the
    // landed answer and the copy answers it is real time's business (the
    // kept answer's window, the schedule's period), not this test's verdict.
    let refresh_held = d.chat.hold_next_timeline();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the landed read answered while upstream was held");
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert_ne!(
        body["refresh_failed"].as_str(),
        Some("This server holds nothing of this view yet; it is being read."),
        "not a miss: {body}"
    );
    // The kept answer is spent, the behind read is waited out, and the
    // schedule is aged due: the next poll starts its refresh, holds it
    // upstream, and still answers from the copy at once.
    refreshed(&d.state, READ_CHANNEL, 50).await;
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the second poll answered while its refresh was held");
    assert_eq!(texts(&body).len(), 12, "{body}");
    refresh_held
        .entered
        .await
        .expect("the aged schedule's refresh reached upstream");
    assert_eq!(d.chat.timeline_reads(), reads + 2);
    let _ = refresh_held.release.send(());
}

// --- `#688 vt-timeline-latency`: no page read the cache can answer waits on Slack ---------------

#[tokio::test]
async fn a_thread_nobody_has_opened_is_answered_from_its_root_at_once_under_a_rate_limit() {
    // Main was read, so the cache holds the root of the thread at 180 s and its reply count, but
    // nobody opened the thread: its scope holds nothing, and no read of it has landed.
    let (state, fake, _clock, _dir) =
        slack_threads_deployment_opening("unopened-thread", true, "", &[60]).await;
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    let capture = vibe_talk::testing::LogCapture::start();
    let thread = path(
        SLACK_CH,
        &format!(
            "/timeline?view=thread&thread_id={}&limit=50&reason=visible",
            slack_fake::ts(180, 0)
        ),
    );
    // It went to Slack first and waited out the thirty-second Retry-After on the request, then
    // answered 502: 33-58 s for a new thread on the live instance, and the page gave up.
    let body = tokio::time::timeout(AT_ONCE, ok(&state, &thread, WRITE_TOKEN))
        .await
        .expect("answered from the cache at once, not after Slack's rate limit");
    assert_eq!(
        texts(&body),
        ["message 3"],
        "the root, as Main holds it: {body}"
    );
    assert!(
        body["refresh_failed"].is_string(),
        "the page lets it answer for nothing it lacks, and reads again soon: {body}"
    );
    assert!(
        body["as_of"].is_string(),
        "dated by what it holds, as no read of the thread ever landed: {body}"
    );
    assert!(
        capture.text().contains(" served_from=\"cache-first\""),
        "{}",
        capture.text()
    );
    assert!(
        !capture.text().contains("server error"),
        "{}",
        capture.text()
    );
}

#[tokio::test]
async fn no_page_read_of_a_view_the_cache_holds_waits_on_slack() {
    let (state, fake, _clock, _dir) =
        slack_threads_deployment_opening("no-page-read-waits", true, "", &[60]).await;
    // Slack refuses every read, for thirty seconds at a time, and is slow to say so.
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let capture = vibe_talk::testing::LogCapture::start();
    let views = [
        "view=main".to_owned(),
        "view=flat".to_owned(),
        "view=threads".to_owned(),
        format!("view=thread&thread_id={}", slack_fake::ts(60, 0)),
        format!("view=thread&thread_id={}", slack_fake::ts(180, 0)),
    ];
    // Every reason a page reads a view's newest end or catches up with, except those that exist to
    // ask Slack what the server does not know (`place`, `reply-place`, and "Older threads…").
    let reasons = [
        "enter", "poll", "live", "mutation", "visible", "reset", "replay", "pull", "expired",
        "older", "search", "counts", "side",
    ];
    for view in &views {
        for reason in reasons {
            let uri = path(
                SLACK_CH,
                &format!("/timeline?{view}&limit=50&reason={reason}"),
            );
            let began = std::time::Instant::now();
            let (status, body) = call(&state, &uri, WRITE_TOKEN).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert!(
                began.elapsed() < AT_ONCE,
                "{uri} waited on Slack: {:?}",
                began.elapsed()
            );
            let held = body["messages"].as_array().map_or(0, Vec::len)
                + body["threads"].as_array().map_or(0, Vec::len);
            assert!(held > 0, "{uri} answered with what the cache holds: {body}");
        }
    }
    assert!(
        !capture.text().contains("server error"),
        "{}",
        capture.text()
    );
}

#[tokio::test]
async fn placing_a_live_message_while_slack_is_limiting_is_answered_from_the_cache_at_once() {
    let (state, fake, clock, _dir) = slack_threads_deployment("place-limited", true).await;
    // Listed longer ago than a read from the cache reads nothing behind (`#695
    // vt-behind-reads`), so the counts read below reads behind and meets the rate limit.
    clock.advance(vibe_talk::ops::LISTED_FRESH.as_millis() as i64 + SECOND);
    let all = path(SLACK_CH, "/timeline?view=flat&limit=50&reason=place");
    // Slack answering: placement is still answered from the held copy
    // dated at once (`#2849` residual), its correction behind it.
    let body = ok(&state, &all, WRITE_TOKEN).await;
    assert!(body["refresh_failed"].is_string(), "{body}");
    quiet(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50)).await;
    settled(&state).await;
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));

    // Slack starts refusing reads, and has just refused one.
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=counts"),
        WRITE_TOKEN,
    )
    .await;
    quiet(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50)).await;
    let capture = vibe_talk::testing::LogCapture::start();
    // It used to wait out the whole stand-in wait (ten seconds) on a Slack that was refusing it.
    let body = tokio::time::timeout(AT_ONCE, ok(&state, &all, WRITE_TOKEN))
        .await
        .expect("answered from the cache at once while Slack is limiting");
    assert!(
        texts(&body).contains(&"only reply".to_owned()),
        "All from the cache, replies included: {body}"
    );
    assert!(body["refresh_failed"].is_string(), "{body}");
    assert!(
        capture
            .text()
            .contains("read_reason=\"place\" read_view=\"flat\" read_cursor=\"newest\" served_from=\"cache-first\""),
        "{}",
        capture.text()
    );
}

// --- `#695 vt-behind-reads`: no Slack read behind a poll the live feed already answers ----------

#[tokio::test]
async fn a_poll_of_a_live_fed_view_listed_lately_spends_no_slack_call() {
    // Main and both threads were just read upstream, so the cache listed each one's newest end now.
    let (state, fake, clock, _dir) = slack_threads_deployment("behind-fresh", true).await;
    let (history, replies) = (
        fake.calls("conversations.history"),
        fake.calls("conversations.replies"),
    );
    let thread = format!("view=thread&thread_id={}", slack_fake::ts(60, 0));
    for view in ["view=main", "view=flat", thread.as_str()] {
        let body = ok(
            &state,
            &path(SLACK_CH, &format!("/timeline?{view}&limit=50&reason=poll")),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            body["refresh_failed"].is_string(),
            "still the cache's answer, answering for nothing it lacks: {body}"
        );
        assert!(body["as_of"].is_string(), "{body}");
    }
    settled(&state).await;
    assert_eq!(
        (
            fake.calls("conversations.history"),
            fake.calls("conversations.replies")
        ),
        (history, replies),
        "no read behind a poll of a view the live feed and a listing just brought"
    );

    // The thread list's way back is Slack's own: it is still read behind.
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    quiet(&state, &threads_key(50)).await;
    assert_eq!(fake.calls("conversations.history"), history + 1);

    // Past the window, a poll reads behind its answer again.
    clock.advance(vibe_talk::ops::LISTED_FRESH.as_millis() as i64 + SECOND);
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    quiet(&state, &newest_key(SLACK_CH, TimelineView::Main, 50)).await;
    assert_eq!(fake.calls("conversations.history"), history + 2);
}

/// A server voice that answers at once.
struct QuickSpeech;

#[async_trait::async_trait]
impl vibe_talk::speech::SpeechProvider for QuickSpeech {
    fn describe(&self) -> vibe_talk::speech::Description {
        vibe_talk::speech::Description {
            backend: "quick-test",
            label: "Quick test voice".to_owned(),
            playback: vibe_talk::speech::Playback::Audio,
            local_only: false,
            pacing: Some(vibe_talk::speech::DEVICE_PACING),
            chain: vec![],
        }
    }

    async fn speak(
        &self,
        text: &str,
        _speed: Option<f64>,
    ) -> Result<vibe_talk::speech::Speech, vibe_talk::speech::SpeechError> {
        Ok(vibe_talk::speech::Speech {
            audio: text.as_bytes().to_vec(),
            content_type: "audio/test".to_owned(),
        })
    }
}

async fn post(state: &AppState, uri: &str, body: &Value) -> (StatusCode, Value) {
    write(state, "POST", uri, body).await
}

async fn put(state: &AppState, uri: &str, body: &Value) -> (StatusCode, Value) {
    write(state, "PUT", uri, body).await
}

async fn write(state: &AppState, method: &str, uri: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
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

#[tokio::test]
async fn read_aloud_of_a_message_the_cache_holds_fetches_nothing_and_a_miss_still_fetches() {
    let (mut state, fake, _clock, _dir) =
        slack_threads_deployment("cache-first-speech", true).await;
    state.speech = Arc::new(QuickSpeech);
    let root = slack_fake::ts(60, 0);
    let thread = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    let ids: Vec<String> = thread["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| message["id"].as_str().expect("an id").to_owned())
        .collect();
    assert_eq!(ids.len(), 3, "{thread}");
    settled(&state).await;
    // Long past the page's own read: nothing in the read-ahead memory.
    state.read_ahead.clear();
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let calls = || fake.calls("conversations.replies") + fake.calls("conversations.history");
    let before = calls();
    let capture = vibe_talk::testing::LogCapture::start();
    let prepare = path(SLACK_CH, "/speech/prepare");
    let began = std::time::Instant::now();
    let (status, body) = post(
        &state,
        &prepare,
        &serde_json::json!({ "thread_id": root, "ids": [ids[0], ids[2]] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
    let prepared: Vec<&str> = body["prepared"]
        .as_array()
        .expect("prepared")
        .iter()
        .map(|entry| entry["message_id"].as_str().expect("an id"))
        .collect();
    assert_eq!(prepared, [ids[0].as_str(), ids[2].as_str()], "{body}");
    assert_eq!(calls(), before, "no Slack call");
    let text = capture.text();
    assert!(
        text.contains("cache_hits=2") && text.contains("fetches=0"),
        "{text}"
    );
    assert!(text.contains(" served_from=\"held\""), "{text}");

    // A message the cache does not hold is fetched, as before.
    fake.with(|fixture| {
        slack_fake::add_reply(fixture, SLACK_CH, &root, &slack_fake::ts(75, 0), "unseen");
    });
    let missing = vibe_talk::slack::ids::message_id_from_ts(&slack_fake::ts(75, 0))
        .expect("an id")
        .0;
    let (status, body) = post(
        &state,
        &prepare,
        &serde_json::json!({ "thread_id": root, "ids": [missing.clone()] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // `#2066 vibe-talk-page-freeze`: the delayed fetch (3 s) outlasts the preparation's
    // bounded wait, so this answer carries no ticket yet and says the fetch is behind
    // it. The fetch still goes to the provider and lands behind the answer, and the
    // next preparation then finds the message held.
    let text = capture.text();
    assert!(
        text.contains("fetch_behind=true") && text.contains("missing=1"),
        "{text}"
    );
    let waited = std::time::Instant::now();
    while calls() <= before {
        assert!(
            waited.elapsed() < Duration::from_secs(10),
            "the miss never went to Slack"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Landed behind: remembered, so asking again prepares it with no new call. The
    // landing itself — the message held in read-ahead memory — is the condition
    // waited for, checked without preparing (a re-ask would fetch of its own).
    let chan = vibe_talk::model::ChannelId(SLACK_CH.to_owned());
    let waited = std::time::Instant::now();
    while state
        .read_ahead
        .recall(&chan, Some(root.as_str()), std::slice::from_ref(&missing))
        .is_empty()
    {
        assert!(
            waited.elapsed() < Duration::from_secs(15),
            "the behind fetch never landed"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let landed_calls = calls();
    let (status, body) = post(
        &state,
        &prepare,
        &serde_json::json!({ "thread_id": root, "ids": [missing.clone()] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body["prepared"].as_array().expect("prepared").is_empty(),
        "the landed message was not prepared from memory: {body}"
    );
    assert_eq!(
        calls(),
        landed_calls,
        "the landed message was fetched again"
    );
}

#[tokio::test]
async fn an_expired_cursor_behind_an_answer_from_the_cache_is_the_next_read_s_answer() {
    let d = deployment("cache-first-expired").await;
    let after = forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    d.chat
        .fail_timelines(Some(ChatError::CursorExpired("too old".to_owned())));
    let poll = path(
        READ_CHANNEL,
        &format!("/timeline?view=main&limit=50&after={after}&reason=poll"),
    );
    let body = ok(&d.state, &poll, WRITE_TOKEN).await;
    assert!(body["refresh_failed"].is_string(), "{body}");
    landed(
        &d.state,
        &RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None),
        Some(&after),
    )
    .await;
    // The page's next read from the same cursor learns it expired, and reads the newest page.
    let (status, body) = call(&d.state, &poll, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["error"], "cursor_expired", "{body}");
}

#[tokio::test]
async fn an_answer_from_the_cache_is_dated_by_the_last_upstream_read_that_answered() {
    let d = deployment("cache-first-dated").await;
    let after = forward_cursor(&d).await;
    let listed = T0 + HOUR;
    d.clock.advance(2 * HOUR);
    let poll = |after: &str| {
        path(
            READ_CHANNEL,
            &format!("/timeline?view=main&limit=50&after={after}&reason=poll"),
        )
    };
    let forward =
        RefreshKey::timeline_forward(ChannelId(READ_CHANNEL.to_owned()), TimelineView::Main, None);
    let as_of = |body: &Value| {
        vibe_talk::clock::instant_ms(body["as_of"].as_str().expect("dated")).expect("an instant")
    };

    // The provider is failing: every answer is the cache's, dated by its last listing, however
    // long that goes on, so the page says it could not refresh.
    d.chat.fail_timelines(Some(rate_limited()));
    for _ in 0..2 {
        let body = ok(&d.state, &poll(&after), WRITE_TOKEN).await;
        assert!(body["refresh_failed"].is_string(), "{body}");
        assert_eq!(as_of(&body), listed, "{body}");
        quiet(&d.state, &forward).await;
    }

    // It answers again: the catch-up behind lands for the next read from that cursor, and the
    // read after it, from the cache again, is as new as that catch-up, which listed nothing.
    // `#1227 poll-storm-stale-thread`: the failed refreshes backed the view's schedule off, so
    // the recovery read comes once that has passed (aged here, as the minutes would age it).
    d.chat.fail_timelines(None);
    d.state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_BACKOFF_MAX);
    ok(&d.state, &poll(&after), WRITE_TOKEN).await;
    landed(&d.state, &forward, Some(&after)).await;
    let body = ok(&d.state, &poll(&after), WRITE_TOKEN).await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
    let next = body["next_after"].as_str().expect("a cursor").to_owned();
    let body = ok(&d.state, &poll(&url_encode(&next)), WRITE_TOKEN).await;
    assert!(body["refresh_failed"].is_string(), "{body}");
    assert_eq!(as_of(&body), T0 + 3 * HOUR, "{body}");
}

/// A voice catch-up of the Slack channel, as `recent_activity` asks for one over the last `hours`
/// counted back from the fixtures' clock. The two booleans are the request's own, in its order:
/// `unread_only`, then `include_system` (`#3468`).
async fn slack_catch_up(
    state: &AppState,
    hours: u64,
    unread_only: bool,
    include_system: bool,
) -> vibe_talk::ops::Activity {
    vibe_talk::ops::activity(
        state,
        vibe_talk::auth::Scope::Write,
        vibe_talk::ops::ActivityRequest {
            hours: Some(hours),
            per_channel_limit: None,
            channel: None,
            now_ms: slack_ms(3_600),
            unread_only,
            channels: &[],
            include_system,
        },
    )
    .await
    .expect("a catch-up answers")
}

/// `#649 voice-agent-tools`. The owner's catch-up of 2026-10-28: after a restart this server held
/// no window of any channel in memory, Slack was rate-limiting history and replies, every channel
/// missed its eight-second read, and the answer said there were no messages in any channel. With
/// the message cache holding the channel, the catch-up answers from it at once, replies and all,
/// says it is the cache's copy and how old, and reads Slack behind the answer; once that read is
/// rate-limited, the next catch-up does not start it again.
#[tokio::test]
async fn a_catch_up_with_nothing_held_answers_from_the_cache_at_once_under_a_rate_limit() {
    let (state, fake, _clock, _dir) = slack_threads_deployment("catch-up-cache-first", false).await;
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    let channel = ChannelId(SLACK_CH.to_owned());
    assert!(!state.live.recent().holds(&channel), "nothing in memory");

    let began = std::time::Instant::now();
    let activity = slack_catch_up(&state, 12, false, false).await;
    let took = began.elapsed();
    eprintln!(
        "voice-agent-tools measurement: recent_activity from the cache, nothing held, Slack \
         rate-limited: {} ms",
        took.as_millis()
    );
    // Measured at 1 ms on its own; the bound is the suite's "at once", which a loaded parallel run
    // still meets, rather than the 300 ms target, which only an idle host can be held to.
    assert!(took < AT_ONCE, "{took:?}");
    let part = &activity.channels[0];
    assert!(
        matches!(
            part.currency,
            vibe_talk::ops::Currency::Cached { age, .. } if age < Duration::from_secs(3_600)
        ),
        "the cache's copy, dated by its own clock: {:?}",
        part.currency
    );
    assert!(part.copied_at.is_some(), "says what time the copy is as of");
    let read = part.read.as_ref().expect("answered");
    let said: Vec<&str> = read.messages.iter().map(|m| m.content.as_str()).collect();
    for text in ["message 0", "first reply", "only reply", "message 5"] {
        assert!(said.contains(&text), "{text}: {said:?}");
    }
    let sources = activity.sources();
    assert_eq!((sources.cached, sources.unread), (1, 0), "{sources:?}");
    assert_eq!(sources.served_from(), "cache");

    // The read behind the answer meets the rate limit; the next catch-up names the failure and
    // starts no read of its own while the backoff runs.
    tokio::time::timeout(WAIT, async {
        while state.live.recent().snapshot(&channel).failure.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the read behind the answer failed on the rate limit");
    assert!(state.live.recent().backing_off(&channel));
    let history = fake.calls("conversations.history");
    let activity = slack_catch_up(&state, 12, false, false).await;
    assert!(
        matches!(
            activity.channels[0].currency,
            vibe_talk::ops::Currency::Cached {
                failed: Some(_),
                ..
            }
        ),
        "{:?}",
        activity.channels[0].currency
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fake.calls("conversations.history"),
        history,
        "no read started while Slack is refusing them"
    );
}

/// One MCP tool call as the voice agent makes it with the write token, and its text.
async fn agent_tool(state: &AppState, name: &str, arguments: Value) -> String {
    let outcome = vibe_talk::mcp::protocol::dispatch(
        state,
        vibe_talk::auth::Scope::Write,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }),
    )
    .await;
    let vibe_talk::mcp::protocol::Outcome::Reply(response) = outcome else {
        panic!("{name}: no reply");
    };
    let result = response.result.as_ref().expect("a result");
    assert_eq!(result["isError"], false, "{name}: {result}");
    result["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_owned()
}

/// `#649 voice-agent-tools`. Every read tool the voice agent has, answered from the message cache
/// while Slack is rate-limiting every read and slow besides: read_message, digest_channel,
/// find_message, read_page (the newest page, and a page since an instant the cache reaches past)
/// and count_messages since that instant. Each answers within a second with what the cache holds,
/// and its access line says it came from the cache.
#[tokio::test]
async fn every_voice_agent_read_tool_answers_from_the_cache_while_slack_is_refusing_reads() {
    let (state, fake, _clock, _dir) = slack_threads_deployment("tools-cache-first", false).await;
    for method in [
        "conversations.history",
        "conversations.replies",
        "conversations.info",
    ] {
        rate_limit(&fake, method);
    }
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let capture = vibe_talk::testing::LogCapture::start();
    let since = vibe_talk::clock::iso_from_ms(slack_ms(30));
    // The id read_message is handed, as the agent would have it: from a line it read.
    let digest = agent_tool(
        &state,
        "digest_channel",
        serde_json::json!({ "channel_id": SLACK_CH }),
    )
    .await;
    let fourth = digest
        .lines()
        .find(|line| line.ends_with("] message 4"))
        .and_then(|line| line.strip_prefix('['))
        .and_then(|line| line.split(' ').next())
        .expect("the digest lists message 4")
        .to_owned();
    for (tool, arguments, expect) in [
        (
            "read_message",
            serde_json::json!({ "channel_id": SLACK_CH, "message_id": fourth }),
            "message 4",
        ),
        (
            "digest_channel",
            serde_json::json!({ "channel_id": SLACK_CH }),
            "message 5",
        ),
        (
            "find_message",
            serde_json::json!({ "channel_id": SLACK_CH, "query": "message 3" }),
            "message 3",
        ),
        (
            "read_page",
            serde_json::json!({ "channel_id": SLACK_CH }),
            "message 5",
        ),
        (
            "read_page",
            serde_json::json!({ "channel_id": SLACK_CH, "since": since }),
            "message 1",
        ),
        (
            "count_messages",
            serde_json::json!({ "channel_id": SLACK_CH, "since": since }),
            "holds AT LEAST 5 messages",
        ),
    ] {
        let began = std::time::Instant::now();
        let text = agent_tool(&state, tool, arguments).await;
        let took = began.elapsed();
        eprintln!(
            "voice-agent-tools measurement: {tool} from the cache under a rate limit: {} ms",
            took.as_millis()
        );
        assert!(took < AT_ONCE, "{tool}: {took:?}");
        assert!(text.contains(expect), "{tool}: {text}");
    }
    let page = agent_tool(
        &state,
        "read_page",
        serde_json::json!({ "channel_id": SLACK_CH }),
    )
    .await;
    assert!(page.contains("From this server's copy, as of "), "{page}");
    let log = capture.text();
    assert!(
        log.matches(" served_from=\"cache-first\"").count() >= 6,
        "{log}"
    );
}

// --- `#650 cache-first-older-reads` ---------------------------------------------------------------

/// A table that keeps every day (`#595 cache-full-history`): with no age limit the copy's claims
/// reach a channel's start, and say nothing is older. The walk itself is not started in a test.
const FULL_HISTORY: &str = "\n[message_cache]\nbackfill = \"full\"\n";

/// Read Slack's Main upstream again past the unsettled band of the deployment's fill, with serving
/// still off, so the copy's claims reach its newest messages: a page's oldest message then lies in
/// the claims, as one fifty messages down does in a live channel.
async fn settle_band(state: &AppState, clock: &ManualClock) {
    clock.advance(11 * MINUTE);
    ok(
        state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(state).await;
}

/// The `served_from` words of the access lines `capture` holds for `channel`'s timeline, in order.
fn served_from(capture: &vibe_talk::testing::LogCapture, channel: &str) -> Vec<String> {
    capture
        .access_lines()
        .into_iter()
        .filter(|line| line.contains(&format!("/channels/{channel}/timeline")))
        .filter_map(|line| {
            line.split(" served_from=\"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .map(str::to_owned)
        })
        .collect()
}

#[tokio::test]
async fn slack_s_all_held_from_its_start_says_there_is_nothing_older_so_the_page_never_steps_back()
{
    // The loop the issue found: a page at the top of a view the server's copy holds whole, from
    // its start, was told there was more, stepped back after every poll, and each step walked
    // Slack to learn there was nothing. The copy now says so itself.
    let (state, fake, clock, _dir) =
        slack_threads_deployment_with("older-all-start", false, FULL_HISTORY).await;
    settle_band(&state, &clock).await;
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    for reason in ["poll", "older", "search"] {
        let began = std::time::Instant::now();
        let body = ok(
            &state,
            &path(
                SLACK_CH,
                &format!("/timeline?view=flat&limit=50&reason={reason}"),
            ),
            WRITE_TOKEN,
        )
        .await;
        assert!(began.elapsed() < AT_ONCE, "{reason}: {:?}", began.elapsed());
        assert!(body["refresh_failed"].is_string(), "{reason}: {body}");
        assert_eq!(body["has_more"], false, "{reason}: {body}");
        assert!(body["next_before"].is_null(), "{reason}: {body}");
    }
}

#[tokio::test]
async fn slack_s_all_steps_back_from_the_servers_copy_without_waiting_on_slack() {
    // Every newest page of All comes from the copy, with this server's cursor; every step back
    // from it walked Slack from its newest page, 2.6 s a step and once 21 s. The copy holds the
    // whole history, so the steps come from it, to the start.
    let (state, fake, clock, _dir) =
        slack_threads_deployment_with("older-all-steps", false, FULL_HISTORY).await;
    settle_band(&state, &clock).await;
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let capture = vibe_talk::testing::LogCapture::start();
    let newest = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=2&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&newest), ["message 4", "message 5"], "{newest}");
    assert_eq!(newest["has_more"], true, "{newest}");
    let mut cursor = served_cursor(&newest);
    let mut steps = Vec::new();
    loop {
        let began = std::time::Instant::now();
        let older = ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=flat&limit=2&reason=older&before={}",
                    url_encode(&cursor)
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
        assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
        // Its replies are the newest the copy holds of each thread, as All's stand-in's are: the
        // page takes nothing out for lacking one.
        assert!(older["refresh_failed"].is_string(), "{older}");
        assert!(older["next_after"].is_null(), "{older}");
        steps.push(texts(&older));
        if older["has_more"] == false {
            break;
        }
        cursor = served_cursor(&older);
        assert!(
            steps.len() < 5,
            "the steps never reached the start: {steps:?}"
        );
    }
    assert_eq!(
        steps,
        [
            vec!["message 2", "message 3", "only reply"],
            vec!["message 0", "message 1", "first reply", "second reply"],
        ],
    );
    let words = served_from(&capture, SLACK_CH);
    assert_eq!(
        words.first().map(String::as_str),
        Some("cache-first"),
        "{words:?}"
    );
    assert!(
        words[1..].iter().all(|word| word == "cache-older"),
        "{words:?}"
    );
}

#[tokio::test]
async fn a_step_back_the_copy_cannot_prove_still_reads_the_provider() {
    // `#3235`: rows this server holds answer even where no claim reaches
    // them, with the gap named and more said below, so the reader isn't held
    // behind a walk for messages already here. The step past what it holds
    // is the one that reads the provider.
    let d = deployment("older-unproven").await;
    d.fill_newest(5).await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(5).await;
    let cursor = served_cursor(&body);
    let capture = vibe_talk::testing::LogCapture::start();
    let mut older = d.step_landed(5, &cursor).await;
    if texts(&older).is_empty() {
        // The walk spent its pages first this time; its cursor goes on.
        older = d.step_landed(5, &served_cursor(&older)).await;
    }
    assert_eq!(
        texts(&older),
        [
            "message 2",
            "message 3",
            "message 4",
            "message 5",
            "message 6"
        ],
        "{older}"
    );
    assert_eq!(older["has_more"], true, "never a false end: {older}");
    // Either the held rows with their gap named, or the behind read already
    // landed and the provider's clean page: both are this contract, and
    // which one arrives is the host's timing.
    assert!(
        older["refresh_failed"]
            .as_str()
            .is_some_and(|why| why.contains("some may be missing"))
            || older.get("refresh_failed").is_none(),
        "the notice names the gap, or there is none: {older}"
    );
    let held_cursor = older["next_before"]
        .as_str()
        .expect("a way back")
        .to_owned();
    let landed = d.step_landed(5, &held_cursor).await;
    assert!(
        !texts(&landed).is_empty() || landed["has_more"] == false,
        "past what it holds, the provider answers: {landed} {:?}",
        served_from(&capture, READ_CHANNEL)
    );
    assert!(
        served_from(&capture, READ_CHANNEL)
            .iter()
            .any(|word| word == "landed" || word == "cache-older-pending"),
        "{:?}",
        served_from(&capture, READ_CHANNEL)
    );
}

#[tokio::test]
async fn a_step_back_the_copy_cannot_prove_answers_its_covered_rows_at_once() {
    // `#2066 vibe-talk-page-freeze`: the copy holds the newest eight, so a step of three
    // from a served page of three is proven once — and the NEXT step is short (two held,
    // nothing more) without coverage from the start, which proof refuses. It used to wait
    // the provider race out and answer empty; now the covered rows answer at once,
    // saying there is more (never a false end of history), marked as the copy's
    // provisional answer, with this server's cursor at the oldest row served — and the
    // step after that continues from there to the provider for what the copy never held.
    let d = deployment("older-partial").await;
    d.fill_newest(8).await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(3).await;
    let cursor = served_cursor(&body);
    let proven_step = d.step_back(3, &cursor).await;
    assert_eq!(
        texts(&proven_step),
        ["message 6", "message 7", "message 8"],
        "{proven_step}"
    );
    let cursor = served_cursor(&proven_step);
    let capture = vibe_talk::testing::LogCapture::start();
    let began = std::time::Instant::now();
    let partial = d.step_back(3, &cursor).await;
    assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
    assert_eq!(texts(&partial), ["message 4", "message 5"], "{partial}");
    assert_eq!(
        partial["has_more"], true,
        "a partial page claimed the end of history: {partial}"
    );
    assert!(partial["refresh_failed"].is_string(), "{partial}");
    assert!(
        partial["next_before"]
            .as_str()
            .is_some_and(|next| next.starts_with(vibe_talk::timeline_served::PREFIX)),
        "a partial page carried a provider cursor: {partial}"
    );
    assert_eq!(served_from(&capture, READ_CHANNEL), ["cache-older-partial"]);
    // From the partial page's own cursor the walk continues correctly: the copy holds
    // nothing below message 4, so the provider answers — no row skipped, none repeated.
    let mut cursor = served_cursor(&partial);
    let mut rest: Vec<String> = Vec::new();
    loop {
        let step = d.step_landed(3, &cursor).await;
        rest.extend(texts(&step));
        if step["has_more"] == false {
            break;
        }
        cursor = step["next_before"]
            .as_str()
            .expect("a step with more below carries a cursor")
            .to_owned();
        assert!(
            rest.len() <= 4,
            "the walk never reached the start: {rest:?}"
        );
    }
    rest.sort();
    assert_eq!(rest, ["message 0", "message 1", "message 2", "message 3"]);
}

#[tokio::test]
async fn all_s_counts_read_never_waits_on_slack_and_the_next_one_takes_the_read_behind_it() {
    // `read_reason=counts` waited 8.6 s on Slack. Answered from the copy, it says so, and the read
    // made behind it is what the page's next counts read takes: the provider's own page, which
    // ends the page's asking.
    let (state, fake, _clock, _dir) = slack_threads_deployment("older-counts", false).await;
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3)));
    let counts_read = path(SLACK_CH, "/timeline?view=flat&limit=50&reason=counts");
    let began = std::time::Instant::now();
    let body = ok(&state, &counts_read, WRITE_TOKEN).await;
    assert!(began.elapsed() < AT_ONCE, "{:?}", began.elapsed());
    assert!(body["refresh_failed"].is_string(), "{body}");
    landed(&state, &newest_key(SLACK_CH, TimelineView::Flat, 50), None).await;
    let calls = fake.calls("conversations.history");
    let capture = vibe_talk::testing::LogCapture::start();
    let body = ok(&state, &counts_read, WRITE_TOKEN).await;
    assert!(body.get("refresh_failed").is_none(), "{body}");
    assert_eq!(fake.calls("conversations.history"), calls);
    assert_eq!(served_from(&capture, SLACK_CH), ["landed"]);
}

#[tokio::test]
async fn a_step_back_over_a_drop_the_writer_has_not_recorded_reads_the_provider() {
    // Something seen of the channel was not offered after the copy's claims were listed: it may
    // have been an edit or a deletion in the stretch, so the copy does not answer for it, even
    // before the writer has written the drop down.
    let d = deployment("older-dropped").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(5).await;
    let cursor = served_cursor(&body);
    d.state
        .message_cache
        .cache()
        .expect("a cache")
        .mark_suspect(&ChanKey::new(LEGACY.to_owned(), READ_CHANNEL));
    let capture = vibe_talk::testing::LogCapture::start();
    let mut older = d.step_landed(5, &cursor).await;
    if texts(&older).is_empty() {
        // The walk spent its pages first this time; its cursor goes on.
        older = d.step_landed(5, &served_cursor(&older)).await;
    }
    assert_eq!(texts(&older).len(), 5, "{older}");
    assert_eq!(
        served_from(&capture, READ_CHANNEL),
        ["cache-older-pending", "landed"],
        "pending, then the provider walk: the suspect copy answered nothing"
    );
}

/// The instant an answer says it is complete up to (`as_of`), in Unix milliseconds.
fn as_of_ms(body: &Value) -> i64 {
    body["as_of"]
        .as_str()
        .unwrap_or_else(|| panic!("an as_of: {body}"))
        .parse::<jiff::Timestamp>()
        .expect("an RFC 3339 instant")
        .as_millisecond()
}

/// `#708 vt-live-push`, the owner's rule: the server never presents a thread as complete when it
/// knows messages are missing. The cache holds a thread's two replies; a read of Main then brings
/// its root counting three, and the thread's own read is refused. The answer from the cache says
/// it lacks one, and is dated no later than the thread's last listing, so the page says it could
/// not bring it up to date rather than "Updated" a minute ago.
#[tokio::test]
async fn a_thread_whose_root_counts_more_replies_than_are_held_is_never_answered_as_complete() {
    let (state, fake, clock, _dir) = slack_threads_deployment("thread-shortfall", false).await;
    let listed = clock.now();
    let root = slack_fake::ts(60, 0);
    let thread = path(
        SLACK_CH,
        &format!("/timeline?view=thread&thread_id={root}&limit=50&reason=poll"),
    );
    rate_limit(&fake, "conversations.replies");
    clock.advance(10 * MINUTE);
    // Held whole: the answer from the cache is only the cache's.
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    let held = body["refresh_failed"].as_str().expect("from the cache");
    assert!(!held.contains("counts"), "{body}");

    fake.with(|state| {
        slack_fake::add_reply(
            state,
            SLACK_CH,
            &root,
            &slack_fake::ts(90, 0),
            "third reply",
        );
    });
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    clock.advance(MINUTE);
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    let why = body["refresh_failed"]
        .as_str()
        .unwrap_or_else(|| panic!("an answer that admits it is short: {body}"));
    assert!(
        why.contains("counts 3 replies") && why.contains("holds 2"),
        "{body}"
    );
    assert!(
        as_of_ms(&body) <= listed,
        "dated by the thread's last listing, never by when its rows were seen: {body}"
    );
    assert_eq!(
        texts(&body),
        ["message 1", "first reply", "second reply"],
        "what is held is still shown"
    );
}

/// `#708 vt-live-push`: a channel whose event stream reported records lost is not presented as
/// complete by an answer from the cache, even for a thread the cache holds whole, until a live read
/// begun after the report ends well, and, where the relist runs, a relist begun after it too.
#[tokio::test]
async fn a_channel_whose_stream_lost_records_is_not_answered_as_complete_until_read_again() {
    let (state, fake, clock, _dir) = slack_threads_deployment("stream-gap", true).await;
    state.live.note_relist_running();
    let listed = clock.now();
    let thread = path(
        SLACK_CH,
        &format!(
            "/timeline?view=thread&thread_id={}&limit=50&reason=poll",
            slack_fake::ts(180, 0)
        ),
    );
    rate_limit(&fake, "conversations.replies");
    clock.advance(10 * MINUTE);
    let outcome = vibe_talk::live_tail::ingest(
        &state,
        vibe_talk::slack::tail::TailRecord::Gap {
            from: Some(10),
            to: Some(20),
        },
        clock.now(),
    )
    .await
    .expect("ingested");
    assert_eq!(outcome, vibe_talk::live_tail::TailOutcome::Gap(1));
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    let why = body["refresh_failed"].as_str().expect("from the cache");
    assert!(why.contains("lost messages"), "{body}");
    assert!(as_of_ms(&body) <= listed, "{body}");

    let channel = ChannelId(SLACK_CH.to_owned());
    // A live read that began before the report proves nothing of it…
    state.live.note_reconciled(&channel, clock.now() - SECOND);
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    assert!(
        body["refresh_failed"]
            .as_str()
            .is_some_and(|why| why.contains("lost messages")),
        "{body}"
    );
    // …and one begun after it is not enough while the relist has not read the channel since…
    clock.advance(SECOND);
    state.live.note_reconciled(&channel, clock.now());
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    assert!(
        body["refresh_failed"]
            .as_str()
            .is_some_and(|why| why.contains("lost messages")),
        "{body}"
    );
    // …until it has, too.
    state.live.note_relisted(&channel, clock.now());
    clock.advance(SECOND);
    state.live.note_reconciled(&channel, clock.now());
    let body = ok(&state, &thread, WRITE_TOKEN).await;
    assert!(
        body["refresh_failed"]
            .as_str()
            .is_some_and(|why| !why.contains("lost messages")),
        "{body}"
    );
}

/// `#708 vt-live-push`: the provider may count a reply the server never keeps (a system event). A
/// listing of the whole thread from its root, begun after the count was learned, stands for the
/// thread, so it is not answered as short for ever.
#[tokio::test]
async fn a_thread_listed_whole_since_its_count_is_complete_whatever_the_count_says() {
    let (state, fake, clock, _dir) = slack_threads_deployment("thread-uncounted", false).await;
    // `#2286`: the rate-limited reads below wait out thirty-second Retry-Afters
    // on tokio time, never the host's; the cache clock above is already manual.
    tokio::time::pause();
    let root = slack_fake::ts(60, 0);
    fake.with(|state| {
        slack_fake::add_reply_message(
            state,
            SLACK_CH,
            &root,
            slack_fake::system(&slack_fake::ts(90, 0), "channel_join"),
        );
    });
    clock.advance(MINUTE);
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled_event(&state).await;
    let thread = |reason: &str| {
        path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50{reason}"),
        )
    };
    rate_limit(&fake, "conversations.replies");
    clock.advance(MINUTE);
    let body = ok(&state, &thread("&reason=poll"), WRITE_TOKEN).await;
    assert!(
        body["refresh_failed"]
            .as_str()
            .is_some_and(|why| why.contains("counts 3 replies")),
        "the count was learned after the last listing: {body}"
    );
    fake.with(|state| {
        state.rate_limit_many.clear();
    });
    clock.advance(MINUTE);
    // The whole listing itself, internal and in-band: HTTP would
    // answer the held thread dated and read behind it (`#3204`), and
    // this test is about what a listing that has landed proves.
    in_band(
        &state,
        SLACK_CH,
        vibe_talk::threads::TimelineRequest {
            thread_id: Some(root.clone()),
            ..ask(TimelineView::Thread, 50)
        },
    )
    .await;
    settled_event(&state).await;
    rate_limit(&fake, "conversations.replies");
    // Past what the serve rule trusts, so the answer is the cache's first, with its read behind.
    clock.advance(30 * MINUTE);
    // Another page size, so no read landed behind an earlier answer stands for this one.
    let body = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=40&reason=poll"),
        ),
        WRITE_TOKEN,
    )
    .await;
    let why = body["refresh_failed"]
        .as_str()
        .unwrap_or_else(|| panic!("an answer from the cache first: {body}"));
    assert!(
        !why.contains("counts"),
        "a listing since proves it whole: {body}"
    );
}

/// `#934 voice-page-reply-parent-arrow`: a reply and a quote-reply posted in the channel and inside
/// a thread still say what they answer when the cache serves them (`[message_cache] serve = true`),
/// with Slack refusing every read, and still do after a restart reads this server's pointers back.
/// Slack keeps no pointer of its own; with our metadata dropped on the way the cache has only the
/// server's record to go by.
#[tokio::test]
async fn replies_served_from_the_cache_keep_their_parents_and_do_after_a_restart() {
    for drops_metadata in [false, true] {
        served_replies_keep_their_parents(drops_metadata).await;
    }
}

async fn served_replies_keep_their_parents(drops_metadata: bool) {
    let transport = if drops_metadata {
        "metadata dropped"
    } else {
        "Slack"
    };
    let tag = if drops_metadata {
        "served-replies-bare"
    } else {
        "served-replies"
    };
    let (state, fake, clock, _dir) = slack_threads_deployment(tag, true).await;
    fake.with(|fixture| fixture.drops_metadata = drops_metadata);
    let id = |at: i64| {
        vibe_talk::slack::message_id_from_ts(&slack_fake::ts(at, 0))
            .expect("an id")
            .0
    };
    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let in_thread = main["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["id"] == serde_json::json!(id(60)))
        .and_then(|m| m["thread"]["id"].as_str())
        .expect("message 1 heads its thread")
        .to_owned();
    // (what, text, the parent, posted inside the thread)
    let cases = [
        ("a reply in the channel", "yes", id(0), false),
        (
            "a quote-reply in the channel",
            "> message 2\nagreed",
            id(120),
            false,
        ),
        ("a reply inside a thread", "suits me", id(70), true),
        (
            "a quote-reply inside a thread",
            "> second reply\nfine by me",
            id(80),
            true,
        ),
    ];
    let mut posted = Vec::new();
    for (n, (what, text, parent, inside)) in cases.iter().enumerate() {
        let mut body = serde_json::json!({
            "text": text, "reply_to": parent, "idempotency_key": format!("k-934-{n}"),
        });
        if *inside {
            body["thread_id"] = serde_json::json!(in_thread);
        }
        let (status, answered) = post(&state, &path(SLACK_CH, "/reply"), &body).await;
        assert_eq!(status, StatusCode::OK, "{what}: {answered}");
        let thread = answered["posted"]["thread"]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{what} was posted in a thread: {answered}"))
            .to_owned();
        posted.push((
            *what,
            thread,
            answered["posted"]["id"].clone(),
            parent.clone(),
        ));
    }
    let thread_page = |thread: &str| {
        path(
            SLACK_CH,
            &format!(
                "/timeline?view=thread&thread_id={}&limit=50",
                url_encode(thread)
            ),
        )
    };
    // The cache holds each thread as Slack answers it, and then serves it.
    clock.advance(SECOND);
    for (_, thread, _, _) in &posted {
        ok(&state, &thread_page(thread), WRITE_TOKEN).await;
    }
    settled(&state).await;
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    let mut restarted = state.clone();
    restarted.reply_pointers = Arc::new(vibe_talk::reply_pointers::ReplyPointers::new());
    assert_eq!(
        restarted.restore_reply_pointers().await.expect("restored"),
        cases.len()
    );
    for (server, when) in [(&state, "served"), (&restarted, "served after a restart")] {
        for (what, thread, reply_id, parent) in &posted {
            let began = std::time::Instant::now();
            // A page entering the thread, as it does when the reader opens it.
            let entering = format!("{}&reason=enter", thread_page(thread));
            let page = ok(server, &entering, WRITE_TOKEN).await;
            assert!(
                began.elapsed() < AT_ONCE,
                "{what}: the thread was not served from the cache: {:?}",
                began.elapsed()
            );
            let found = page["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .find(|m| m["id"] == *reply_id)
                .unwrap_or_else(|| {
                    panic!("{transport}: {when}, the thread does not hold {what}: {page}")
                });
            assert_eq!(
                found["reply_to"],
                serde_json::json!(parent),
                "{transport}: {when}, {what} lost what it answers"
            );
        }
    }
}

// --- `#1886 vibe-talk-transcripts-view` part A: transcript threads hidden everywhere ---

fn trace_meta(kind: &str, day: &str) -> Value {
    serde_json::json!({"event_type": "agentctl_trace",
        "event_payload": {"v": 1, "kind": kind, "agent": "liaison", "team": null,
                          "session": "s1", "day": day, "seq": 1, "trigger": "owner"}})
}

async fn slack_transcript_deployment(
    tag: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    slack_transcript_deployment_with(tag, "").await
}

async fn slack_transcript_deployment_with(
    tag: &str,
    extra: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let mut history: Vec<Value> = (0..3)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    // Trace thread A: root with metadata + title, two entry replies with metadata.
    let mut root_a = slack_fake::profiled(
        &slack_fake::ts(600, 0),
        "ULIAISON1",
        "liaison-bot",
        "liaison main session trace, 2026-11-18 ET",
    );
    root_a["metadata"] = trace_meta("root", "2026-11-18");
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut root_a,
        &[
            (
                slack_fake::ts(660, 0),
                "thinking about the cache".to_owned(),
            ),
            (slack_fake::ts(720, 0), "still thinking".to_owned()),
        ],
    );
    if let Some(replies) = fixture
        .replies
        .get_mut(&(SLACK_CH.to_owned(), slack_fake::ts(600, 0)))
    {
        for reply in replies.iter_mut() {
            reply["metadata"] = trace_meta("entry", "2026-11-18");
        }
        // The second entry is v2 and says what the agent sent (`#1886`
        // part C): "message 1" of this channel, and one reference
        // nothing can resolve.
        if let Some(second) = replies.get_mut(1) {
            second["metadata"] = serde_json::json!({"event_type": "agentctl_trace",
            "event_payload": {"v": 2, "kind": "entry", "agent": "liaison", "team": null,
                              "session": "s1", "day": "2026-11-18", "seq": 2, "trigger": "owner",
                              "sent": [
                                  {"thread": slack_fake::ts(60, 0), "msg": slack_fake::ts(60, 0),
                                   "ts": slack_fake::ts(60, 0), "chars": 9},
                                  {"thread": "1799999999.000100", "msg": "1799999999.000100",
                                   "ts": "1799999999.000100", "chars": 4},
                              ]}});
        }
    }
    history.push(root_a);
    // Trace root B: fresh daily root, title only, no metadata, no replies yet.
    let root_b = slack_fake::profiled(
        &slack_fake::ts(900, 0),
        "ULIAISON1",
        "liaison-bot",
        "liaison main session trace, 2026-11-19 ET",
    );
    history.push(root_b);
    history.push(slack_fake::profiled(
        &slack_fake::ts(960, 0),
        "UADA00001",
        "Ada",
        "message after traces",
    ));
    // An ordinary thread, never a transcript: the leak and 404 cases.
    let mut ordinary = slack_fake::profiled(
        &slack_fake::ts(1200, 0),
        "UADA00001",
        "Ada",
        "ordinary private root",
    );
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut ordinary,
        &[
            (slack_fake::ts(1260, 0), "ordinary private reply".to_owned()),
            (slack_fake::ts(1320, 0), "ordinary private tail".to_owned()),
        ],
    );
    history.push(ordinary);
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        "[auth]\nread_token = \"{READ_TOKEN}\"\nwrite_token = \"{WRITE_TOKEN}\"\n\n[[providers]]\nkey = \"{SLACK}\"\nkind = \"slack\"\napi_base = \"{base}\"\ntoken = \"{token}\"\n\n[[channels]]\nid = \"{SLACK_CH}\"\nlabel = \"team\"\nwritable = true\n",
        base = fake.base,
        token = slack_fake::TOKEN,
    ) + extra;
    let (mut state, _d, _s) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    (state, fake, clock, dir)
}

#[tokio::test]
async fn transcript_threads_are_hidden_from_every_timeline_view_but_listed_for_transcripts() {
    let (state, _fake, clock, _dir) = slack_transcript_deployment("probe-transcripts").await;
    for serve in [false, true] {
        if serve {
            clock.advance(HOUR);
        }
        for view in ["main", "flat"] {
            let body = ok(
                &state,
                &path(SLACK_CH, &format!("/timeline?view={view}&limit=50")),
                WRITE_TOKEN,
            )
            .await;
            settled(&state).await;
            let found = texts(&body);
            assert!(
                !found
                    .iter()
                    .any(|t| t.contains("main session trace") || t.contains("thinking")),
                "serve={serve} view={view} leaked: {found:?} body={body}"
            );
        }
        let body = ok(
            &state,
            &path(SLACK_CH, "/timeline?view=threads&limit=50"),
            WRITE_TOKEN,
        )
        .await;
        settled(&state).await;
        let raw = body.to_string();
        assert!(
            !raw.contains("main session trace"),
            "serve={serve} threads leaked: {raw}"
        );
        let root_a = slack_fake::ts(600, 0);
        let body = ok(
            &state,
            &path(
                SLACK_CH,
                &format!("/timeline?view=thread&thread_id={root_a}&limit=50"),
            ),
            WRITE_TOKEN,
        )
        .await;
        settled(&state).await;
        assert!(
            texts(&body).is_empty(),
            "serve={serve} thread view leaked: {body}"
        );
        let body = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
        assert!(
            body.to_string().contains("liaison"),
            "transcripts index missing liaison: {body}"
        );
    }
}

// --- `#3453 vibe-talk-system-messages`: the raw surfaces, both ways ---

/// A Slack channel holding an answered weekly definition thread, an
/// unanswered one (its root has no thread column in the copy, which is the
/// layout hole), and an ordinary thread, filled through the server's own
/// routes so every read below answers from a real copy.
async fn slack_system_deployment(tag: &str) -> (AppState, slack_fake::Fake, TempDir) {
    slack_system_deployment_with(tag, "").await
}

async fn slack_system_deployment_with(
    tag: &str,
    extra: &str,
) -> (AppState, slack_fake::Fake, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let mut history = vec![slack_fake::profiled(
        &slack_fake::ts(0, 0),
        "UADA00001",
        "Ada",
        "message before",
    )];
    let mut weekly = slack_fake::profiled(
        &slack_fake::ts(600, 0),
        "UVIBETALK",
        "vibe-talk",
        &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
    );
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut weekly,
        &[
            (slack_fake::ts(660, 0), "definition request".to_owned()),
            (slack_fake::ts(720, 0), "definition answer".to_owned()),
        ],
    );
    history.push(weekly);
    history.push(slack_fake::profiled(
        &slack_fake::ts(900, 0),
        "UVIBETALK",
        "vibe-talk",
        &vibe_talk::system_threads::glossary_definition_title("2026-12-28"),
    ));
    history.push(slack_fake::profiled(
        &slack_fake::ts(960, 0),
        "UADA00001",
        "Ada",
        "message after",
    ));
    let mut ordinary = slack_fake::profiled(
        &slack_fake::ts(1200, 0),
        "UADA00001",
        "Ada",
        "ordinary root",
    );
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut ordinary,
        &[(slack_fake::ts(1260, 0), "ordinary reply".to_owned())],
    );
    history.push(ordinary);
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        "[auth]\nread_token = \"{READ_TOKEN}\"\nwrite_token = \"{WRITE_TOKEN}\"\n\n[[providers]]\nkey = \"{SLACK}\"\nkind = \"slack\"\napi_base = \"{base}\"\ntoken = \"{token}\"\n\n[[channels]]\nid = \"{SLACK_CH}\"\nlabel = \"team\"\nwritable = true\n",
        base = fake.base,
        token = slack_fake::TOKEN,
    ) + extra;
    let (mut state, _d, _s) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    for root in [slack_fake::ts(600, 0), slack_fake::ts(1200, 0)] {
        let uri = path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={root}&limit=50&include_system=true"),
        );
        ok(&state, &uri, WRITE_TOKEN).await;
        landed(
            &state,
            &RefreshKey::timeline(
                ChannelId(SLACK_CH.to_owned()),
                TimelineView::Thread,
                Some(&root),
                50,
            ),
            None,
        )
        .await;
        ok(&state, &uri, WRITE_TOKEN).await;
    }
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    (state, fake, dir)
}

#[tokio::test]
async fn system_threads_hide_from_every_raw_surface_and_show_marked_when_asked() {
    let (state, _fake, _dir) = slack_system_deployment("system-raw").await;
    let weekly = slack_fake::ts(600, 0);
    // Message ids are Slack's numeric spelling, thread ids its timestamps.
    let shown_main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50&include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    let id_of = |week: &str| {
        let title = vibe_talk::system_threads::glossary_definition_title(week);
        shown_main["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message["content"] == title.as_str())
            .unwrap_or_else(|| panic!("no root for {week}: {shown_main}"))["id"]
            .as_str()
            .expect("an id")
            .to_owned()
    };
    let weekly_root = id_of("2026-12-21");
    let unanswered = id_of("2026-12-28");
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");

    // The feed, both ways. Shown, the weekly thread stands where it stands,
    // carries its stamp, and has no unread or Done fact.
    for view in ["main", "flat"] {
        let hidden = ok(
            &state,
            &path(SLACK_CH, &format!("/timeline?view={view}&limit=50")),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            !texts(&hidden)
                .iter()
                .any(|t| t.contains("glossary definitions")
                    || t.contains("definition request")
                    || t.contains("definition answer")),
            "{view} leaked system traffic: {hidden}"
        );
        assert!(
            hidden.get("settled_below_ms").is_none(),
            "{view}: a hidden system row must not read as deleted: {hidden}"
        );
        let shown = ok(
            &state,
            &path(
                SLACK_CH,
                &format!("/timeline?view={view}&limit=50&include_system=true"),
            ),
            WRITE_TOKEN,
        )
        .await;
        let root = shown["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message["content"] == title.as_str())
            .unwrap_or_else(|| panic!("{view} didn't show the weekly root: {shown}"))
            .clone();
        assert_eq!(
            root["thread"]["system"]["kind"], "glossary_definitions",
            "{root}"
        );
        assert!(root["thread"].get("unread_count").is_none(), "{root}");
        assert!(root["thread"].get("root_done").is_none(), "{root}");
        assert!(root["thread"].get("replies_done").is_none(), "{root}");
        assert!(root.get("noise").is_none(), "system is never noise: {root}");
    }
    // Absent and false both hide them; the flag is a bool, never =1.
    let other = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=main&limit=50&include_system=false",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        !texts(&other).iter().any(|t| t.contains("glossary")),
        "{other}"
    );

    // The thread list and its totals follow the rows, while unread never does.
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    let ids = |body: &Value| -> Vec<String> {
        body["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .map(|thread| thread["id"].as_str().expect("an id").to_owned())
            .collect()
    };
    assert!(!ids(&hidden).contains(&weekly), "{hidden}");
    assert!(ids(&shown).contains(&weekly), "{shown}");
    let card = shown["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|thread| thread["id"] == weekly.as_str())
        .expect("the weekly card")
        .clone();
    assert!(card["system"].is_object(), "{card}");
    assert!(
        card.get("unread_count").is_none() && card.get("root_done").is_none(),
        "{card}"
    );
    assert!(
        card.get("display_name").is_none() && card.get("summary").is_none(),
        "{card}"
    );
    assert_eq!(
        hidden["channel_summary"]["unread_reply_count"],
        shown["channel_summary"]["unread_reply_count"],
        "showing infrastructure changed the unread sum: {hidden} {shown}"
    );
    assert_eq!(
        hidden["channel_summary"]["unread_exact"], shown["channel_summary"]["unread_exact"],
        "a shown system thread made the summary inexact: {shown}"
    );
    let hidden_count = hidden["channel_summary"]["thread_count"]
        .as_u64()
        .unwrap_or_else(|| panic!("no thread count: {hidden}"));
    let shown_count = shown["channel_summary"]["thread_count"]
        .as_u64()
        .unwrap_or_else(|| panic!("no thread count: {shown}"));
    assert!(
        shown_count > hidden_count,
        "row counts follow the rows: {hidden_count} {shown_count}"
    );

    // A deep link isn't a way in, and the notice names the toggle.
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(texts(&detail).is_empty(), "{detail}");
    assert!(
        detail["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Show system messages")),
        "{detail}"
    );
    assert_eq!(detail["has_more"], false, "{detail}");
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50&include_system=true"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&detail)
            .iter()
            .any(|t| t.contains("definition answer")),
        "{detail}"
    );

    // Around a hidden target answers unheld in full.
    let around = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=main&around={weekly_root}"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(around["around"]["held"], false, "{around}");
    assert!(texts(&around).is_empty(), "{around}");
    let around = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=main&around={weekly_root}&include_system=true"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(around["around"]["held"], true, "{around}");
    assert!(texts(&around).iter().any(|t| t == &title), "{around}");

    // `/messages` and `/page` classed nothing before this.
    for route in ["/messages?limit=50", "/page?limit=50"] {
        let hidden = ok(&state, &path(SLACK_CH, route), WRITE_TOKEN).await;
        assert!(
            !texts(&hidden).iter().any(|t| t.contains("glossary")),
            "{route} leaked: {hidden}"
        );
        let shown = ok(
            &state,
            &path(SLACK_CH, &format!("{route}&include_system=true")),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            texts(&shown).iter().any(|t| t.contains("glossary")),
            "{route} didn't show: {shown}"
        );
        if route.starts_with("/page") {
            assert_eq!(
                hidden["returned"].as_u64().expect("returned"),
                texts(&hidden).len() as u64,
                "returned is recomputed after the retain: {hidden}"
            );
        }
    }

    // A full window holding both weekly roots isn't the whole channel just
    // because hiding them made it shorter than its limit.
    let full = ok(&state, &path(SLACK_CH, "/messages?limit=5"), WRITE_TOKEN).await;
    assert_eq!(full["complete"], false, "{full}");
    assert!(texts(&full).len() < 5, "{full}");

    // Layout: the unanswered root leaves the rows and the total together.
    let hidden = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    let shown = ok(
        &state,
        &channel_layout_path("?view=main&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert!(!layout_ids(&hidden).contains(&unanswered), "{hidden}");
    assert!(!layout_ids(&hidden).contains(&weekly_root), "{hidden}");
    assert!(layout_ids(&shown).contains(&unanswered), "{shown}");
    assert_eq!(
        shown["total"].as_u64().expect("total") - hidden["total"].as_u64().expect("total"),
        2,
        "both weekly roots, counted once each: {hidden} {shown}"
    );
    let (status, _) = call(
        &state,
        &channel_layout_path(&format!("?view=main&before={unanswered}")),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a hidden root isn't a position"
    );
    let layout = ok(&state, &layout_path(&weekly, ""), READ_TOKEN).await;
    assert_eq!(layout["entries"], serde_json::json!([]), "{layout}");
    assert!(layout["total"].is_null(), "{layout}");
    let layout = ok(
        &state,
        &layout_path(&weekly, "?include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        layout["entries"].as_array().expect("entries").len(),
        2,
        "{layout}"
    );

    // Pins. The owner pinned the weekly reply and the weekly thread; both
    // records stand, and neither shows until system does.
    let channel = ChannelId(SLACK_CH.to_owned());
    state
        .store
        .pin(
            &channel,
            &vibe_talk::store::PinSnapshot {
                message_id: MessageId(slack_fake::ts(720, 0)),
                author: "vibe-talk".to_owned(),
                author_id: vibe_talk::model::UserId("UVIBETALK".to_owned()),
                author_is_bot: true,
                content: "definition answer".to_owned(),
                truncated: false,
                timestamp: "2026-12-21T12:00:00Z".to_owned(),
                thread_id: Some(weekly.clone()),
                thread_root: false,
            },
        )
        .await
        .expect("the pin is stored");
    state
        .store
        .set_thread_pin(&channel, &weekly, true)
        .await
        .expect("the thread pin is stored");
    // A root pin whose snapshot is the exact title derives too, though no
    // store row names its thread.
    state
        .store
        .pin(
            &channel,
            &vibe_talk::store::PinSnapshot {
                message_id: MessageId("ghost-root".to_owned()),
                author: "vibe-talk".to_owned(),
                author_id: vibe_talk::model::UserId("UVIBETALK".to_owned()),
                author_is_bot: true,
                content: vibe_talk::system_threads::glossary_definition_title("2027-01-04"),
                truncated: false,
                timestamp: "2027-01-04T12:00:00Z".to_owned(),
                thread_id: Some("ghost-weekly".to_owned()),
                thread_root: true,
            },
        )
        .await
        .expect("the pin is stored");
    // An ordinary pin beside them, so a stamp below means the class and
    // not merely the route.
    state
        .store
        .pin(
            &channel,
            &vibe_talk::store::PinSnapshot {
                message_id: system_id(1260),
                author: "Ada".to_owned(),
                author_id: vibe_talk::model::UserId("UADA00001".to_owned()),
                author_is_bot: false,
                content: "ordinary reply".to_owned(),
                truncated: false,
                timestamp: "2026-12-22T12:00:00Z".to_owned(),
                thread_id: Some(slack_fake::ts(1200, 0)),
                thread_root: false,
            },
        )
        .await
        .expect("the ordinary pin is stored");
    let pins = ok(&state, &path(SLACK_CH, "/pins"), WRITE_TOKEN).await;
    assert_eq!(pins["pins"].as_array().expect("pins").len(), 1, "{pins}");
    assert!(
        pins["pins"][0].get("system").is_none(),
        "the ordinary pin took a stamp: {pins}"
    );
    let shown_pins = ok(
        &state,
        &path(SLACK_CH, "/pins?include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        shown_pins["pins"].as_array().expect("pins").len(),
        3,
        "{shown_pins}"
    );
    // Shown pins carry the stamp, or the page would have to guess from
    // whatever else it happens to hold. The reply resolves through its
    // recorded thread; the ghost root has no row and derives from its
    // exact title, so the pair covers both roads to the same stamp.
    let pin_of = |body: &Value, id: &str| {
        body["pins"]
            .as_array()
            .expect("pins")
            .iter()
            .find(|pin| pin["message_id"] == id)
            .unwrap_or_else(|| panic!("no pin {id}: {body}"))
            .clone()
    };
    let stamp = serde_json::json!({"kind": "glossary_definitions", "source": "title"});
    assert_eq!(
        pin_of(&shown_pins, &slack_fake::ts(720, 0))["system"],
        stamp,
        "{shown_pins}"
    );
    assert_eq!(
        pin_of(&shown_pins, "ghost-root")["system"],
        stamp,
        "{shown_pins}"
    );
    assert!(
        pin_of(&shown_pins, system_id(1260).0.as_str())
            .get("system")
            .is_none(),
        "{shown_pins}"
    );
    assert_eq!(
        pins["revision"], shown_pins["revision"],
        "filtering moved the revision"
    );
    let pinned = ok(
        &state,
        &path(SLACK_CH, "/pinned-threads?limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(pinned["total"], 0, "total stays honest: {pinned}");
    let shown_pinned = ok(
        &state,
        &path(SLACK_CH, "/pinned-threads?limit=50&include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(shown_pinned["total"], 1, "{shown_pinned}");
    // The records themselves take no flag.
    let records = ok(&state, &path(SLACK_CH, "/thread-pins"), WRITE_TOKEN).await;
    assert_eq!(
        records["records"].as_array().expect("records").len(),
        1,
        "{records}"
    );
    // The write answers with the same stamp, last so the new pin can't
    // disturb a count above. An explicit pin still stands — it's marked,
    // not cleared.
    let (status, answer) = put(
        &state,
        &path(SLACK_CH, &format!("/pins/{}", system_id(660).0)),
        &serde_json::json!({
            "author": "vibe-talk",
            "author_id": "UVIBETALK",
            "author_is_bot": true,
            "content": "definition request",
            "timestamp": "2026-12-21T11:00:00Z",
            "thread_id": weekly,
            "thread_root": false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["pinned"], true, "{answer}");
    assert_eq!(answer["changed"], true, "{answer}");
    assert_eq!(answer["pin"]["system"], stamp, "{answer}");
}

#[tokio::test]
async fn an_owner_reply_surfaces_the_weekly_thread_for_good() {
    // `#3453`: the fake's replies stand from UREPLIER1, so naming that account
    // the owner puts the owner's reply in the weekly thread. Surfaced means
    // ordinary — no stamp, an unread count, a settled instant — while the
    // unanswered week beside it stays hidden.
    let (state, _fake, _dir) =
        slack_system_deployment_with("system-surfaced", "\n[owner]\nuser_ids = [\"UREPLIER1\"]\n")
            .await;
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let body = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let root = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["content"] == title.as_str())
        .unwrap_or_else(|| panic!("the surfaced thread didn't show with the flag off: {body}"))
        .clone();
    assert!(root["thread"].get("system").is_none(), "{root}");
    assert!(
        root["thread"]["unread_count"].is_u64(),
        "ordinary again: {root}"
    );
    assert!(
        !texts(&body).iter().any(|t| t.contains("2026-12-28")),
        "the unanswered week is still infrastructure: {body}"
    );
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!(
                "/timeline?view=thread&thread_id={}&limit=50",
                slack_fake::ts(600, 0)
            ),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&detail)
            .iter()
            .any(|t| t.contains("definition answer")),
        "{detail}"
    );
}

/// Read one transcript window: a cold copy answers the root alone at
/// once while its thread read runs behind (`#2848`); the landed answer
/// is the window itself.
async fn day_window(state: &AppState, uri: &str, root: &str, limit: u16) -> Value {
    let body = ok(state, uri, WRITE_TOKEN).await;
    if body["refresh_failed"].is_string() {
        landed(
            state,
            &RefreshKey::timeline(
                ChannelId(SLACK_CH.to_owned()),
                TimelineView::Thread,
                Some(root),
                limit,
            ),
            None,
        )
        .await;
        return ok(state, uri, WRITE_TOKEN).await;
    }
    body
}

#[tokio::test]
async fn a_transcript_day_reads_newest_first_a_window_at_a_time() {
    // `#1886` part B: without `before` the day route answers its newest
    // window, never the whole day; the cursor it hands back steps one
    // window older, to the day's start. (Thread A holds a root and two
    // entries; a window of two shows the pair at a time.)
    let (state, _fake, _clock, _dir) = slack_transcript_deployment("transcript-windows").await;
    let root_a = slack_fake::ts(600, 0);
    let day = |query: &str| format!("/api/v1/transcripts/{SLACK_CH}/{root_a}?{query}");
    let newest = day_window(&state, &day("limit=2"), &root_a, 2).await;
    settled(&state).await;
    assert_eq!(
        texts(&newest),
        ["thinking about the cache", "still thinking"],
        "the newest window is not the day's newest chunks: {newest}"
    );
    assert_eq!(newest["has_more"], true, "{newest}");
    let cursor = newest["next_before"]
        .as_str()
        .expect("a way back")
        .to_owned();
    // `#2850 older-step-no-wait`: the step answers pending at once; the
    // walk's event lands it, and the re-read reaches the root.
    let mut ended = state.live.subscribe_older();
    let older = ok(
        &state,
        &day(&format!("limit=2&before={}", url_encode(&cursor))),
        WRITE_TOKEN,
    )
    .await;
    let older = if older["older_pending"] == true {
        let event = older_event_for(&mut ended, &cursor).await;
        assert!(event.ok, "{event:?}");
        ok(
            &state,
            &day(&format!("limit=2&before={}", url_encode(&cursor))),
            WRITE_TOKEN,
        )
        .await
    } else {
        older
    };
    settled(&state).await;
    assert_eq!(
        texts(&older),
        ["liaison main session trace, 2026-11-18 ET"],
        "the step back did not reach the day's root: {older}"
    );
    assert_eq!(older["has_more"], false, "{older}");
    // The default window is bounded too: the whole 3-chunk day fits it,
    // and a refused cursor shape is a 400, not a silent newest page.
    let whole = ok(&state, &day(""), WRITE_TOKEN).await;
    assert_eq!(texts(&whole).len(), 3, "{whole}");
    let (status, _body) = call(&state, &day("before="), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_transcript_older_step_answers_at_once_while_its_provider_read_is_held() {
    // `#1886` addendum-1 (owner thread 214): a step back whose provider
    // read is held answers at once from the server's copy - an empty
    // page that says there is more, at the same cursor - while the read
    // runs on behind it; once released, the same step takes the chunk
    // the provider brought. If the route waited on the provider, this
    // test would hang on the held reply instead of reaching its asserts.
    let (state, fake, _clock, _dir) = slack_transcript_deployment("transcript-older-race").await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    let root_a = slack_fake::ts(600, 0);
    let day = |query: &str| format!("/api/v1/transcripts/{SLACK_CH}/{root_a}?{query}");
    let newest = day_window(&state, &day("limit=2"), &root_a, 2).await;
    settled(&state).await;
    let cursor = newest["next_before"]
        .as_str()
        .expect("a way back")
        .to_owned();
    let hold = slack_fake::Hold::new(&root_a);
    fake.with(|fake_state| fake_state.hold_replies = Some(hold.clone()));
    let stepped = ok(
        &state,
        &day(&format!("limit=2&before={}", url_encode(&cursor))),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&stepped).is_empty(),
        "the held step answered with chunks it could not have read: {stepped}"
    );
    assert_eq!(stepped["has_more"], true, "{stepped}");
    assert_eq!(stepped["next_before"], cursor, "{stepped}");
    assert!(
        stepped["refresh_failed"].is_string(),
        "the fallback is not marked as the server's copy: {stepped}"
    );
    hold.release.notify_one();
    let mut landed = Vec::new();
    for _ in 0..60 {
        settled(&state).await;
        let again = ok(
            &state,
            &day(&format!("limit=2&before={}", url_encode(&cursor))),
            WRITE_TOKEN,
        )
        .await;
        landed = texts(&again);
        if !landed.is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        landed,
        ["liaison main session trace, 2026-11-18 ET"],
        "the background read never filled the step"
    );
}

#[tokio::test]
async fn a_transcript_day_interleaves_the_sent_messages_v2_names() {
    // `#1886` part C: the day's second entry is v2 and names "message 1"
    // as sent before it. Once a Main read has filled the cache with
    // that message, the day answer stands it in the timeline where it
    // happened - ahead of the trace root, by its own instant - marked
    // vestigial; the reference nothing can resolve is simply absent,
    // and a v1 entry (the first) contributes nothing.
    let (state, _fake, _clock, _dir) = slack_transcript_deployment("transcript-sent").await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    let root_a = slack_fake::ts(600, 0);
    let body = day_window(
        &state,
        &format!("/api/v1/transcripts/{SLACK_CH}/{root_a}?limit=50"),
        &root_a,
        50,
    )
    .await;
    settled(&state).await;
    assert_eq!(
        texts(&body),
        [
            "message 1",
            "liaison main session trace, 2026-11-18 ET",
            "thinking about the cache",
            "still thinking",
        ],
        "the sent message does not stand where it happened: {body}"
    );
    let vestigial = &body["messages"][0];
    assert_eq!(vestigial["sent_vestigial"], true, "{body}");
    assert!(
        body["messages"].as_array().expect("messages")[1..]
            .iter()
            .all(|m| m.get("sent_vestigial").is_none()),
        "a trace chunk was marked vestigial: {body}"
    );
}

/// `#3203 vibe-talk-transcript-pending-open`: drive `uri` while the fake
/// holds its replies read, and require the answer before release.
async fn transcript_while_held(
    state: &AppState,
    uri: &str,
    hold: &slack_fake::Hold,
) -> (StatusCode, Value) {
    let state = state.clone();
    let uri = uri.to_owned();
    let task = tokio::spawn(async move { call(&state, &uri, WRITE_TOKEN).await });
    tokio::time::timeout(WAIT, hold.arrived.notified())
        .await
        .expect("the provider read began");
    tokio::time::timeout(WAIT, task)
        .await
        .expect("the transcript answered before upstream was released")
        .expect("the transcript task ran")
}

#[tokio::test]
async fn a_cold_unclassified_transcript_is_pending_at_once_then_reads_its_chunks() {
    // `#3203`: a 60s fallback, so the old landed poll could not pass this
    // slowly inside the 20s backstop. The cold answer is pending with
    // nothing carried; the read behind it lands the real day.
    let (state, fake, _clock, _dir) = slack_transcript_deployment_with(
        "transcript-pending",
        "\n[message_cache]\ntimeline_fallback_ms = 60000\n",
    )
    .await;
    let root_a = slack_fake::ts(600, 0);
    let uri = format!("/api/v1/transcripts/{SLACK_CH}/{root_a}?limit=50");
    let hold = slack_fake::Hold::new(&root_a);
    fake.with(|fixture| fixture.hold_replies = Some(hold.clone()));
    let (status, body) = transcript_while_held(&state, &uri, &hold).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["classification_pending"], true, "{body}");
    assert_eq!(body["messages"], serde_json::json!([]), "{body}");
    assert_eq!(body["threads"], serde_json::json!([]), "{body}");
    assert!(body["thread"].is_null(), "{body}");
    assert!(body["next_before"].is_null(), "{body}");
    assert!(body.get("next_after").is_none(), "{body}");
    assert_eq!(body["has_more"], false, "{body}");
    assert_eq!(body["returned"], 0, "{body}");
    assert!(body["refresh_failed"].is_string(), "dated: {body}");
    hold.release.notify_one();
    landed(
        &state,
        &RefreshKey::timeline(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(&root_a),
            50,
        ),
        None,
    )
    .await;
    let body = ok(&state, &uri, WRITE_TOKEN).await;
    assert!(body.get("classification_pending").is_none(), "{body}");
    assert_eq!(texts(&body).len(), 3, "{body}");
}

#[tokio::test]
async fn an_ordinary_thread_is_404_once_its_page_lands_and_a_before_step_is_404_at_once() {
    // `#3203`: pending is not a verdict. A provider page with no class
    // is the real 404, and an unclassified `before=` step never waits
    // for a landed key its walk does not keep.
    let (state, fake, _clock, _dir) = slack_transcript_deployment_with(
        "transcript-ordinary",
        "\n[message_cache]\ntimeline_fallback_ms = 60000\n",
    )
    .await;
    let ordinary = slack_fake::ts(1200, 0);
    let uri = format!("/api/v1/transcripts/{SLACK_CH}/{ordinary}?limit=50");
    let (status, body) = call(&state, &uri, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["classification_pending"], true, "{body}");
    landed(
        &state,
        &RefreshKey::timeline(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(&ordinary),
            50,
        ),
        None,
    )
    .await;
    let (status, body) = call(&state, &uri, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // A provider cursor for the same ordinary thread, then its step held.
    let page = in_band(
        &state,
        SLACK_CH,
        vibe_talk::threads::TimelineRequest {
            thread_id: Some(ordinary.clone()),
            ..ask(TimelineView::Thread, 2)
        },
    )
    .await;
    settled(&state).await;
    let cursor = page["next_before"].as_str().expect("a way back").to_owned();
    let hold = slack_fake::Hold::new(&ordinary);
    fake.with(|fixture| fixture.hold_replies = Some(hold.clone()));
    let (status, body) = transcript_while_held(
        &state,
        &format!(
            "/api/v1/transcripts/{SLACK_CH}/{ordinary}?limit=2&before={}",
            url_encode(&cursor)
        ),
        &hold,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    hold.release.notify_one();
    settled(&state).await;
}

#[tokio::test]
async fn dated_held_unclassified_rows_are_pending_with_the_rows_cleared() {
    // `#3203`, the leak case: the copy holds an ordinary thread and
    // answers it dated. The transcript route may say classification is
    // pending; it may not carry one ordinary row, summary or cursor.
    let (state, _fake, clock, _dir) = slack_transcript_deployment("transcript-dated-leak").await;
    let ordinary = slack_fake::ts(1200, 0);
    let held = in_band(
        &state,
        SLACK_CH,
        vibe_talk::threads::TimelineRequest {
            thread_id: Some(ordinary.clone()),
            ..ask(TimelineView::Thread, 50)
        },
    )
    .await;
    assert_eq!(texts(&held).len(), 3, "{held}");
    settled(&state).await;
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));
    clock.advance(2 * HOUR);
    let (status, body) = call(
        &state,
        &format!("/api/v1/transcripts/{SLACK_CH}/{ordinary}?limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["classification_pending"], true, "{body}");
    assert_eq!(body["messages"], serde_json::json!([]), "{body}");
    assert_eq!(body["threads"], serde_json::json!([]), "{body}");
    assert!(body["thread"].is_null(), "{body}");
    assert!(body["next_before"].is_null(), "{body}");
    assert!(body.get("next_after").is_none(), "{body}");
    assert_eq!(body["has_more"], false, "{body}");
    assert_eq!(body["returned"], 0, "{body}");
    assert!(body["refresh_failed"].is_string(), "dated: {body}");
    assert!(
        !body.to_string().contains("ordinary private"),
        "an ordinary row leaked: {body}"
    );
    settled(&state).await;
}

/// A step back of All in [`SLACK_CH`] from `cursor`, as the page asks for it when the reader
/// scrolls to the top of what is loaded.
fn older_step_path(cursor: &str) -> String {
    path(
        SLACK_CH,
        &format!(
            "/timeline?view=flat&limit=2&reason=older&before={}",
            url_encode(cursor)
        ),
    )
}

/// A Slack deployment whose copy held the whole history and then had an offer dropped, the
/// state of the owner's busiest channel on 2026-11-25: every claim it holds is listed before
/// the drop, so no step back is the copy's until something lists the stretch again. Hands back
/// the served newest page's backward cursor.
async fn dropped_after_full_history(
    tag: &str,
) -> (
    AppState,
    slack_fake::Fake,
    Arc<ManualClock>,
    TempDir,
    String,
) {
    let (state, fake, clock, dir) = slack_threads_deployment_with(tag, false, FULL_HISTORY).await;
    settle_band(&state, &clock).await;
    let newest = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=2&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&newest), ["message 4", "message 5"], "{newest}");
    let cursor = served_cursor(&newest);
    // The poll is answered from the copy and reads Slack behind it. On a loaded host that read
    // could still be on its way when the caller sets its hold, and would take it from the walk.
    behind_reads_ended(&state).await;
    clock.advance(SECOND);
    state
        .message_cache
        .cache()
        .expect("a cache")
        .mark_suspect_reason(&ChanKey::new(SLACK, SLACK_CH), "fill_writes_no_rows");
    settled(&state).await;
    clock.advance(SECOND);
    (state, fake, clock, dir, cursor)
}

/// The `consumer="older_walk"` lines `capture` holds: one per walk.
fn walk_lines(capture: &vibe_talk::testing::LogCapture) -> Vec<String> {
    capture
        .text()
        .lines()
        .filter(|line| line.contains("consumer=\"older_walk\""))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn older_steps_after_a_drop_start_one_walk_and_the_step_is_then_served_from_the_copy() {
    // `#2264 vibe-talk-all-view-older-load-stuck`. The owner scrolled up in All and saw "Loading
    // older" for good: after a dropped offer no claim of the copy stood, every step started its
    // own Slack walk from the newest page, none finished inside the step's wait, their answers
    // were dropped, and nothing they read was a listing the copy could prove a step with —
    // sixteen steps, sixteen walks, no rows. Now the first step begins the view's one walk,
    // which re-lists Main below the page; every repeat while it runs is answered at once,
    // pending, and begins nothing; the walk says on the stream that it ended; and the same step
    // is then answered from the copy. Slack's history read is held at the fake, so the walk is
    // in flight for as long as the test needs it, with no clock.
    let (state, fake, _clock, _dir, cursor) = dropped_after_full_history("older-one-walk").await;
    let hold = slack_fake::Hold::new(SLACK_CH);
    fake.with(|fixture| fixture.hold_history = Some(hold.clone()));
    let mut ended = state.live.subscribe_older();
    let history = fake.calls("conversations.history");
    let replies = fake.calls("conversations.replies");
    let capture = vibe_talk::testing::LogCapture::start();

    let first = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert!(texts(&first).is_empty(), "{first}");
    assert_eq!(first["older_pending"], true, "{first}");
    assert_eq!(first["has_more"], true, "{first}");
    assert_eq!(first["next_before"], cursor.as_str(), "{first}");
    tokio::time::timeout(WAIT, hold.arrived.notified())
        .await
        .expect("the walk's read reached Slack");

    // The page's own loop, and the reader's scrolling: every repeat is pending at once.
    for repeat in 0..4 {
        let again = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
        assert_eq!(again["older_pending"], true, "repeat {repeat}: {again}");
        assert!(texts(&again).is_empty(), "repeat {repeat}: {again}");
    }
    assert_eq!(
        fake.calls("conversations.history"),
        history + 1,
        "five steps began more than one Slack read"
    );
    assert_eq!(
        fake.calls("conversations.replies"),
        replies,
        "a replies read"
    );

    hold.release.notify_one();
    let event = older_event_for(&mut ended, &cursor).await;
    assert_eq!(event.channel_id.as_str(), SLACK_CH);
    assert_eq!(event.view, TimelineView::Flat);
    assert_eq!(event.before, cursor);
    assert!(event.ok, "{event:?}");

    let step = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert_eq!(
        texts(&step),
        ["message 2", "message 3", "only reply"],
        "the step after the walk: {step}"
    );
    assert!(step.get("older_pending").is_none(), "{step}");
    let mut words = served_from(&capture, SLACK_CH);
    assert_eq!(words.pop().as_deref(), Some("cache-older"), "{words:?}");
    // `#2850 older-step-no-wait`: the first step answers pending at
    // once like every repeat — no step waits out its walk.
    assert_eq!(
        words,
        [
            "cache-older-pending",
            "cache-older-pending",
            "cache-older-pending",
            "cache-older-pending",
            "cache-older-pending"
        ]
    );
    // One Main read (no thread, no replies), one log line saying what the walk did.
    assert_eq!(fake.calls("conversations.history"), history + 1);
    assert_eq!(fake.calls("conversations.replies"), replies);
    let read = fake
        .requests("conversations.history")
        .pop()
        .expect("the walk's read");
    assert!(
        !read.contains_key("latest"),
        "the re-list starts at the newest page: {read:?}"
    );
    let lines = walk_lines(&capture);
    assert_eq!(lines.len(), 1, "{lines:?}");
    for word in [
        format!("channel={SLACK_CH}"),
        "view=Flat".to_owned(),
        "walk=\"relist\"".to_owned(),
        "pages=1".to_owned(),
        "rows=6".to_owned(),
        "outcome=\"relisted\"".to_owned(),
        "answered=\"event\"".to_owned(),
        "ms=".to_owned(),
    ] {
        assert!(lines[0].contains(&word), "{word} not in {}", lines[0]);
    }
    for text in ["message 2", "only reply"] {
        assert!(
            !lines[0].contains(text),
            "a walk line carried text: {}",
            lines[0]
        );
    }
}

/// `#2850 older-step-no-wait`: on a healthy provider the first step
/// answers Pending (never the provider page in-band), the walk's end
/// publishes exactly one event for the step's own cursor, and one
/// re-read takes the rows — one upstream walk total. On main the first
/// answer carried the provider's rows.
#[tokio::test]
async fn a_healthy_step_back_answers_pending_then_lands_by_event() {
    let (state, fake, _clock, _dir, cursor) = dropped_after_full_history("older-healthy").await;
    let mut ended = state.live.subscribe_older();
    let history = fake.calls("conversations.history");

    let first = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert!(texts(&first).is_empty(), "pending first: {first}");
    assert_eq!(first["older_pending"], true, "{first}");
    assert_eq!(first["next_before"], cursor.as_str(), "{first}");

    let event = older_event_for(&mut ended, &cursor).await;
    assert_eq!(event.before, cursor, "the originating cursor's event");
    assert!(event.ok, "{event:?}");
    // Exactly one event for the step's cursor: the plain-id alias
    // (`#2851`) is a different stepper's form, never a second event
    // for this cursor.
    while let Ok(extra) = ended.try_recv() {
        assert_ne!(extra.before, cursor, "a second event for the step");
    }

    let step = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert_eq!(
        texts(&step),
        ["message 2", "message 3", "only reply"],
        "the re-read takes the landed rows: {step}"
    );
    assert!(step.get("older_pending").is_none(), "{step}");
    assert_eq!(
        fake.calls("conversations.history"),
        history + 1,
        "exactly one upstream walk"
    );

    // Jump: a second step from the landed page's cursor answers
    // Pending first again, then lands by its own event and re-read.
    let cursor2 = step["next_before"]
        .as_str()
        .expect("a way further back")
        .to_owned();
    let first2 = ok(&state, &older_step_path(&cursor2), WRITE_TOKEN).await;
    if first2["older_pending"] != true {
        // Proven by the first walk's re-list: dated rows from the copy,
        // and no second walk was begun for them.
        assert!(!texts(&first2).is_empty(), "proven rows: {first2}");
        let why = first2["refresh_failed"]
            .as_str()
            .expect("answered from the copy, dated");
        assert!(why.contains("Answered from this server's copy"), "{first2}");
        assert_eq!(
            fake.calls("conversations.history"),
            history + 1,
            "no second walk for proven rows"
        );
        return;
    }
    if first2["older_pending"] == true {
        let event2 = older_event_for(&mut ended, &cursor2).await;
        assert_eq!(event2.before, cursor2);
        let step2 = ok(&state, &older_step_path(&cursor2), WRITE_TOKEN).await;
        assert!(!texts(&step2).is_empty(), "the jump lands rows: {step2}");
        assert_eq!(
            fake.calls("conversations.history"),
            history + 2,
            "one walk per jump step"
        );
    }
}

#[tokio::test]
async fn a_failed_older_walk_says_so_on_the_stream_and_backs_the_view_off() {
    // `#2264`: a walk that fails ends with an `older` event that says so (the page offers its
    // retry), and backs the view off: a step meanwhile is answered at once, not pending, and
    // begins no Slack read; once the back-off is over a step begins the next walk.
    let (state, fake, _clock, _dir, cursor) = dropped_after_full_history("older-failed").await;
    let hold = slack_fake::Hold::new(SLACK_CH);
    fake.with(|fixture| {
        fixture.hold_history = Some(hold.clone());
        fixture
            .fail
            .insert("conversations.history".to_owned(), "fatal_error".to_owned());
    });
    let mut ended = state.live.subscribe_older();
    let first = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert_eq!(first["older_pending"], true, "{first}");
    tokio::time::timeout(WAIT, hold.arrived.notified())
        .await
        .expect("the walk's read reached Slack");
    hold.release.notify_one();
    let event = older_event_for(&mut ended, &cursor).await;
    assert!(!event.ok, "{event:?}");
    let history = fake.calls("conversations.history");
    let backed_off = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    assert!(texts(&backed_off).is_empty(), "{backed_off}");
    assert!(
        backed_off.get("older_pending").is_none(),
        "nothing is coming, so the step is not pending: {backed_off}"
    );
    assert_eq!(backed_off["next_before"], cursor.as_str(), "{backed_off}");
    assert_eq!(
        fake.calls("conversations.history"),
        history,
        "a read while backed off"
    );

    fake.with(|fixture| fixture.fail.clear());
    state
        .older_walks
        .age(vibe_talk::cache_first::OLDER_BACKOFF_MAX);
    let step = ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await;
    let step = if step["older_pending"] == true {
        // The walk outlasted the step's wait: it ends on the stream, and the step is the copy's.
        let event = older_event_for(&mut ended, &cursor).await;
        assert!(event.ok, "{event:?}");
        ok(&state, &older_step_path(&cursor), WRITE_TOKEN).await
    } else {
        step
    };
    assert_eq!(
        texts(&step),
        ["message 2", "message 3", "only reply"],
        "{step}"
    );
}

#[tokio::test]
async fn a_step_that_waits_on_the_read_behind_a_partial_answer_is_told_when_it_ends() {
    // `#2264`: the read begun behind a partial answer from the copy holds the view's claim too.
    // A step that finds it held is answered pending, and must still hear the stream's `older`
    // event when that read ends, or the page would wait for good; then the step begins the
    // view's own walk and gets its rows.
    let d = deployment("older-waits-behind").await;
    d.fill_newest(8).await;
    d.clock.advance(2 * HOUR);
    let body = d.served_reload(3).await;
    let proven = d.step_back(3, &served_cursor(&body)).await;
    // The proven step's own read behind it (its claims are two hours old) ends first.
    stepped_behind(&d.state, READ_CHANNEL, TimelineView::Main).await;
    let older = |cursor: &str| {
        path(
            READ_CHANNEL,
            &format!(
                "/timeline?view=main&limit=3&reason=older&before={}",
                url_encode(cursor)
            ),
        )
    };
    let mut ended = d.state.live.subscribe_older();
    let held = d.chat.hold_next_timeline();
    let partial = ok(&d.state, &older(&served_cursor(&proven)), WRITE_TOKEN).await;
    assert_eq!(texts(&partial), ["message 4", "message 5"], "{partial}");
    tokio::time::timeout(WAIT, held.entered)
        .await
        .expect("the read behind the partial answer was begun")
        .expect("the read behind the partial answer reached the provider");
    let cursor = served_cursor(&partial);
    let waiting = ok(&d.state, &older(&cursor), WRITE_TOKEN).await;
    assert_eq!(waiting["older_pending"], true, "{waiting}");
    held.release.send(()).expect("the read behind is waiting");
    let event = older_event_for(&mut ended, &cursor).await;
    assert_eq!(event.before, cursor);
    assert!(event.ok, "{event:?}");
    let step = ok(&d.state, &older(&cursor), WRITE_TOKEN).await;
    // `#2850`: that step begins the view's own walk and answers pending;
    // its event lands the provider's page, and the re-read takes it.
    let step = if step["older_pending"] == true {
        let event = older_event_for(&mut ended, &cursor).await;
        assert_eq!(event.before, cursor);
        assert!(event.ok, "{event:?}");
        ok(&d.state, &older(&cursor), WRITE_TOKEN).await
    } else {
        step
    };
    // The provider's own step, from just below the page: its rows end with message 3.
    assert_eq!(
        texts(&step).last().map(String::as_str),
        Some("message 3"),
        "{step}"
    );
}

/// `#2264`: a Slack channel of 240 messages a minute apart (every tenth from the sixth a thread of
/// two replies), live-polled, whose copy holds its newest Main and All pages, listed and then put
/// in doubt by a dropped offer, serving on: the owner's All after a drop, at a size whose walk back
/// needs several re-lists.
async fn long_history_after_a_drop(
    tag: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let total = 240;
    let mut history: Vec<Value> = (0..total)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("history message {n}"),
            )
        })
        .collect();
    for n in (5..total).step_by(10) {
        let index = usize::try_from(n).expect("index");
        slack_fake::thread(
            &mut fixture,
            SLACK_CH,
            &mut history[index],
            &[
                (slack_fake::ts(n * 60 + 10, 0), format!("reply a to {n}")),
                (slack_fake::ts(n * 60 + 20, 0), format!("reply b to {n}")),
            ],
        );
    }
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 100).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(total * 60 + 3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"
live_poll_seconds = 30

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
{FULL_HISTORY}"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=100"),
        WRITE_TOKEN,
    )
    .await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    clock.advance(11 * MINUTE);
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=100"),
        WRITE_TOKEN,
    )
    .await;
    settled(&state).await;
    clock.advance(SECOND);
    state
        .message_cache
        .cache()
        .expect("a cache")
        .mark_suspect_reason(&ChanKey::new(SLACK, SLACK_CH), "fill_writes_no_rows");
    settled(&state).await;
    clock.advance(SECOND);
    (state, fake, clock, dir)
}

/// `#2855 full-history-walk`, steps 1+5: a 250-message channel (threads on six roots)
/// under full history, driven step by step on a manual clock. Counts and order only:
/// frontier fields, fake call counts, log line counts, manual-time spacing. Tokio time
/// is paused so the provider budget's windows slide with the manual clock; the longest allowed
/// request timeout keeps idle auto-advance from firing it mid-response.
async fn full_walk_deployment(
    tag: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let total = 250;
    let mut history: Vec<Value> = (0..total)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("history message {n}"),
            )
        })
        .collect();
    for n in [10_i64, 60, 110, 160, 210, 240] {
        let index = usize::try_from(n).expect("index");
        slack_fake::thread(
            &mut fixture,
            SLACK_CH,
            &mut history[index],
            &[
                (slack_fake::ts(n * 60 + 10, 0), format!("reply a to {n}")),
                (slack_fake::ts(n * 60 + 20, 0), format!("reply b to {n}")),
            ],
        );
    }
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 100).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(total * 60 + 3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"
request_timeout_seconds = 120

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
{FULL_HISTORY}rewalk_hot_minutes = 1440
rewalk_recent_hours = 168
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=100"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    (state, fake, clock, dir)
}

struct DriveRecord {
    failed_starts: Vec<i64>,
    cycle_transitions: usize,
    held_calls_moved: bool,
    steps: usize,
}

/// Drive the walk until `done` accepts the frontier (manual time passed beside it), at
/// most 2000 steps, advancing manual and tokio time by the outcome.
async fn drive_full_walk(
    state: &AppState,
    clock: &ManualClock,
    fake: &slack_fake::Fake,
    backfill: &mut Backfill,
    done: impl Fn(&vibe_talk::cache::Frontier, i64) -> bool,
) -> (DriveRecord, vibe_talk::cache::Frontier) {
    let cache = state.message_cache.cache().expect("a cache");
    let chan = ChanKey::new(SLACK, SLACK_CH);
    let mut record = DriveRecord {
        failed_starts: Vec::new(),
        cycle_transitions: 0,
        held_calls_moved: false,
        steps: 0,
    };
    let mut cycle_started: Option<i64> = None;
    loop {
        record.steps += 1;
        assert!(record.steps <= 2000, "the walk never finished");
        let started = clock.now();
        let history_calls = fake.calls("conversations.history");
        let reply_calls = fake.calls("conversations.replies");
        let outcome = backfill.step(state, 50, Duration::ZERO).await;
        assert!(cache.quiesce_blocking(WAIT), "the writer quiesced");
        let advance_ms = match outcome {
            BackfillStep::Read => 11 * SECOND,
            BackfillStep::Failed => {
                record.failed_starts.push(started);
                61 * SECOND
            }
            BackfillStep::Waiting | BackfillStep::Idle => 61 * SECOND,
            BackfillStep::Held => {
                if fake.calls("conversations.history") != history_calls
                    || fake.calls("conversations.replies") != reply_calls
                {
                    record.held_calls_moved = true;
                }
                301 * SECOND
            }
            BackfillStep::Busy => 3 * SECOND,
            BackfillStep::Unchecked | BackfillStep::Off => {
                panic!("the walk cannot run: {outcome:?}")
            }
        };
        clock.advance(advance_ms);
        tokio::time::advance(Duration::from_millis(advance_ms.unsigned_abs())).await;
        let Some(frontier) = cache.frontier(&chan).served().expect("served") else {
            continue;
        };
        match cycle_started {
            None => cycle_started = Some(frontier.cycle_started_ms),
            Some(seen) if seen != frontier.cycle_started_ms => {
                record.cycle_transitions += 1;
                cycle_started = Some(frontier.cycle_started_ms);
            }
            Some(_) => {}
        }
        if done(&frontier, clock.now()) {
            return (record, frontier);
        }
    }
}

fn walk_complete(frontier: &vibe_talk::cache::Frontier, _now: i64) -> bool {
    frontier.cursor.is_none() && frontier.complete_ms.is_some()
}

fn oldest_held(dir: &TempDir, now_ms: i64) -> Option<String> {
    let measured = vibe_talk::cache::stats::measure(
        &dir.path()
            .join("message-cache")
            .join("message-cache.sqlite3"),
        now_ms,
    )
    .expect("the file measures");
    measured
        .channels
        .iter()
        .find(|channel| channel.channel == SLACK_CH)
        .and_then(|channel| channel.oldest.clone())
}

#[tokio::test]
async fn full_walk_reaches_beginning_under_rate_limit_refusals() {
    // `#2855` step 1: pre-send rate-limit refusals restarted whole cycles (105 of 106
    // restarts in the live log). Transient failures now wait and never count, so the
    // walk reaches the beginning with its cycle intact.
    let (state, fake, clock, dir) = full_walk_deployment("full-walk-rate-limited").await;
    fake.with(|fixture| {
        fixture
            .rate_limit_many
            .insert("conversations.history".to_owned(), (2, 6));
        fixture
            .rate_limit_many
            .insert("conversations.replies".to_owned(), (2, 4));
    });
    tokio::time::pause();
    let capture = vibe_talk::testing::LogCapture::start();
    let history_before = fake.calls("conversations.history");
    let replies_before = fake.calls("conversations.replies");
    let mut backfill = Backfill::new();
    let (record, frontier) =
        drive_full_walk(&state, &clock, &fake, &mut backfill, walk_complete).await;
    assert_eq!(frontier.cycle_gaps, 0, "{frontier:?}");
    assert_eq!(
        oldest_held(&dir, clock.now()).as_deref(),
        Some(vibe_talk::clock::iso_from_ms(slack_ms(0)).as_str()),
        "the walk reached the channel's first message"
    );
    assert_eq!(record.cycle_transitions, 0, "no cycle restarted");
    assert_eq!(
        capture
            .text()
            .matches("starts again from the newest page")
            .count(),
        0,
        "no restart was logged"
    );
    for pair in record.failed_starts.windows(2) {
        assert!(
            pair[1] - pair[0] >= 60 * SECOND,
            "failed steps at least 60s apart in manual time: {:?}",
            record.failed_starts
        );
    }
    assert!(!record.held_calls_moved, "no calls moved across Held steps");
    let history_calls = fake.calls("conversations.history") - history_before;
    let reply_calls = fake.calls("conversations.replies") - replies_before;
    // Pinned from the run: the recent and hot walks' pages and thread reads, the full
    // walk's three pages and six thread reads, the scripted refusals (6 history, 4
    // replies), and the client's sub-requests per page. No restart re-reads any of it.
    assert_eq!(
        (history_calls, reply_calls),
        (16, 16),
        "history and replies calls for one uninterrupted walk"
    );
}

#[tokio::test]
async fn dead_continuation_restarts_once_and_completes() {
    // `#2855` step 1: only a dead continuation restarts. Two scripted non-transient
    // failures of resumed reads restart the cycle exactly once, then it completes.
    let (state, fake, clock, dir) = full_walk_deployment("full-walk-dead-continuation").await;
    tokio::time::pause();
    let capture = vibe_talk::testing::LogCapture::start();
    let mut backfill = Backfill::new();
    let (_record, _frontier) = drive_full_walk(&state, &clock, &fake, &mut backfill, |f, _| {
        f.cycle_pages >= 1 && f.cursor.is_some()
    })
    .await;
    fake.with(|fixture| {
        fixture.fail_latest.insert(
            "conversations.history".to_owned(),
            ("fatal_error".to_owned(), 2),
        );
    });
    let (record, frontier) =
        drive_full_walk(&state, &clock, &fake, &mut backfill, walk_complete).await;
    assert_eq!(
        capture
            .text()
            .matches("starts again from the newest page")
            .count(),
        1,
        "exactly one restart"
    );
    assert_eq!(
        record.cycle_transitions, 1,
        "the cycle changed exactly once"
    );
    assert_eq!(frontier.cycle_gaps, 0, "{frontier:?}");
    assert_eq!(
        oldest_held(&dir, clock.now()).as_deref(),
        Some(vibe_talk::clock::iso_from_ms(slack_ms(0)).as_str()),
        "the restarted walk reached the beginning"
    );
}

#[tokio::test]
async fn stuck_walk_reports_reason() {
    // `#2855` step 5: a walk held by rate limits for 25 hours of manual time names its
    // stall in every surface, with its cursor and progress frozen; clearing the limits
    // completes it with no reason left.
    let (state, fake, clock, dir) = full_walk_deployment("full-walk-stuck").await;
    tokio::time::pause();
    let capture = vibe_talk::testing::LogCapture::start();
    let mut backfill = Backfill::new();
    let (_record, before) = drive_full_walk(&state, &clock, &fake, &mut backfill, |f, _| {
        f.cycle_pages >= 1 && f.cursor.is_some()
    })
    .await;
    let held_from = clock.now();
    fake.with(|fixture| {
        fixture
            .rate_limit_many
            .insert("conversations.history".to_owned(), (2, usize::MAX));
        fixture
            .rate_limit_many
            .insert("conversations.replies".to_owned(), (2, usize::MAX));
    });
    let (record, frontier) = drive_full_walk(&state, &clock, &fake, &mut backfill, |_, now| {
        now >= held_from + 25 * HOUR
    })
    .await;
    assert_eq!(frontier.cursor, before.cursor, "the cursor froze");
    assert_eq!(
        frontier.last_progress_ms, before.last_progress_ms,
        "progress froze"
    );
    assert_eq!(
        frontier.cycle_started_ms, before.cycle_started_ms,
        "no restart while held"
    );
    assert_eq!(record.cycle_transitions, 0);
    assert_eq!(
        capture
            .text()
            .matches("starts again from the newest page")
            .count(),
        0,
        "no restart was logged"
    );
    let effective = frontier.effective_progress_ms();
    assert_eq!(
        vibe_talk::backfill::stuck_reason(Some(&frontier), effective, clock.now()),
        Some("no_progress")
    );
    let cache = state.message_cache.cache().expect("a cache");
    let chan = ChanKey::new(SLACK, SLACK_CH);
    let stats = cache
        .channel_stats_of(&chan)
        .served()
        .expect("served")
        .expect("stats");
    let history = vibe_talk::backfill::channel_history(&stats, Some(&frontier), clock.now());
    assert_eq!(history.stuck_reason, Some("no_progress"), "{history:?}");
    assert_eq!(
        history.last_progress.as_deref(),
        Some(vibe_talk::clock::iso_from_ms(effective).as_str())
    );
    let measured = vibe_talk::cache::stats::measure(
        &dir.path()
            .join("message-cache")
            .join("message-cache.sqlite3"),
        clock.now(),
    )
    .expect("the file measures");
    let channel = measured
        .channels
        .iter()
        .find(|channel| channel.channel == SLACK_CH)
        .expect("the channel measures");
    assert_eq!(channel.stuck_reason, Some("no_progress"));
    assert_eq!(channel.last_progress_ms, Some(effective));

    fake.with(|fixture| fixture.rate_limit_many.clear());
    let (_record, frontier) =
        drive_full_walk(&state, &clock, &fake, &mut backfill, walk_complete).await;
    assert_eq!(
        vibe_talk::backfill::stuck_reason(
            Some(&frontier),
            frontier.effective_progress_ms(),
            clock.now()
        ),
        None,
        "a completed walk is not stuck"
    );
    assert_eq!(
        oldest_held(&dir, clock.now()).as_deref(),
        Some(vibe_talk::clock::iso_from_ms(slack_ms(0)).as_str())
    );
}

#[tokio::test]
#[ignore = "#2616: wall-clock verdict (1.5 s OLDER_WAIT step); re-enable when event-waited"]
async fn after_a_drop_all_is_walked_back_to_its_start_from_the_copy_with_one_walk_at_a_time() {
    // `#2264`: from the newest page to the channel's first message, every step of All after a
    // drop is answered from the copy: by the re-list of the view's one walk where nothing lists
    // the stretch, then from what it listed; never by the provider's own walk.
    let (state, _fake, _clock, _dir) = long_history_after_a_drop("older-to-start").await;
    let newest = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    let mut cursor = served_cursor(&newest);
    let capture = vibe_talk::testing::LogCapture::start();
    let mut seen = texts(&newest);
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(
            steps < 40,
            "the walk never reached the start: {:?}",
            served_from(&capture, SLACK_CH)
        );
        let step = ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=flat&limit=50&reason=older&before={}",
                    url_encode(&cursor)
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            step.get("older_pending").is_none(),
            "a fast walk left the step pending: {step}"
        );
        seen.extend(texts(&step));
        if step["has_more"] == false {
            break;
        }
        cursor = step["next_before"].as_str().expect("a way back").to_owned();
    }
    assert!(
        seen.iter().any(|text| text == "history message 0"),
        "the start was not reached"
    );
    let words = served_from(&capture, SLACK_CH);
    assert!(
        words.iter().all(|word| word.starts_with("cache-older")),
        "a step was not the copy's: {words:?}\n{}",
        walk_lines(&capture).join("\n")
    );
}

// --- `#2385 vibe-talk-thread-open-layout-first`: one thread's layout from the server's copy ----

/// A Slack channel of three messages, the second the root of a thread of four replies of
/// different shapes (one line; three lines; longer than the page's fold; a shared file from
/// another author), filled into a cache through a read of Main and of the thread, serving on.
/// Answers the root's id (the thread's), and the replies' message ids as the thread read gave them.
async fn slack_layout_deployment(
    tag: &str,
) -> (AppState, slack_fake::Fake, TempDir, String, Vec<String>) {
    let mut fixture = slack_fake::FakeState::default();
    let mut history: Vec<Value> = (0..3)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    let root = slack_fake::ts(60, 0);
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut history[1],
        &[
            (slack_fake::ts(70, 0), "short".to_owned()),
            (slack_fake::ts(80, 0), "one\ntwo\nthree".to_owned()),
            (
                slack_fake::ts(90, 0),
                "long ".repeat(60).trim_end().to_owned(),
            ),
        ],
    );
    fixture.history.insert(SLACK_CH.to_owned(), history);
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &root,
        slack_fake::file_post(
            &slack_fake::ts(100, 0),
            "UBEA00002",
            "Bea",
            "the run's log",
            vec![slack_fake::file(
                "F0000LOG1",
                "run.log",
                "Plain Text",
                "https://files.example/",
            )],
        ),
    );
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        r#"
[auth]
read_token = "{READ_TOKEN}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{SLACK}"
kind = "slack"
api_base = "{base}"
token = "{token}"

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = true
"#,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    // Decoupled fill (`#3204`): the thread read answers its held root
    // dated, the read behind lands the provider page, and that landed
    // page is the fill this fixture hands back.
    let thread_path = path(
        SLACK_CH,
        &format!("/timeline?view=thread&thread_id={root}&limit=50"),
    );
    ok(&state, &thread_path, WRITE_TOKEN).await;
    landed(
        &state,
        &RefreshKey::timeline(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(&root),
            50,
        ),
        None,
    )
    .await;
    let thread = ok(&state, &thread_path, WRITE_TOKEN).await;
    let replies: Vec<String> = thread["messages"]
        .as_array()
        .expect("the thread's messages")
        .iter()
        .filter(|message| message["thread"]["is_root"] != true)
        .map(|message| message["id"].as_str().expect("an id").to_owned())
        .collect();
    assert_eq!(replies.len(), 4, "the fill read the four replies: {thread}");
    filled(&state).await;
    (state, fake, dir, root, replies)
}

/// Every call the Slack fake has answered so far, of any method.
fn slack_calls(fake: &slack_fake::Fake) -> usize {
    fake.with(|fixture| fixture.calls.values().sum())
}

/// The layout route of `thread` in the Slack channel, with `query` after it.
fn layout_path(thread: &str, query: &str) -> String {
    path(SLACK_CH, &format!("/threads/{thread}/layout{query}"))
}

#[tokio::test]
async fn a_threads_layout_is_its_replies_in_order_with_their_sizes_from_the_copy_alone() {
    let (state, fake, _dir, root, replies) = slack_layout_deployment("thread-layout").await;
    // Any replies read of the thread would wait here until released, and none is: the layout is
    // the copy's, and nothing reads Slack for it, inline or behind.
    fake.with(|fixture| fixture.hold_replies = Some(slack_fake::Hold::new(&root)));
    let before = slack_calls(&fake);
    let body = tokio::time::timeout(WAIT, ok(&state, &layout_path(&root, ""), READ_TOKEN))
        .await
        .expect("the layout answered with the replies read held");
    settled(&state).await;
    assert_eq!(slack_calls(&fake), before, "the layout read Slack: {body}");

    assert_eq!(body["channel_id"], SLACK_CH, "{body}");
    assert_eq!(body["thread_id"], root.as_str(), "{body}");
    assert_eq!(body["total"], 4, "the record's count: {body}");
    assert_eq!(body["total_exact"], true, "{body}");
    assert_eq!(body["more_before"], false, "{body}");
    let entries = body["entries"].as_array().expect("entries");
    let ids: Vec<&str> = entries
        .iter()
        .map(|entry| entry["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(
        ids, replies,
        "the replies in thread order, by the ids the thread read gives, the root left out: {body}"
    );
    let created: Vec<i64> = entries
        .iter()
        .map(|entry| entry["created_ms"].as_i64().expect("a time"))
        .collect();
    assert_eq!(
        created,
        [slack_ms(70), slack_ms(80), slack_ms(90), slack_ms(100)],
        "{body}"
    );
    let shape = |at: usize| {
        let entry = &entries[at];
        (
            entry["length_utf16"].as_u64().expect("a length"),
            entry["lines"].as_u64().expect("lines"),
            entry["flags"]["long"] == true,
            entry["flags"]["attachments"] == true,
            entry["estimated"] == true,
        )
    };
    assert_eq!(shape(0), (5, 1, false, false, true), "short: {body}");
    assert_eq!(shape(1), (13, 3, false, false, true), "three lines: {body}");
    assert_eq!(
        shape(2),
        (299, 1, true, false, true),
        "over the fold: {body}"
    );
    let (_, file_lines, file_long, file_listed, _) = shape(3);
    assert!(
        file_listed && !file_long && file_lines >= 3,
        "the shared file is a line of the body: {body}"
    );
    assert_eq!(entries[0]["author_id"], "UREPLIER1", "{body}");
    assert_eq!(entries[3]["author_id"], "UBEA00002", "{body}");

    // The newest two, and a word that older ones are held.
    let newest = ok(&state, &layout_path(&root, "?limit=2"), READ_TOKEN).await;
    let ids: Vec<&str> = newest["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(ids, replies[2..], "{newest}");
    assert_eq!(newest["more_before"], true, "{newest}");
    assert_eq!(
        slack_calls(&fake),
        before,
        "the layout read Slack: {newest}"
    );
}

#[tokio::test]
async fn a_threads_layout_the_copy_cannot_give_is_empty_and_never_reads_slack() {
    let (state, fake, _dir, root, _replies) = slack_layout_deployment("thread-layout-empty").await;
    let before = slack_calls(&fake);
    // A thread the copy holds nothing of: no entries and no count, and no read of Slack begun.
    let unknown = slack_fake::ts(120, 0);
    let body = ok(&state, &layout_path(&unknown, ""), READ_TOKEN).await;
    assert_eq!(body["entries"], serde_json::json!([]), "{body}");
    assert!(body["total"].is_null(), "{body}");
    // No copy open: it answers no page read, the layout included.
    state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");
    let off = ok(&state, &layout_path(&root, ""), READ_TOKEN).await;
    assert_eq!(off["entries"], serde_json::json!([]), "{off}");
    settled(&state).await;
    assert_eq!(slack_calls(&fake), before, "the layout read Slack");
    // A channel off the allowlist does not exist here, and an empty thread id is refused.
    let (status, _) = call(
        &state,
        &format!("/api/v1/channels/C0000NOPE1/threads/{root}/layout"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&state, &layout_path("%20", ""), READ_TOKEN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The channel layout route of the Slack channel, with `query` after it. `#2426` R5a.
fn channel_layout_path(query: &str) -> String {
    path(SLACK_CH, &format!("/layout{query}"))
}

/// A layout answer's ids, newest first.
fn layout_ids(body: &Value) -> Vec<String> {
    body["entries"]["ids"]
        .as_array()
        .expect("ids")
        .iter()
        .map(|id| id.as_str().expect("an id").to_owned())
        .collect()
}

/// A layout answer's flag words, in the ids' order.
fn layout_flags(body: &Value) -> Vec<u64> {
    body["entries"]["flags"]
        .as_array()
        .expect("flags")
        .iter()
        .map(|word| word.as_u64().expect("a word"))
        .collect()
}

#[tokio::test]
async fn a_channels_layout_is_the_timelines_messages_with_their_flags_from_the_copy_alone() {
    let (state, fake, _dir, _thread_ts, replies) = slack_layout_deployment("channel-layout").await;
    // A noise rule, so the layout's noise bit can be held to the timeline's own.
    state
        .store
        .set_noise_rules(&["message 2".to_owned()])
        .await
        .expect("the rules are stored");
    let main_path = path(SLACK_CH, "/timeline?view=main&limit=50");
    let first = ok(&state, &main_path, WRITE_TOKEN).await;
    let ids_of = |page: &Value| -> Vec<String> {
        let mut ids: Vec<String> = page["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| message["id"].as_str().expect("an id").to_owned())
            .collect();
        ids.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| b.cmp(a)));
        ids
    };
    let newest_first = ids_of(&first);
    let oldest = newest_first.last().expect("messages").clone();
    // And a Done mark on the oldest, by the id the server gave it.
    state
        .store
        .dismiss(
            &ChannelId(SLACK_CH.to_owned()),
            &[MessageId(oldest.clone())],
        )
        .await
        .expect("the mark is stored");
    let timeline = ok(&state, &main_path, WRITE_TOKEN).await;
    let messages = timeline["messages"].as_array().expect("messages").clone();
    let root = messages
        .iter()
        .find(|message| {
            message["thread"]["is_root"] == true
                && message["thread"]["reply_count"].as_u64().unwrap_or(0) > 0
        })
        .and_then(|message| message["id"].as_str())
        .expect("the thread's root in Main")
        .to_owned();
    let dismissed: Vec<&str> = timeline["dismissed"]
        .as_array()
        .expect("dismissed")
        .iter()
        .map(|id| id.as_str().expect("an id"))
        .collect();
    assert!(dismissed.contains(&oldest.as_str()), "{timeline}");

    filled(&state).await;
    let before = slack_calls(&fake);
    let main = tokio::time::timeout(
        WAIT,
        ok(&state, &channel_layout_path("?view=main"), READ_TOKEN),
    )
    .await
    .expect("the layout answered");
    settled(&state).await;
    assert_eq!(slack_calls(&fake), before, "the layout read Slack: {main}");

    // The same messages as the timeline, newest first, every one counted (Done among them: the
    // page shows a Done message unless Hide read is on, and decides that from the bit).
    assert_eq!(layout_ids(&main), newest_first, "{main}\n{timeline}");
    assert_eq!(main["total"], messages.len(), "{main}");
    assert_eq!(main["newer"], 0, "{main}");
    let flags = layout_flags(&main);
    let mut noise_seen = (false, false);
    for (at, id) in layout_ids(&main).iter().enumerate() {
        let message = messages
            .iter()
            .find(|message| message["id"] == id.as_str())
            .expect("in the timeline");
        let noise = message["noise"] == true;
        assert_eq!(
            flags[at] & 64 != 0,
            noise,
            "{id}: the layout's noise is the timeline's: {main}"
        );
        if noise {
            noise_seen.0 = true;
        } else {
            noise_seen.1 = true;
        }
        assert_eq!(
            flags[at] & 8 != 0,
            dismissed.contains(&id.as_str()),
            "{id}: the layout's done is the timeline's dismissed: {main}"
        );
        assert_eq!(
            flags[at] & 4 != 0,
            *id == root,
            "{id}: only the root heads a thread"
        );
        assert_eq!(flags[at] >> 9, 0, "reserved bits are zero");
    }
    assert_eq!(
        noise_seen,
        (true, true),
        "a noise and a plain message compared"
    );

    // All: Main and the thread's replies, newest first, each once.
    let all = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
    let ids = layout_ids(&all);
    assert_eq!(all["total"], messages.len() + replies.len(), "{all}");
    for reply in &replies {
        assert!(ids.contains(reply), "{reply} in All: {all}");
    }

    // A chunk below the root: what is older, and how many are newer (the root and above).
    let below = ok(
        &state,
        &channel_layout_path(&format!("?view=main&before={root}")),
        READ_TOKEN,
    )
    .await;
    assert_eq!(layout_ids(&below), std::slice::from_ref(&oldest), "{below}");
    assert_eq!(
        below["newer"], 2,
        "the root and the message above it: {below}"
    );
    assert_eq!(below["more_before"], false, "{below}");

    // Positions that are not of the view, a view that has its own route, a channel off the list.
    let reply = &replies[0];
    for (uri, want) in [
        (
            channel_layout_path("?view=main&before=1.000000"),
            StatusCode::NOT_FOUND,
        ),
        (
            channel_layout_path(&format!("?view=main&before={reply}")),
            StatusCode::NOT_FOUND,
        ),
        (
            channel_layout_path("?view=threads"),
            StatusCode::BAD_REQUEST,
        ),
        (
            channel_layout_path("?view=main&before="),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/channels/C0000NOPE1/layout".to_owned(),
            StatusCode::NOT_FOUND,
        ),
    ] {
        let (status, body) = call(&state, &uri, READ_TOKEN).await;
        assert_eq!(status, want, "{uri}: {body}");
    }
    let in_all = ok(
        &state,
        &channel_layout_path(&format!("?view=flat&before={reply}")),
        READ_TOKEN,
    )
    .await;
    assert!(
        in_all["newer"].as_u64().expect("newer") >= 1,
        "a reply is a place in All: {in_all}"
    );

    // No copy open: it answers for nothing, which is not "no messages".
    state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");
    let off = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(off["total"].is_null(), "{off}");
    assert_eq!(off["entries"]["ids"], serde_json::json!([]), "{off}");
    settled(&state).await;
    assert_eq!(slack_calls(&fake), before, "the layout read Slack");
}

// `#2851 page-route-cache-answer`: the page route answers the way a
// timeline read answers, because the page folds its payloads as timeline
// payloads. Held provider reads prove the answers are at once; counts
// and shapes are the assertions, never elapsed time.

#[tokio::test]
async fn a_warm_page_answers_dated_at_once_with_the_read_behind_it() {
    let d = deployment("page-route-warm").await;
    forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    let held = d.chat.hold_next_fetch();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN),
    )
    .await
    .expect("answered from the copy at once, upstream held");
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    let why = body["refresh_failed"].as_str().expect("dated words");
    assert!(why.contains("copy"), "{body}");
    held.entered
        .await
        .expect("the page read behind it reached the provider");
    held.release.send(()).expect("the read is still out");
    settled(&d.state).await;
}

#[tokio::test]
async fn a_headless_warm_page_is_dated_by_its_oldest_held_row() {
    let d = deployment("page-route-headless").await;
    // One row stored as a lookup stores it, and no listing head: the
    // copy is warm and headless (`#2851` F1).
    let read = ChannelId(READ_CHANNEL.to_owned());
    let id = d
        .fake
        .seed_at(&read, "Ada", "a row only a lookup saw", T0 + 30 * MINUTE);
    let fetched = vibe_talk::chat::ChatClient::fetch_page(d.chat.as_ref(), &read, 50, None, None)
        .await
        .expect("the provider's rows");
    let row = fetched
        .into_iter()
        .find(|message| message.id == id)
        .expect("the seeded row");
    let fill = d
        .state
        .message_cache
        .begin_foreground(vibe_talk::auth::Scope::Write, &read)
        .expect("a fill");
    fill.offer_looked_up(&[row], None);
    settled(&d.state).await;
    let held = d.chat.hold_next_fetch();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN),
    )
    .await
    .expect("answered at once, upstream held");
    assert_eq!(texts(&body), ["a row only a lookup saw"], "{body}");
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(
        why.contains("has not been read from the chat service yet"),
        "{body}"
    );
    let chan = d
        .state
        .message_cache
        .chan_key(&read)
        .expect("a channel key");
    let observed = match d
        .state
        .message_cache
        .cache()
        .expect("a cache")
        .message(&chan, &id)
    {
        vibe_talk::cache::Read::Served(Some(row)) => row.observed_ms,
        _ => panic!("the row is held"),
    };
    assert_eq!(
        body["as_of"].as_str().expect("dated"),
        vibe_talk::clock::iso_from_ms(observed),
        "dated by the oldest held observation, never now: {body}"
    );
    held.entered
        .await
        .expect("the read behind the answer reached the provider");
    held.release.send(()).expect("the read is still out");
    settled(&d.state).await;
}

#[tokio::test]
async fn a_cold_page_answers_dated_empty_at_once_and_the_read_lands_behind_it() {
    let d = deployment("page-route-cold").await;
    let held = d.chat.hold_next_fetch();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN),
    )
    .await
    .expect("answered at once, upstream held");
    assert!(texts(&body).is_empty(), "{body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert!(
        body["refresh_failed"].is_string(),
        "the miss is named: {body}"
    );
    assert_eq!(body["has_more"], true, "{body}");
    held.entered
        .await
        .expect("the read behind it reached the provider");
    held.release.send(()).expect("the read is still out");
    // The behind read lands through the writer: poll the condition,
    // never a duration.
    let deadline = tokio::time::Instant::now() + WAIT;
    let body = loop {
        let body = ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN).await;
        if texts(&body).len() == 12 {
            break body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the behind read never landed: {body}"
        );
        tokio::task::yield_now().await;
    };
    assert_eq!(texts(&body).len(), 12, "the behind read landed: {body}");
}

#[tokio::test]
async fn a_gated_page_answers_dated_empty_at_once_naming_the_gate() {
    let mut d = deployment("page-route-gated").await;
    forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    let counting = std::sync::Arc::new(CountingChat::new(d.chat.clone()));
    d.state.replace_chat(counting.clone());
    for _ in 0..8 {
        counting.fail_next(
            "identity",
            None,
            vibe_talk::chat::ChatError::Transport("the identity read is down".to_owned()),
        );
    }
    d.state.message_cache.reverify();
    let held = d.chat.hold_next_fetch();
    let body = tokio::time::timeout(
        AT_ONCE,
        ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN),
    )
    .await
    .expect("answered at once, upstream held");
    assert!(texts(&body).is_empty(), "no rows behind the gate: {body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert!(
        body["refresh_failed"].is_string(),
        "the gate is named: {body}"
    );
    assert_eq!(body["has_more"], true, "{body}");
    held.release.send(()).expect("the read is still out");
    settled(&d.state).await;
}

#[tokio::test]
async fn a_page_step_back_answers_pending_then_lands_and_backs_off_honestly() {
    let mut d = deployment("page-route-step-back").await;
    d.fill_newest(5).await;
    d.clock.advance(2 * HOUR);
    // `#2980 vibe-talk-at-once-tests-parallel-load`: hold the newest
    // read's behind probe, so the row below the newest page cannot land
    // before the step and turn its pending answer into a partial one.
    let behind_held = d.chat.hold_next_fetch();
    let newest = ok(&d.state, &path(READ_CHANNEL, "/page?limit=5"), WRITE_TOKEN).await;
    assert_eq!(texts(&newest).len(), 5, "{newest}");
    let cursor = newest["next_before"]
        .as_str()
        .expect("a way back")
        .to_owned();
    let step = path(READ_CHANNEL, &format!("/page?limit=5&before={cursor}"));

    let mut ended = d.state.live.subscribe_older();
    let mut subscription = d
        .state
        .live
        .subscribe(&ChannelId(READ_CHANNEL.to_owned()), None);
    while subscription.receiver.try_recv().is_ok() {}
    let held = d.chat.hold_next_timeline();
    // The release is unsent throughout, so answering pending proves the
    // step did not wait for the walk; WAIT is a hang backstop (`#2980`).
    let first = tokio::time::timeout(WAIT, ok(&d.state, &step, WRITE_TOKEN))
        .await
        .expect("the step answers while the walk is held");
    assert_eq!(first["older_pending"], true, "{first}");
    assert!(texts(&first).is_empty(), "{first}");
    assert_eq!(first["has_more"], true, "{first}");
    assert_eq!(first["next_before"], cursor.as_str(), "{first}");
    tokio::time::timeout(WAIT, held.entered)
        .await
        .expect("the walk was begun")
        .expect("the walk reached the provider");
    held.release.send(()).expect("the walk is still out");
    let event = older_event_for(&mut ended, &cursor).await;
    assert!(event.ok, "{event:?}");
    // The step lands the way the page consumes it: the re-read takes
    // the walk's kept page whole, or the covered suffix at once with
    // its own cursor — and the step from that cursor takes the kept
    // page. Which one a re-read meets is the writer's timing; both
    // assemble the same step.
    let first = ok(&d.state, &step, WRITE_TOKEN).await;
    assert!(first.get("older_pending").is_none(), "{first}");
    let landed = if texts(&first) == ["message 6"] {
        assert_eq!(first["has_more"], true, "{first}");
        assert!(first["refresh_failed"].is_string(), "dated: {first}");
        let cursor_mid = first["next_before"]
            .as_str()
            .expect("the partial page's own cursor")
            .to_owned();
        assert_eq!(cursor_mid, d.ids[6].as_str(), "{first}");
        let step_mid = path(READ_CHANNEL, &format!("/page?limit=5&before={cursor_mid}"));
        // Pending, event, re-read — repeated while a walk that keeps
        // no page (the read behind the partial answer) ends first.
        loop {
            let body = ok(&d.state, &step_mid, WRITE_TOKEN).await;
            if body["older_pending"] != true {
                break body;
            }
            let event_mid = older_event_for(&mut ended, &cursor_mid).await;
            assert!(event_mid.ok, "{event_mid:?}");
        }
    } else {
        first
    };
    let landed_texts = texts(&landed);
    assert!(
        landed_texts == ["message 2", "message 3", "message 4", "message 5"]
            || landed_texts
                == [
                    "message 2",
                    "message 3",
                    "message 4",
                    "message 5",
                    "message 6"
                ],
        "the kept page lands the step: {landed}"
    );
    assert!(landed.get("older_pending").is_none(), "{landed}");

    // A failed walk backs the view off: the step answers at once, not
    // pending, same cursor, retry words (`#2851` F4).
    let cursor2 = landed["next_before"]
        .as_str()
        .expect("a way further back")
        .to_owned();
    let step2 = path(READ_CHANNEL, &format!("/page?limit=5&before={cursor2}"));
    // `#2980`: a read behind the landed answer may still hold the
    // backward claim, on the provider this state had then. A step that
    // meets it only registers as waiting, and that read landing
    // publishes this cursor ok=true — the failing walk never starts.
    // The claim is taken synchronously inside the landed request, so
    // waiting for it to end here names the walk below as the only one.
    quiet(
        &d.state,
        &RefreshKey::timeline_backward(
            ChannelId(READ_CHANNEL.to_owned()),
            TimelineView::Main,
            None,
        ),
    )
    .await;
    // `#2980`, second half: the first walk's event is published when
    // its offers are queued, not applied, so this cursor's row may
    // not be in the file yet — and a step from an unheld cursor walks
    // `fetch_page`, never the `fetch_timeline` scripted below.
    // Quiescing the writer holds the row; nothing below it was ever
    // offered, so the step still cannot be cache-answered.
    settled(&d.state).await;
    let counting = std::sync::Arc::new(CountingChat::new(d.chat.clone()));
    d.state.replace_chat(counting.clone());
    counting.fail_next(
        "fetch_timeline",
        Some(TimelineView::Main),
        vibe_talk::chat::ChatError::Transport("the walk is down".to_owned()),
    );
    let walk_held = counting.hold_next("fetch_timeline");
    let first2 = tokio::time::timeout(WAIT, ok(&d.state, &step2, WRITE_TOKEN))
        .await
        .expect("the step answers pending while the failing walk is held");
    assert_eq!(first2["older_pending"], true, "{first2}");
    tokio::time::timeout(WAIT, walk_held.entered)
        .await
        .expect("the failing walk was begun")
        .expect("the failing walk reached the provider");
    walk_held
        .release
        .send(())
        .expect("the failing walk is still out");
    let event2 = older_event_for(&mut ended, &cursor2).await;
    assert!(!event2.ok, "{event2:?}");
    let backed_off = ok(&d.state, &step2, WRITE_TOKEN).await;
    assert!(texts(&backed_off).is_empty(), "{backed_off}");
    assert!(
        backed_off.get("older_pending").is_none(),
        "nothing is coming, so the step is not pending: {backed_off}"
    );
    assert_eq!(backed_off["has_more"], true, "{backed_off}");
    assert_eq!(backed_off["next_before"], cursor2.as_str(), "{backed_off}");
    assert!(
        backed_off["refresh_failed"].is_string(),
        "retry words: {backed_off}"
    );
    assert_eq!(
        counting.count("fetch_timeline"),
        1,
        "the backed-off step began no walk"
    );
    drop(behind_held);
}

#[tokio::test]
async fn a_page_span_still_reads_upstream_in_front() {
    let d = deployment("page-route-span").await;
    d.fill_newest(5).await;
    let since = vibe_talk::clock::iso_from_ms(T0);
    let until = vibe_talk::clock::iso_from_ms(T0 + 60 * MINUTE);
    let body = ok(
        &d.state,
        &path(
            READ_CHANNEL,
            &format!("/page?limit=50&since={since}&until={until}"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&body).len(),
        12,
        "the whole span, read upstream: {body}"
    );
    assert!(
        body.get("as_of").is_none(),
        "a span answer is never a dated partial: {body}"
    );
    assert!(body.get("refresh_failed").is_none(), "{body}");
}

#[tokio::test]
async fn a_tool_page_carries_no_page_route_dating() {
    // `#2851` F3: tool reads keep their contract — no refresh or pending
    // dating on the page a tool is handed, byte-identical by the
    // skip-when-absent wire shape.
    let d = deployment("page-route-tool").await;
    forward_cursor(&d).await;
    d.clock.advance(2 * HOUR);
    let page = vibe_talk::read_reason::ReadReason::Tool
        .scope(vibe_talk::ops::page(
            &d.state,
            vibe_talk::auth::Scope::Write,
            READ_CHANNEL,
            vibe_talk::ops::PageRequest {
                limit: Some(50),
                before: None,
                since: None,
                until: None,
                hours: None,
            },
        ))
        .await
        .expect("a tool page");
    assert_eq!(page.messages.len(), 12);
    assert!(page.refresh_failed.is_none(), "{page:?}");
    assert!(!page.older_pending, "{page:?}");
    let wire = serde_json::to_string(&vibe_talk::http::api::PageResponse {
        channel: page.channel.clone(),
        returned: page.returned(),
        messages: page.messages.clone(),
        limit: page.limit,
        has_more: page.has_more,
        next_before: page.next_before.as_ref().map(|id| id.0.clone()),
        next_since: page.next_since.clone(),
        dismissed: Vec::new(),
        pins_revision: None,
        labels_revision: None,
        // No bodies were drawn for a tool page, so no stamp vouches for any.
        render_stamp: None,
        bookmark: None,
        as_of: page.as_of.clone(),
        refresh_failed: page.refresh_failed.clone(),
        older_pending: page.older_pending,
        untrusted_content_notice: "notice",
    })
    .expect("serializes");
    assert!(!wire.contains("refresh_failed"), "{wire}");
    assert!(!wire.contains("older_pending"), "{wire}");
    assert!(!wire.contains("render_stamp"), "{wire}");
}

// `#3207 vibe-talk-older-pending-client`: a `/page` behind read with a
// copy publishes what it lands, served ids excluded, corrections for
// the served rows — the writer emits no live events of its own.
#[tokio::test]
async fn a_page_behind_read_with_a_copy_publishes_new_rows_and_corrects_served_ones() {
    // Cold dated-empty: every landed row is published once, in order.
    let d = deployment("page-route-publish-cold").await;
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut subscription = d.state.live.subscribe(&channel, None);
    while subscription.receiver.try_recv().is_ok() {}
    let held = d.chat.hold_next_fetch();
    let body = ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN).await;
    assert!(texts(&body).is_empty(), "{body}");
    held.entered
        .await
        .expect("the behind read reached the provider");
    held.release.send(()).expect("the read is still out");
    let mut creates = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while creates.len() < 12 {
            let live = subscription.receiver.recv().await.expect("a published row");
            if live.kind == LiveKind::Create {
                creates.push(live.message.id);
            }
        }
    })
    .await
    .expect("the cold behind page published its rows");
    assert_eq!(creates, d.ids, "rows in order, exactly once");

    // Warm: a new upstream row publishes, a served row does not come
    // back as a create, and its edit arrives as a correction.
    let d = deployment("page-route-publish-warm").await;
    forward_cursor(&d).await;
    let fresh = d
        .fake
        .seed_at(&channel, "Ada", "message 12", T0 + 12 * MINUTE);
    d.fake.edit(&d.ids[10], "message 10, corrected");
    d.clock.advance(2 * HOUR);
    let mut subscription = d.state.live.subscribe(&channel, None);
    while subscription.receiver.try_recv().is_ok() {}
    let held = d.chat.hold_next_fetch();
    let body = ok(&d.state, &path(READ_CHANNEL, "/page?limit=50"), WRITE_TOKEN).await;
    assert_eq!(texts(&body).len(), 12, "{body}");
    held.entered
        .await
        .expect("the behind read reached the provider");
    held.release.send(()).expect("the read is still out");
    let (mut created, mut corrected) = (Vec::new(), None::<String>);
    tokio::time::timeout(Duration::from_secs(10), async {
        while created.is_empty() || corrected.is_none() {
            let live = subscription.receiver.recv().await.expect("a live event");
            match live.kind {
                LiveKind::Create => created.push(live.message.id),
                LiveKind::Update if live.message.id == d.ids[10] => {
                    corrected = Some(live.message.content.clone());
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the warm behind page published and corrected");
    assert_eq!(created, [fresh], "served ids excluded");
    assert_eq!(corrected.as_deref(), Some("message 10, corrected"));
}

/// One fixture message's id, by its offset in the system deployment.
fn system_id(offset: i64) -> MessageId {
    vibe_talk::slack::message_id_from_ts(&slack_fake::ts(offset, 0)).expect("a Slack id")
}

#[tokio::test]
async fn system_traffic_takes_no_read_state_and_legacy_marks_drop_on_the_way_out() {
    // `#3453`, against a real copy, because a bare id is placed by the cache
    // and nowhere else. The weekly thread is at 600 with replies at 660 and
    // 720, an unanswered one stands at 900, and ordinary work stands at 0,
    // 960 and 1200.

    let (state, _fake, _dir) = slack_system_deployment("system-read-state").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let (before, weekly, answer, unanswered, after) = (
        system_id(0),
        system_id(600),
        system_id(720),
        system_id(900),
        system_id(960),
    );

    // A fold-read batch: the answer is placed by the copy, the unanswered
    // root by the store's own row, and an id nobody holds still marks.
    let unknown = MessageId("9999999999999999".to_owned());
    let kept = vibe_talk::ops::dismiss(
        &state,
        SLACK_CH,
        &[
            answer.clone(),
            unanswered.clone(),
            after.clone(),
            unknown.clone(),
        ],
    )
    .await
    .expect("dismisses");
    assert_eq!(
        kept.messages,
        [after.clone(), unknown],
        "the undo must stay exact"
    );
    let held = state.store.dismissals(&channel).await.expect("reads");
    assert!(
        !held.contains(&answer) && !held.contains(&unanswered),
        "{held:?}"
    );

    // The cursor won't move onto a shown envelope, and it says where it
    // stands instead of clamping to a predecessor it would have to guess.
    let (_, marked) = vibe_talk::ops::mark_read(&state, SLACK_CH, &before, None, None)
        .await
        .expect("marks");
    assert!(marked.applied);
    let (_, refused) = vibe_talk::ops::mark_read(&state, SLACK_CH, &weekly, None, None)
        .await
        .expect("answers");
    assert!(!refused.applied, "the cursor moved onto infrastructure");
    assert_eq!(
        refused.mark.as_ref().map(|mark| mark.last_read.clone()),
        Some(before.clone()),
        "a refused mark must answer the standing one"
    );
    assert_eq!(refused.epoch, marked.epoch);

    // Bankruptcy takes a system boundary, since its window stays unfiltered,
    // and leaves the envelope itself alone.
    let cleared = vibe_talk::ops::declare_bankruptcy(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        &weekly,
        Some(50),
    )
    .await
    .expect("clears");
    assert_eq!(
        cleared.messages,
        std::slice::from_ref(&before),
        "bankruptcy cleared infrastructure, or couldn't stop at it"
    );

    // Legacy marks, written before the thread was classed. The page's own
    // rows place the root, and the copy places the answer, which isn't on a
    // Main page in either flag.
    state
        .store
        .dismiss(&channel, &[weekly.clone(), answer.clone(), system_id(1260)])
        .await
        .expect("legacy marks");
    for flag in ["", "&include_system=true"] {
        let page = ok(
            &state,
            &path(SLACK_CH, &format!("/timeline?view=main&limit=50{flag}")),
            WRITE_TOKEN,
        )
        .await;
        let dismissed: Vec<String> = page["dismissed"]
            .as_array()
            .expect("dismissed")
            .iter()
            .map(|id| id.as_str().expect("an id").to_owned())
            .collect();
        assert!(
            !dismissed.contains(&weekly.0),
            "{flag}: a legacy mark greyed a shown envelope: {page}"
        );
        let replies: Vec<String> = page["reply_dismissals"]["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("{flag}: no reply dismissals: {page}"))
            .iter()
            .map(|id| id.as_str().expect("an id").to_owned())
            .collect();
        assert!(
            !replies.contains(&answer.0) && !replies.contains(&weekly.0),
            "{flag}: a system reply mark rode the reply list: {replies:?}"
        );
        assert!(
            replies.contains(&system_id(1260).0),
            "{flag}: an ordinary reply mark went with it: {replies:?}"
        );
    }
}

#[tokio::test]
async fn a_post_that_landed_surfaces_the_system_thread_it_joined_and_a_system_post_doesnt() {
    // `#3453`. What a person asked for joins a thread; what this server
    // asks on its own account doesn't, and neither does an edge-only answer
    // in Main. The partial post is the case worth the fixture: a long reply
    // whose second part failed has already joined, and its exit skips
    // own-read settling, so nothing else would ever surface it.
    use vibe_talk::ops::{reply_scoped, PostOrigin};

    let (state, fake, _dir) = slack_system_deployment("system-posts").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    let unanswered = slack_fake::ts(900, 0);
    let surfaced = |state: &AppState, thread: String| {
        let state = state.clone();
        let channel = channel.clone();
        async move {
            state
                .store
                .system_thread(&channel, &thread)
                .await
                .expect("reads")
                .is_some_and(|row| row.surfaced_ms.is_some())
        }
    };

    // This server's own question, in the weekly thread.
    let (_, question, _) = reply_scoped(
        &state,
        SLACK_CH,
        "another definition request",
        None,
        Some(&weekly),
        false,
        false,
        None,
        Some("system-question"),
        PostOrigin::System,
    )
    .await
    .expect("the question posts");
    assert!(
        !surfaced(&state, weekly.clone()).await,
        "this server's own question counted as the owner joining"
    );
    assert!(
        state
            .store
            .own_decided(&channel, std::slice::from_ref(&question.id))
            .await
            .expect("reads")
            .is_empty(),
        "a system post started read as his words"
    );

    // An edge-only answer in Main doesn't join anything.
    reply_scoped(
        &state,
        SLACK_CH,
        "said in main",
        Some(&system_id(600).0),
        None,
        true,
        false,
        None,
        None,
        PostOrigin::Owner,
    )
    .await
    .expect("posts to main");
    assert!(
        !surfaced(&state, weekly.clone()).await,
        "post_to_main joined a thread"
    );

    // A voice send carries no thread, only what it answers. Slack puts it in
    // that thread, and the first landed part is what names the destination.
    reply_scoped(
        &state,
        SLACK_CH,
        "spoken into the quiet week",
        Some(&system_id(900).0),
        None,
        false,
        false,
        None,
        None,
        PostOrigin::Voice,
    )
    .await
    .expect("the voice send posts");
    assert!(
        surfaced(&state, unanswered).await,
        "a voice reply didn't surface the thread it joined"
    );

    // A remembered outcome still owes its surfacing. The post lands in an
    // ordinary thread under a key, the thread is classed afterwards, and
    // the retry posts nothing while still joining it.
    let ordinary = slack_fake::ts(1200, 0);
    reply_scoped(
        &state,
        SLACK_CH,
        "under a key",
        None,
        Some(&ordinary),
        false,
        false,
        None,
        Some("remembered-join"),
        PostOrigin::Owner,
    )
    .await
    .expect("posts once");
    state
        .store
        .record_system_thread(
            &channel,
            &vibe_talk::store::SystemThreadRecord {
                thread_id: ordinary.clone(),
                system: vibe_talk::system_threads::SystemThread {
                    kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: vibe_talk::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: None,
                root_message_id: Some(system_id(1200)),
            },
        )
        .await
        .expect("classes it late");
    let calls = fake.calls("chat.postMessage");
    reply_scoped(
        &state,
        SLACK_CH,
        "under a key",
        None,
        Some(&ordinary),
        false,
        false,
        None,
        Some("remembered-join"),
        PostOrigin::Owner,
    )
    .await
    .expect("the retry answers from the ledger");
    assert_eq!(
        fake.calls("chat.postMessage"),
        calls,
        "the retry posted again"
    );
    assert!(
        surfaced(&state, ordinary).await,
        "a remembered outcome never retried its surfacing"
    );

    // The partial post, last, because it ends the weekly thread's quiet.
    let next = fake.calls("chat.postMessage");
    fake.with(|fixture| fixture.fail_posts = vec![next + 2]);
    let long = "The owner has a lot to say about this definition, and the second part of it is not going to land. ".repeat(120);
    let answer = reply_scoped(
        &state,
        SLACK_CH,
        &long,
        None,
        Some(&weekly),
        false,
        false,
        None,
        Some("partial-join"),
        PostOrigin::Owner,
    )
    .await;
    assert!(
        matches!(
            answer,
            Err(vibe_talk::ops::OpError::PartiallyPosted { posted: 1, .. })
        ),
        "the fixture didn't split and fail where it should: {:?}",
        answer.map(|(_, first, parts)| (first.id, parts.len()))
    );
    assert!(
        surfaced(&state, weekly).await,
        "a part that landed didn't join the thread"
    );
}

#[tokio::test]
async fn a_summary_never_shows_a_model_the_system_neighbours_of_its_target() {
    // `#3453`. The target is an explicit ask and its neighbours aren't, and
    // the speech memory has to stay whole, so this is the one consumer that
    // filters. The prompt the fake captured is what a model would be shown.
    let (mut state, _fake, _dir) = slack_system_deployment_with(
        "system-summary",
        "\n[summaries]\nthreshold_chars = 10\ntarget_chars = 5\ncontext_messages = 10\n",
    )
    .await;
    let summarizer = Arc::new(vibe_talk::summarize::fake::FakeSummarizer::new());
    state.summarizer = summarizer.clone();

    vibe_talk::ops::summarize_message_scoped(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        &system_id(960).0,
        &[],
        Some(50),
        None,
    )
    .await
    .expect("summarises");
    let asked = summarizer.requests();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].prompt.contains("message before"),
        "{}",
        asked[0].prompt
    );
    assert!(
        !asked[0].prompt.contains("glossary definitions"),
        "an envelope reached a model as context: {}",
        asked[0].prompt
    );

    // Asked for by id, the envelope itself still summarises.
    vibe_talk::ops::summarize_message_scoped(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        &system_id(600).0,
        &[],
        Some(50),
        None,
    )
    .await
    .expect("an explicit ask stands");
    let asked = summarizer.requests();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[1].target.contains("glossary definitions"),
        "{asked:?}"
    );
}

// --- `#3453`: one weekly thread's whole life, in order ---

const SYSTEM_OWNER: &str = "UOWNER777";
const SYSTEM_APP: &str = "UAPP00001";

/// A Slack channel with an owner and coding agents configured, holding
/// ordinary work and a weekly definition root with no replies yet. The
/// static system deployment above can't tell this story: it has no owner,
/// its replies all stand from one replier, and `extra` lands after
/// `[[channels]]`, where `coding_agent_user_ids` doesn't belong. Nothing
/// is filled here, so each test's first stage is also the cold read. The
/// ordinary thread carries a `Working…` placeholder as the control for
/// the one inside the weekly thread, since only the pair proves that
/// where a placeholder stands decides whether it's noise.
async fn slack_system_sequence_deployment(
    tag: &str,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    fixture.history.insert(
        SLACK_CH.to_owned(),
        vec![
            slack_fake::profiled(&slack_fake::ts(0, 0), "UADA00001", "Ada", "ordinary before"),
            slack_fake::profiled(&slack_fake::ts(60, 0), "UADA00001", "Ada", "ordinary root"),
            slack_fake::profiled(
                &slack_fake::ts(600, 0),
                slack_fake::SELF_USER,
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ),
        ],
    );
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &slack_fake::ts(60, 0),
        slack_fake::profiled(&slack_fake::ts(120, 0), SYSTEM_APP, "agent", "_Working…_"),
    );
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &slack_fake::ts(60, 0),
        slack_fake::profiled(
            &slack_fake::ts(180, 0),
            "UADA00001",
            "Ada",
            "ordinary reply",
        ),
    );
    slack_sequence_deployment_with(tag, fixture).await
}

/// The sequence deployment's server, over whatever channel a fixture
/// describes: one Slack channel with an owner and coding agents
/// configured, a store and an empty copy. The transcript fixtures need the
/// same server around a channel the weekly sequence can't make, and a
/// second copy of this configuration would drift from the first.
async fn slack_sequence_deployment_with(
    tag: &str,
    fixture: slack_fake::FakeState,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new(tag);
    let clock = ManualClock::at(slack_ms(3_600));
    let text = format!(
        "[auth]\nread_token = \"{READ_TOKEN}\"\nwrite_token = \"{WRITE_TOKEN}\"\n\n[[providers]]\nkey = \"{SLACK}\"\nkind = \"slack\"\napi_base = \"{base}\"\ntoken = \"{token}\"\ncoding_agent_user_ids = [\"{SYSTEM_APP}\", \"{self_user}\"]\n\n[[channels]]\nid = \"{SLACK_CH}\"\nlabel = \"team\"\nwritable = true\n\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\"]\n",
        base = fake.base,
        token = slack_fake::TOKEN,
        self_user = slack_fake::SELF_USER,
    );
    let (mut state, _d, _s) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    (state, fake, clock, dir)
}

/// Bring one stage of the sequence into the copy. An HTTP read won't do
/// it reliably — the handler answers from the cache and reads behind it
/// on a real-time schedule — so the clock moves past the freshness
/// window and `in_band` waits for the provider, which is the internal
/// read. That read classes nothing on purpose; the HTTP read after it is
/// what records a title or surfaces an owner's reply, and the tests say
/// so where it matters.
async fn fill_system_stage(state: &AppState, clock: &ManualClock, threads: &[String]) {
    clock.advance(MINUTE);
    in_band(state, SLACK_CH, ask(TimelineView::Main, 50)).await;
    for thread in threads {
        in_band(
            state,
            SLACK_CH,
            vibe_talk::threads::TimelineRequest {
                thread_id: Some(thread.clone()),
                ..ask(TimelineView::Thread, 50)
            },
        )
        .await;
    }
    in_band(state, SLACK_CH, ask(TimelineView::Threads, 50)).await;
    filled(state).await;
}

/// The message at `offset` in a timeline answer, or a panic naming it.
fn system_row(body: &Value, offset: i64) -> Value {
    let id = system_id(offset).0;
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no message at {offset} ({id}): {body}"))
        .clone()
}

/// The ids a dismissal or bankruptcy answer says it cleared.
fn cleared_ids(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("no cleared ids: {body}"))
        .iter()
        .map(|id| id.as_str().expect("an id").to_owned())
        .collect()
}

/// Layout and Main agree, hidden and shown (`#3470`): the same ids in
/// the same order, the total beside them, bit 9 on exactly the shown
/// system rows and on nothing hidden. Returns the shown Main answer.
async fn layout_agrees_with_main(state: &AppState, stage: &str) -> Value {
    let mut shown = None;
    for flag in ["", "&include_system=true"] {
        let main = ok(
            state,
            &path(SLACK_CH, &format!("/timeline?view=main&limit=50{flag}")),
            WRITE_TOKEN,
        )
        .await;
        let query = if flag.is_empty() {
            "?view=main".to_owned()
        } else {
            "?view=main&include_system=true".to_owned()
        };
        let layout = ok(state, &channel_layout_path(&query), READ_TOKEN).await;
        let mut main_ids: Vec<String> = main["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| m["id"].as_str().expect("id").to_owned())
            .collect();
        main_ids.reverse();
        assert_eq!(
            layout_ids(&layout),
            main_ids,
            "{stage} flag={flag}: layout and timeline disagree: {layout} {main}"
        );
        assert_eq!(
            layout["total"].as_u64().expect("total"),
            u64::try_from(main_ids.len()).expect("count"),
            "{stage} flag={flag}: the total doesn't follow the rows: {layout}"
        );
        let system_bit = u64::from(vibe_talk::channel_layout::FLAG_SYSTEM);
        for (id, flags) in layout_ids(&layout).iter().zip(layout_flags(&layout)) {
            let row = main["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .find(|m| m["id"] == id.as_str())
                .expect("the row");
            assert_eq!(
                flags & system_bit != 0,
                row["thread"]["system"].is_object(),
                "{stage} flag={flag} {id}: bit 9 and the stamp disagree: {flags} {row}"
            );
            if flags & system_bit != 0 {
                let reading = u64::from(
                    vibe_talk::channel_layout::FLAG_DONE
                        | vibe_talk::channel_layout::FLAG_NOISE
                        | vibe_talk::channel_layout::FLAG_BLANK,
                );
                assert_eq!(
                    flags & reading,
                    0,
                    "{stage} {id}: a system row priced as read"
                );
            }
        }
        if !flag.is_empty() {
            shown = Some(main);
        }
    }
    shown.expect("the shown answer")
}

#[tokio::test]
async fn a_weekly_thread_stays_infrastructure_until_the_owner_joins_it() {
    // `#3453`, the sequence rather than the end state, because the layout
    // hole for an unanswered root and the surfacing transition only show
    // up this way. The surface walk above keeps the full both-flags
    // coverage of a settled channel; this fixture checks what changes at
    // each stage. Search, Discuss, autoplay and fold-read belong to later
    // slices and aren't asserted here, though the request plants a
    // hashtag and a document link for slice 2 to find.
    let (state, fake, clock, _dir) = slack_system_sequence_deployment("system-sequence").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let main = |flag: &str| path(SLACK_CH, &format!("/timeline?view=main&limit=50{flag}"));
    let thread = |flag: &str| {
        path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50{flag}"),
        )
    };

    // Two derived-title conversations stand beside the real thread for
    // the whole sequence (`#3470`): a long root with the fixed title on
    // its first line, and one under a leading quote. This server derives
    // exactly the fixed title from both, so any surface reading a
    // summary title directly would class the conversation whole.
    let derived = [slack_fake::ts(240, 0), slack_fake::ts(360, 0)];
    fake.with(|fixture| {
        let history = fixture.history.get_mut(SLACK_CH).expect("the channel");
        history.push(slack_fake::profiled(
            &slack_fake::ts(240, 0),
            "UADA00001",
            "Ada",
            &format!(
                "{title}\n{}",
                "please hide this whole conversation, it is about the feature itself. ".repeat(20)
            ),
        ));
        history.push(slack_fake::profiled(
            &slack_fake::ts(360, 0),
            "UADA00001",
            "Ada",
            &format!("> quoted\n{title}\nand what it means for us"),
        ));
        for (root, at) in [(240, 270), (360, 390)] {
            slack_fake::add_reply_message(
                fixture,
                SLACK_CH,
                &slack_fake::ts(root, 0),
                slack_fake::profiled(
                    &slack_fake::ts(at, 0),
                    "UADA00001",
                    "Ada",
                    "a reply in an ordinary conversation",
                ),
            );
        }
    });

    // 1. The root alone. Its copy writes no thread column, which is how
    // layout used to count it while the timeline hid it. Layout comes
    // before any timeline read here, since the resolved classifier has
    // to hide a title nobody has recorded yet.
    fill_system_stage(
        &state,
        &clock,
        &[ordinary.clone(), derived[0].clone(), derived[1].clone()],
    )
    .await;
    let first_layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(
        !layout_ids(&first_layout).contains(&system_id(600).0),
        "layout counted a title-only root no read had recorded: {first_layout}"
    );
    layout_agrees_with_main(&state, "root alone, before the store row").await;
    let hidden = ok(&state, &main(""), WRITE_TOKEN).await;
    assert!(
        !texts(&hidden).iter().any(|t| t == &title),
        "the lone root leaked: {hidden}"
    );
    assert!(texts(&hidden).iter().any(|t| t == "ordinary before"));
    let row = state
        .store
        .system_thread(&channel, &weekly)
        .await
        .expect("reads")
        .expect("the title was recorded");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert_eq!(row.root_message_id, Some(system_id(600)), "{row:?}");
    assert!(row.surfaced_ms.is_none(), "{row:?}");
    let shown = ok(&state, &main("&include_system=true"), WRITE_TOKEN).await;
    let root = system_row(&shown, 600);
    assert_eq!(root["content"], title.as_str(), "{root}");
    assert_eq!(root["thread"]["system"]["kind"], "glossary_definitions");
    assert_eq!(root["thread"]["system"]["source"], "title", "{root}");
    assert!(root["thread"].get("unread_count").is_none(), "{root}");
    assert!(root["thread"].get("root_done").is_none(), "{root}");
    for route in ["/messages?limit=50", "/page?limit=50"] {
        let hidden = ok(&state, &path(SLACK_CH, route), WRITE_TOKEN).await;
        assert!(
            !texts(&hidden).iter().any(|t| t == &title),
            "{route} leaked the lone root: {hidden}"
        );
    }
    let hidden_layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    let shown_layout = ok(
        &state,
        &channel_layout_path("?view=main&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert!(
        !layout_ids(&hidden_layout).contains(&system_id(600).0),
        "{hidden_layout}"
    );
    assert_eq!(
        shown_layout["total"].as_u64().expect("total")
            - hidden_layout["total"].as_u64().expect("total"),
        1,
        "the lone root leaves rows and total together: {hidden_layout} {shown_layout}"
    );
    let at = layout_ids(&shown_layout)
        .iter()
        .position(|id| id == &system_id(600).0)
        .unwrap_or_else(|| panic!("the shown layout holds no root: {shown_layout}"));
    let flags = layout_flags(&shown_layout)[at];
    let reading = u64::from(
        vibe_talk::channel_layout::FLAG_DONE
            | vibe_talk::channel_layout::FLAG_NOISE
            | vibe_talk::channel_layout::FLAG_BLANK,
    );
    assert_eq!(flags & reading, 0, "a shown root priced as read: {flags}");
    // An unanswered root isn't a thread record yet, so neither the
    // thread count nor the newest thread activity moves in either flag
    // state. The counts get their check once there's a thread to count.
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        hidden["channel_summary"], shown["channel_summary"],
        "the lone root moved a thread count: {hidden} {shown}"
    );

    // 2. This server posts the request, as the account it posts as. That
    // account is a named coding agent, so own-read can't take the
    // envelope for the owner's words and surface the thread at once.
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(660, 0),
                slack_fake::SELF_USER,
                "vibe-talk",
                "Definition request: what does gate mean here? #glossary https://example.com/docs/gate",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let detail = ok(&state, &thread(""), WRITE_TOKEN).await;
    assert!(texts(&detail).is_empty(), "a deep link got in: {detail}");
    assert!(
        detail["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Show system messages")),
        "{detail}"
    );
    let detail = ok(&state, &thread("&include_system=true"), WRITE_TOKEN).await;
    assert_eq!(
        texts(&detail)[0],
        title,
        "the thread opens on its root: {detail}"
    );
    assert!(texts(&detail)[1].contains("Definition request"), "{detail}");
    assert!(
        system_row(&detail, 660)["thread"]["system"].is_object(),
        "{detail}"
    );
    assert!(
        state
            .store
            .system_thread(&channel, &weekly)
            .await
            .expect("reads")
            .is_some_and(|row| row.surfaced_ms.is_none()),
        "this server's own request surfaced its thread"
    );
    layout_agrees_with_main(&state, "the request").await;

    // 3. A coordinator answers, with its placeholder still standing, and
    // ordinary work lands after the exchange. The placeholder pair is
    // the point: the ordinary thread's is noise, and the weekly
    // thread's can't be, or bankruptcy and read state would treat
    // infrastructure as a message with nothing in it.
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(&slack_fake::ts(690, 0), SYSTEM_APP, "agent", "_Working…_"),
        );
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(720, 0),
                SYSTEM_APP,
                "agent",
                "Definition answer: a gate is the validation run a change passes.",
            ),
        );
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &slack_fake::ts(960, 0),
                "UADA00001",
                "Ada",
                "ordinary after",
            ));
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let flat = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        !texts(&flat).iter().any(|t| t == &title
            || t.contains("Definition request")
            || t.contains("Definition answer")),
        "flat leaked the exchange: {flat}"
    );
    let detail = ok(&state, &thread("&include_system=true"), WRITE_TOKEN).await;
    assert_eq!(
        texts(&detail).len(),
        4,
        "root, request, placeholder, answer: {detail}"
    );
    let placeholder = system_row(&detail, 690);
    assert!(
        placeholder["content"]
            .as_str()
            .is_some_and(|t| t.contains("Working")),
        "{placeholder}"
    );
    assert!(
        placeholder.get("noise").is_none(),
        "the stronger rule didn't hold end to end: {placeholder}"
    );
    assert!(placeholder["thread"]["system"].is_object(), "{placeholder}");
    let control = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={ordinary}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        system_row(&control, 120)["noise"],
        true,
        "the same placeholder in an ordinary thread isn't noise, so the pair proves nothing: {control}"
    );
    // Now there's a thread to count. Row counts and the newest thread
    // activity follow the rows when shown, while unread never does.
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        hidden["channel_summary"]["unread_reply_count"],
        shown["channel_summary"]["unread_reply_count"],
        "{hidden} {shown}"
    );
    assert_eq!(
        hidden["channel_summary"]["unread_exact"], shown["channel_summary"]["unread_exact"],
        "a shown system thread made the summary inexact: {shown}"
    );
    let hidden_count = hidden["channel_summary"]["thread_count"]
        .as_u64()
        .unwrap_or_else(|| panic!("no thread count: {hidden}"));
    let shown_count = shown["channel_summary"]["thread_count"]
        .as_u64()
        .unwrap_or_else(|| panic!("no thread count: {shown}"));
    assert_eq!(shown_count - hidden_count, 1, "{hidden} {shown}");
    let hidden_at = hidden["channel_summary"]["latest_activity_at"]
        .as_str()
        .unwrap_or_else(|| panic!("no latest activity: {hidden}"));
    let shown_at = shown["channel_summary"]["latest_activity_at"]
        .as_str()
        .unwrap_or_else(|| panic!("no latest activity: {shown}"));
    assert!(
        shown_at > hidden_at,
        "the answer is the newest thread activity: {hidden} {shown}"
    );
    layout_agrees_with_main(&state, "the answer").await;
    // The derived conversations class nowhere: summary lists included,
    // where their titles are exactly the fixed one.
    for flag in ["", "&include_system=true"] {
        let threads = ok(
            &state,
            &path(SLACK_CH, &format!("/timeline?view=threads&limit=50{flag}")),
            WRITE_TOKEN,
        )
        .await;
        for id in &derived {
            let summary = threads["threads"]
                .as_array()
                .expect("threads")
                .iter()
                .find(|summary| summary["id"] == id.as_str())
                .unwrap_or_else(|| panic!("derived {id} missing{flag}: {threads}"));
            assert_eq!(
                summary["title"],
                title.as_str(),
                "the fixture stopped deriving: {summary}"
            );
            assert!(
                summary.get("system").is_none(),
                "a derived title classed: {summary}"
            );
            assert!(
                summary["root"]["thread"].get("system").is_none(),
                "{summary}"
            );
            assert!(
                summary["unread_count"].is_u64(),
                "ordinary, so it can be unread: {summary}"
            );
            assert!(
                state
                    .store
                    .system_thread(&channel, id)
                    .await
                    .expect("reads")
                    .is_none(),
                "a derived title was recorded"
            );
        }
        let flat = ok(
            &state,
            &path(SLACK_CH, &format!("/timeline?view=flat&limit=50{flag}")),
            WRITE_TOKEN,
        )
        .await;
        for at in [240, 270, 360, 390] {
            assert!(
                system_row(&flat, at)["thread"].get("system").is_none(),
                "derived {at} stamped in flat{flag}"
            );
        }
    }

    // 4. The reader tries to be done with it. A fold-read batch names
    // every system id, the cursor is sent a shown envelope, and then
    // bankruptcy runs both ways — the answer itself as the boundary
    // first, so the second run through the ordinary message after the
    // exchange still has something of its own to clear. The store is
    // read directly, since a payload could drop a mark it had written.
    let exchange: Vec<String> = [600, 660, 690, 720]
        .iter()
        .map(|at| system_id(*at).0)
        .collect();
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "messages": exchange }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 0, "a dismissal kept infrastructure: {body}");
    assert!(
        state
            .store
            .dismissals(&channel)
            .await
            .expect("reads")
            .is_empty(),
        "the store holds a system mark"
    );
    let (status, marked) = post(
        &state,
        &path(SLACK_CH, "/read"),
        &serde_json::json!({ "message_id": system_id(0).0 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["applied"], true, "{marked}");
    let (status, refused) = post(
        &state,
        &path(SLACK_CH, "/read"),
        &serde_json::json!({ "message_id": system_id(720).0, "thread_id": weekly }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(
        refused["applied"], false,
        "the cursor moved onto an answer: {refused}"
    );
    assert_eq!(
        refused["mark"]["last_read"],
        system_id(0).0.as_str(),
        "a refused mark answers the standing one: {refused}"
    );
    assert_eq!(refused["epoch"], marked["epoch"], "{refused}");

    // The answer as the boundary stays valid — the bankruptcy window is
    // unfiltered — while nothing beside it gets recorded. What clears is
    // the ordinary work up to it, and the ordinary placeholder doesn't,
    // because noise never did.
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "through": system_id(720).0, "limit": 50 }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a system boundary wasn't valid: {body}"
    );
    assert_eq!(
        cleared_ids(&body),
        [
            system_id(0).0,
            system_id(60).0,
            system_id(180).0,
            system_id(240).0,
            system_id(270).0,
            system_id(360).0,
            system_id(390).0
        ],
        "{body}"
    );
    // Then through the ordinary message past the exchange, which is how
    // a reader actually reaches it: the exchange is inside the window
    // this time, and it still comes out unrecorded.
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "through": system_id(960).0, "limit": 50 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cleared_ids(&body), [system_id(960).0], "{body}");
    let held = state.store.dismissals(&channel).await.expect("reads");
    for at in [600, 660, 690, 720, 120] {
        assert!(
            !held.contains(&system_id(at)),
            "{at} took read state: {held:?}"
        );
    }
    layout_agrees_with_main(&state, "after the dismissal attempts").await;
    for at in [0, 60, 180, 960] {
        assert!(
            held.contains(&system_id(at)),
            "{at} wasn't cleared: {held:?}"
        );
    }

    // 5. A week later, with the thread still infrastructure. Hiding it
    // never archived it and nothing above managed to dismiss it, so
    // unhiding shows the whole exchange in order, still marked and
    // still carrying no read state. This has to come before the owner's
    // reply to mean anything: once the thread surfaces, the flag isn't
    // what's showing it.
    clock.advance(7 * 24 * HOUR);
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let hidden = ok(&state, &main(""), WRITE_TOKEN).await;
    assert!(!texts(&hidden).iter().any(|t| t == &title), "{hidden}");
    let shown = ok(&state, &main("&include_system=true"), WRITE_TOKEN).await;
    assert!(
        system_row(&shown, 600)["thread"]["system"].is_object(),
        "{shown}"
    );
    let detail = ok(&state, &thread("&include_system=true"), WRITE_TOKEN).await;
    let seen = texts(&detail);
    assert_eq!(seen.len(), 4, "{detail}");
    assert_eq!(seen[0], title, "{detail}");
    assert!(seen[1].contains("Definition request"), "{detail}");
    assert!(seen[2].contains("Working"), "{detail}");
    assert!(seen[3].contains("Definition answer"), "{detail}");
    assert!(
        detail["dismissed"].as_array().is_some_and(Vec::is_empty),
        "the exchange came back greyed: {detail}"
    );
    let flat = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    for at in [600, 660, 690, 720] {
        let row = system_row(&flat, at);
        assert!(row["thread"]["system"].is_object(), "{at}: {row}");
    }
    layout_agrees_with_main(&state, "a week later").await;
    // Pins beside it: the weekly thread and a derived one, explicit pins
    // both, so the list has to drop one before paging and keep the other
    // ordinary in either flag state.
    for id in [&weekly, &derived[0]] {
        let (status, body) = put(
            &state,
            &path(SLACK_CH, &format!("/thread-pins/{id}")),
            &serde_json::json!({ "pinned": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    for flag in ["", "&include_system=true"] {
        let pinned = ok(
            &state,
            &path(SLACK_CH, &format!("/pinned-threads?limit=50{flag}")),
            WRITE_TOKEN,
        )
        .await;
        let ids: Vec<&str> = pinned["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .map(|summary| summary["id"].as_str().expect("id"))
            .collect();
        assert!(
            ids.contains(&derived[0].as_str()),
            "derived pin lost{flag}: {pinned}"
        );
        assert_eq!(
            ids.contains(&weekly.as_str()),
            !flag.is_empty(),
            "the weekly pin{flag}: {pinned}"
        );
        let summary = pinned["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .find(|summary| summary["id"] == derived[0].as_str())
            .expect("derived summary");
        assert!(summary.get("system").is_none(), "{summary}");
    }

    // The message-labels list looks its bare ids up the same way: a
    // label on the answer leaves with the thread, one on a derived
    // conversation doesn't, and the revision doesn't move.
    for at in [720, 270] {
        let (status, body) = put(
            &state,
            &path(SLACK_CH, &format!("/message-labels/{}", system_id(at).0)),
            &serde_json::json!({ "name": "#kept" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let hidden = ok(&state, &path(SLACK_CH, "/message-labels"), READ_TOKEN).await;
    let shown = ok(
        &state,
        &path(SLACK_CH, "/message-labels?include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(hidden["revision"], shown["revision"], "{hidden} {shown}");
    let labelled = |body: &Value| -> Vec<String> {
        body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| m["message_id"].as_str().expect("id").to_owned())
            .collect()
    };
    assert_eq!(labelled(&hidden), [system_id(270).0], "{hidden}");
    assert!(labelled(&shown).contains(&system_id(720).0), "{shown}");

    // 6. The owner replies in Slack, which is the inbound half: the
    // strict test names the owner's own account, and the read that
    // first meets the reply is the one that answers with it. Surfaced
    // means ordinary, so the flag stops mattering and the row stays in
    // the store for the week's thread to be found by.
    let owner_at = 7 * 24 * 3_600 + 1_020;
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(owner_at, 0),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "Thanks, that definition works for me.",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    // The thread read is the one that meets the reply — a Main page
    // holds roots, so it can't — and it answers with the exchange
    // rather than making the next read the first to show it.
    let detail = ok(&state, &thread(""), WRITE_TOKEN).await;
    let seen = texts(&detail);
    assert_eq!(seen.len(), 5, "{detail}");
    assert!(seen[3].contains("Definition answer"), "{detail}");
    assert!(seen[4].contains("that definition works"), "{detail}");
    let body = ok(&state, &main(""), WRITE_TOKEN).await;
    let root = system_row(&body, 600);
    assert!(
        root["thread"].get("system").is_none(),
        "the surfaced thread kept its stamp: {root}"
    );
    assert!(
        root["thread"]["unread_count"].is_u64(),
        "ordinary again, so it can be waiting on the owner: {root}"
    );
    assert!(
        state
            .store
            .system_thread(&channel, &weekly)
            .await
            .expect("reads")
            .is_some_and(
                |row| row.surfaced_ms.is_some() && row.week.as_deref() == Some("2026-12-21")
            ),
        "the row went with the surfacing"
    );
    // Own-read starts the owner's own reply Done, which is ordinary
    // behaviour for a thread the owner joined. What mustn't have moved
    // is the exchange before it.
    let held = state.store.dismissals(&channel).await.expect("reads");
    for at in [600, 660, 690, 720] {
        assert!(
            !held.contains(&system_id(at)),
            "surfacing greyed {at}: {held:?}"
        );
    }
    // A title re-read can't re-hide it.
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let body = ok(&state, &main(""), WRITE_TOKEN).await;
    assert!(
        system_row(&body, 600)["thread"].get("system").is_none(),
        "{body}"
    );
    let layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(
        layout_ids(&layout).contains(&system_id(600).0),
        "layout still hid a surfaced root: {layout}"
    );
    layout_agrees_with_main(&state, "surfaced").await;
}

#[tokio::test]
async fn a_page_reply_surfaces_the_weekly_thread_even_when_only_its_first_part_lands() {
    // `#3453`, the post path through the route the page actually uses. A
    // page reply goes out as the bot, so no inbound test can surface
    // this — the origin on the post is the only thing that knows. The
    // partial post is the case worth proving here rather than in ops
    // alone, because the route answers 207 for it and a caller reading
    // only the status could think nothing joined anything. The fake can
    // fail a chosen `chat.postMessage`, which is what makes this real.
    let (state, fake, clock, _dir) = slack_system_sequence_deployment("system-page-post").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    let next_week = slack_fake::ts(900, 0);
    fake.with(|fixture| {
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &next_week,
                slack_fake::SELF_USER,
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-28"),
            ));
    });
    fill_system_stage(&state, &clock, &[]).await;
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        !texts(&hidden).iter().any(|t| t.contains("glossary")),
        "both weeks should start hidden: {hidden}"
    );
    let surfaced = |state: &AppState, thread: String| {
        let state = state.clone();
        let channel = channel.clone();
        async move {
            state
                .store
                .system_thread(&channel, &thread)
                .await
                .expect("reads")
                .is_some_and(|row| row.surfaced_ms.is_some())
        }
    };

    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/reply"),
        &serde_json::json!({
            "text": "I have a question about this definition.",
            "thread_id": weekly,
            "idempotency_key": "page-join",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        surfaced(&state, weekly.clone()).await,
        "a page reply didn't surface the thread it joined"
    );
    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        system_row(&main, 600)["thread"].get("system").is_none(),
        "{main}"
    );
    assert!(
        !texts(&main).iter().any(|t| t.contains("2026-12-28")),
        "the other week is still infrastructure: {main}"
    );

    // A long reply whose second part never lands. Its exit skips
    // own-read settling, so nothing else would ever surface this.
    let calls = fake.calls("chat.postMessage");
    fake.with(|fixture| fixture.fail_posts = vec![calls + 2]);
    let long = "The owner has a lot to say about this definition, and the second part of it is not going to land. ".repeat(120);
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/reply"),
        &serde_json::json!({
            "text": long,
            "thread_id": next_week,
            "idempotency_key": "page-partial-join",
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::MULTI_STATUS,
        "the fixture didn't split and fail where it should: {body}"
    );
    assert_eq!(body["posted"], 1, "{body}");
    assert_eq!(body["error"], "partially_posted", "{body}");
    assert!(
        surfaced(&state, next_week).await,
        "a part that landed didn't join the thread"
    );
    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        system_row(&main, 900)["thread"].get("system").is_none(),
        "the partially answered week stayed hidden: {main}"
    );
}

/// Open a live stream through the router. Copied from `tests/live.rs`,
/// whose readers are private to that module: an SSE body never ends, so
/// frames are read incrementally inside a timeout.
async fn open_stream(state: &AppState, uri: &str) -> Body {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {READ_TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers");
    assert_eq!(response.status(), StatusCode::OK, "{uri}");
    response.into_body()
}

/// Read stream frames until `needle` arrives, or fail by timing out.
/// Reading to a known ordinary message behind the system traffic is
/// what lets an absent envelope mean suppressed rather than late.
async fn read_stream_until(body: &mut Body, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .unwrap_or_else(|_| panic!("no {needle:?} within five seconds; so far: {text:?}"))
            .expect("the stream ended first")
            .expect("the frame is readable");
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
    text
}

#[tokio::test]
async fn a_behind_read_publishes_the_answer_to_only_the_subscriber_who_asked_for_it() {
    // `#3453`, live egress from a real Slack read rather than a message
    // handed to the hub. `tests/live.rs` already proves the gate on both
    // streams and the threads event; what it can't prove is that a
    // behind read of this channel classes what it found before it
    // publishes it, which is where a shown summary would pick up an
    // unread count. Nothing here calls `publish` by hand.
    let (state, fake, clock, _dir) = slack_system_sequence_deployment("system-live").await;
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    fill_system_stage(&state, &clock, std::slice::from_ref(&ordinary)).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;

    let mut hidden = open_stream(&state, &path(SLACK_CH, "/stream")).await;
    let mut shown = open_stream(&state, &path(SLACK_CH, "/stream?include_system=true")).await;

    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(720, 0),
                SYSTEM_APP,
                "agent",
                "Definition answer: a gate is the validation run a change passes.",
            ),
        );
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &slack_fake::ts(960, 0),
                "UADA00001",
                "Ada",
                "ordinary after",
            ));
    });
    // Ordinary page reads. Each answers from the copy and reads behind
    // it, and the behind page is what publishes.
    clock.advance(MINUTE);
    ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50&include_system=true"),
        ),
        WRITE_TOKEN,
    )
    .await;
    ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;

    // Messages and threads travel on separate broadcast channels, so
    // their order on one stream isn't promised: read until both have
    // landed, or a summary arriving second proves nothing.
    let mut text = read_stream_until(&mut hidden, "ordinary after").await;
    if !text.contains("event: threads") {
        text.push_str(&read_stream_until(&mut hidden, "event: threads").await);
    }
    assert!(
        !text.contains("Definition answer") && !text.contains("glossary definitions"),
        "system traffic reached a subscriber who didn't ask: {text:?}"
    );
    let mut text = read_stream_until(&mut shown, "ordinary after").await;
    if !text.contains("event: threads") {
        text.push_str(&read_stream_until(&mut shown, "event: threads").await);
    }
    assert!(
        text.contains("Definition answer"),
        "the shown subscriber never got the answer live: {text:?}"
    );
    // The answer arrived marked, and no summary of it carried an unread
    // count — the stamp has to land ahead of the facts for that.
    let payloads: Vec<Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|json| serde_json::from_str(json.trim()).ok())
        .collect();
    let answer = payloads
        .iter()
        .find(|payload| payload["message"]["id"] == system_id(720).0.as_str())
        .unwrap_or_else(|| panic!("no answer event: {text:?}"));
    assert!(
        answer["message"]["thread"]["system"].is_object(),
        "a shown envelope arrived unmarked: {answer}"
    );
    assert!(answer["message"].get("noise").is_none(), "{answer}");
    let mut summaries = 0;
    for payload in &payloads {
        for summary in payload["threads"].as_array().into_iter().flatten() {
            if summary["id"] == weekly.as_str() {
                summaries += 1;
                assert!(summary["system"].is_object(), "{summary}");
                assert!(
                    summary.get("unread_count").is_none(),
                    "a live summary counted infrastructure as unread: {summary}"
                );
            }
        }
    }
    assert!(
        summaries > 0,
        "no threads event arrived, so the summary check proved nothing: {text:?}"
    );
}

// --- `#3453`: the edges a review of slice 1 found, at route level ---

#[tokio::test]
async fn a_dismissal_from_before_classification_doesnt_grey_the_thread_the_owner_joins() {
    // `#3453`. The mark lands before this server has filled a cache or
    // recorded a title, so the route can't know 600 and 720 are
    // infrastructure and quite rightly keeps them. Surfacing mustn't bring
    // them back, while a dismissal made after the owner joins has to stand,
    // including a second dismissal of an envelope that already carried one
    // of the old marks.
    //
    // This fixture has only one system thread, which matters here: after
    // the owner joins, a filter gated on unsurfaced system traffic would
    // skip the case altogether.
    let (state, fake, clock, _dir) = slack_system_sequence_deployment("system-legacy-marks").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    let owner_at = 1_020;
    let main_path = path(SLACK_CH, "/timeline?view=main&limit=50");
    let thread_path = path(
        SLACK_CH,
        &format!("/timeline?view=thread&thread_id={weekly}&limit=50"),
    );

    fn string_ids(value: &Value) -> Vec<String> {
        value
            .as_array()
            .unwrap_or_else(|| panic!("no id list: {value}"))
            .iter()
            .map(|id| id.as_str().expect("an id").to_owned())
            .collect()
    }
    let card = |body: &Value| {
        body["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .find(|thread| thread["id"] == weekly.as_str())
            .unwrap_or_else(|| panic!("no weekly card: {body}"))
            .clone()
    };
    let assert_facts = |facts: &Value, unread: u64, done: u64, root_done: bool| {
        assert_eq!(facts["unread_count"], unread, "{facts}");
        assert_eq!(facts["replies_done"], done, "{facts}");
        assert_eq!(facts["root_done"], root_done, "{facts}");
    };
    let done_bit = |layout: &Value, offset: i64| {
        let at = layout_ids(layout)
            .iter()
            .position(|id| id == &system_id(offset).0)
            .unwrap_or_else(|| panic!("layout holds no {offset}: {layout}"));
        layout_flags(layout)[at] & u64::from(vibe_talk::channel_layout::FLAG_DONE) != 0
    };

    // Slack already holds the exchange. This server hasn't met it.
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(660, 0),
                slack_fake::SELF_USER,
                "vibe-talk",
                "Definition request: what does gate mean here? #glossary https://example.com/docs/gate",
            ),
        );
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(720, 0),
                SYSTEM_APP,
                "agent",
                "Definition answer: a gate is the validation run a change passes.",
            ),
        );
    });
    assert!(
        state
            .store
            .system_threads(&channel)
            .await
            .expect("reads")
            .is_empty(),
        "something classed the thread before the legacy marks"
    );

    // An ordinary main row, an ordinary reply, the weekly root and its
    // answer go in one batch, so all four marks share an instant and the
    // ordinary pair proves the timed filter isn't dropping every old mark.
    let legacy: Vec<String> = [0, 180, 600, 720]
        .iter()
        .map(|at| system_id(*at).0)
        .collect();
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "messages": legacy }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(cleared_ids(&body), legacy, "{body}");
    let marks = state.store.dismissal_marks(&channel).await.expect("reads");
    let legacy_at = marks[0].at_ms;
    assert!(
        marks.iter().all(|mark| mark.at_ms == legacy_at),
        "{marks:?}"
    );

    // The store stamps marks and surfacings with real time, while
    // `fill_system_stage` moves only the cache's manual clock. Wait for the
    // real clock to pass the mark rather than guessing at a sleep.
    while vibe_talk::store::now_ms() <= legacy_at {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // Now the server meets the thread. The internal fill classes nothing;
    // the HTTP read records the title, as in the sequence test.
    fill_system_stage(&state, &clock, &[ordinary, weekly.clone()]).await;
    let hidden = ok(&state, &main_path, WRITE_TOKEN).await;
    assert!(
        !texts(&hidden).iter().any(|t| t.contains("glossary")),
        "{hidden}"
    );
    let row = state
        .store
        .system_thread(&channel, &weekly)
        .await
        .expect("reads")
        .expect("the title was recorded");
    assert!(row.surfaced_ms.is_none(), "{row:?}");

    // The owner joins in Slack, and the unflagged thread read is the read
    // that surfaces the thread and answers with it.
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(owner_at, 0),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "Thanks, that definition works for me.",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let detail = ok(&state, &thread_path, WRITE_TOKEN).await;
    assert_eq!(texts(&detail).len(), 4, "{detail}");
    // Own-read starts the owner's reply Done. Nothing else is greyed,
    // though both legacy marks are still in the store.
    assert_eq!(
        string_ids(&detail["dismissed"]),
        [system_id(owner_at).0],
        "{detail}"
    );

    let rows = state.store.system_threads(&channel).await.expect("reads");
    assert_eq!(
        rows.len(),
        1,
        "surfaced-only, or a gate could hide this: {rows:?}"
    );
    let surfaced_ms = rows[0].surfaced_ms.expect("the owner joined");
    assert!(surfaced_ms > legacy_at, "{rows:?}");

    // Fresh reads for the counts, because the surfacing response counts
    // thread facts before it settles own-read. Replies are 660, 720 and
    // the owner's: two unread, one done, and the root isn't done.
    let main = ok(&state, &main_path, WRITE_TOKEN).await;
    assert_eq!(string_ids(&main["dismissed"]), [system_id(0).0], "{main}");
    // 720 isn't a main row, so only the cache can place it for this list.
    assert_eq!(
        string_ids(&main["reply_dismissals"]["messages"]),
        [system_id(owner_at).0, system_id(180).0, system_id(0).0],
        "{main}"
    );
    let root = system_row(&main, 600);
    assert!(root["thread"].get("system").is_none(), "{root}");
    assert_facts(&root["thread"], 2, 1, false);

    let threads = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let weekly_card = card(&threads);
    assert!(weekly_card.get("system").is_none(), "{weekly_card}");
    assert_facts(&weekly_card, 2, 1, false);

    // `/messages` goes through `dismissed_within`, not the timeline's
    // read state, so it wants its own check.
    let messages = ok(&state, &path(SLACK_CH, "/messages?limit=50"), WRITE_TOKEN).await;
    let dismissed = string_ids(&messages["dismissed"]);
    for at in [600, 720] {
        assert!(!dismissed.contains(&system_id(at).0), "{at}: {messages}");
    }
    assert!(dismissed.contains(&system_id(0).0), "{messages}");

    let layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(!done_bit(&layout, 600), "{layout}");
    // The positive control in the same answer: the bit does work.
    assert!(done_bit(&layout, 0), "{layout}");

    // A different envelope, dismissed now that the thread is ordinary.
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "messages": [system_id(660).0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    let main = ok(&state, &main_path, WRITE_TOKEN).await;
    assert_eq!(
        string_ids(&main["reply_dismissals"]["messages"]),
        [
            system_id(owner_at).0,
            system_id(660).0,
            system_id(180).0,
            system_id(0).0
        ],
        "a post-surfacing mark didn't stand, or a legacy one joined it: {main}"
    );
    assert_facts(&system_row(&main, 600)["thread"], 1, 2, false);

    // The trap. A repeated dismissal doesn't move `at_ms` in either
    // backend, so without renewal this route would report success and
    // every later read would show the root and answer unread again. The
    // count in the response can't catch that; the reads below can.
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "messages": [system_id(600).0, system_id(720).0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2, "{body}");
    let marks = state.store.dismissal_marks(&channel).await.expect("reads");
    for at in [600, 720] {
        let mark = marks
            .iter()
            .find(|mark| mark.message == system_id(at))
            .unwrap_or_else(|| panic!("no mark for {at}: {marks:?}"));
        assert!(
            mark.at_ms > surfaced_ms,
            "{at} kept its legacy instant: {mark:?}"
        );
    }

    let detail = ok(&state, &thread_path, WRITE_TOKEN).await;
    assert_eq!(
        string_ids(&detail["dismissed"]),
        [
            system_id(owner_at).0,
            system_id(720).0,
            system_id(660).0,
            system_id(600).0
        ],
        "{detail}"
    );
    let main = ok(&state, &main_path, WRITE_TOKEN).await;
    assert_eq!(
        string_ids(&main["dismissed"]),
        [system_id(600).0, system_id(0).0],
        "{main}"
    );
    assert_eq!(
        string_ids(&main["reply_dismissals"]["messages"]),
        [
            system_id(owner_at).0,
            system_id(720).0,
            system_id(660).0,
            system_id(600).0,
            system_id(180).0,
            system_id(0).0
        ],
        "{main}"
    );
    assert_facts(&system_row(&main, 600)["thread"], 0, 3, true);
    let threads = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_facts(&card(&threads), 0, 3, true);
    let layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(done_bit(&layout, 600), "{layout}");
}

#[tokio::test]
async fn a_transcript_day_hides_a_sent_system_message_until_asked() {
    // `#3453`. The transcript fixture fills nothing before it returns, so
    // this test can give its trace a weekly neighbour first and leave every
    // shared count alone. The coordinator's v2 entry names the definition
    // answer it sent, at 690 between the two entries, which is what makes
    // the shown answer prove time ordering rather than appending. The
    // ordinary "message 1" reference stays as the control.
    let (state, fake, clock, _dir) = slack_transcript_deployment("transcript-system-sent").await;
    let weekly = slack_fake::ts(300, 0);
    fake.with(|fixture| {
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &weekly,
                "UVIBETALK",
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ));
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(690, 0),
                "ULIAISON1",
                "liaison-bot",
                "definition answer",
            ),
        );
        // Replies stand in insertion order here: 660, then the v2 entry at 720.
        let entry = &mut fixture
            .replies
            .get_mut(&(SLACK_CH.to_owned(), slack_fake::ts(600, 0)))
            .expect("the trace replies")[1];
        entry["metadata"]["event_payload"]["sent"]
            .as_array_mut()
            .expect("v2 sent references")
            .push(serde_json::json!({
                "thread": weekly,
                "msg": slack_fake::ts(690, 0),
                "ts": slack_fake::ts(690, 0),
                "chars": 17,
            }));
    });

    // Internal reads fill the copy without classifying it, and the HTTP
    // Main read records the weekly title. The day route classes its own
    // page only, so an unrecorded title wouldn't test the filter at all.
    clock.advance(MINUTE);
    in_band(&state, SLACK_CH, ask(TimelineView::Main, 50)).await;
    in_band(
        &state,
        SLACK_CH,
        vibe_talk::threads::TimelineRequest {
            thread_id: Some(weekly.clone()),
            ..ask(TimelineView::Thread, 50)
        },
    )
    .await;
    filled(&state).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;

    // Guards, so a missing answer below means filtering rather than setup.
    let channel = ChannelId(SLACK_CH.to_owned());
    assert!(
        state
            .store
            .system_thread(&channel, &weekly)
            .await
            .expect("reads")
            .is_some(),
        "the Main read didn't record the weekly title"
    );
    assert!(
        state
            .message_cache
            .held_message(&channel, &system_id(690))
            .await
            .is_some(),
        "the copy doesn't hold the definition answer"
    );

    let root_a = slack_fake::ts(600, 0);
    let day = |query: &str| format!("/api/v1/transcripts/{SLACK_CH}/{root_a}?limit=50{query}");
    let hidden = day_window(&state, &day(""), &root_a, 50).await;
    settled(&state).await;
    for body in [
        hidden,
        ok(&state, &day("&include_system=false"), WRITE_TOKEN).await,
    ] {
        assert_eq!(
            texts(&body),
            [
                "message 1",
                "liaison main session trace, 2026-11-18 ET",
                "thinking about the cache",
                "still thinking",
            ],
            "{body}"
        );
        assert_eq!(body["returned"], 4, "{body}");
    }

    let shown = ok(&state, &day("&include_system=true"), WRITE_TOKEN).await;
    assert_eq!(
        texts(&shown),
        [
            "message 1",
            "liaison main session trace, 2026-11-18 ET",
            "thinking about the cache",
            "definition answer",
            "still thinking",
        ],
        "shown, the answer stands where it happened: {shown}"
    );
    assert_eq!(shown["returned"], 5, "{shown}");
    let answer = &shown["messages"][3];
    assert_eq!(answer["id"], system_id(690).0.as_str(), "{shown}");
    assert_eq!(answer["sent_vestigial"], true, "{shown}");
    assert_eq!(answer["thread"]["id"], weekly.as_str(), "{shown}");
    assert_eq!(
        answer["thread"]["system"],
        serde_json::json!({"kind": "glossary_definitions", "source": "title"}),
        "{shown}"
    );
    assert!(answer["thread"].get("class").is_none(), "{shown}");
    assert_eq!(shown["messages"][0]["sent_vestigial"], true, "{shown}");
    assert!(
        shown["messages"][0]["thread"].get("system").is_none(),
        "the ordinary sent message took a stamp: {shown}"
    );
}

/// One transcript day, taken past classification pending when the copy
/// answered dated. Only the landed read can give a real 404, and the
/// pending answer must carry nothing while it waits.
async fn transcript_day_settled(state: &AppState, uri: &str, thread: &str) -> (StatusCode, Value) {
    let (status, body) = call(state, uri, WRITE_TOKEN).await;
    if status != StatusCode::OK || body["classification_pending"] != true {
        return (status, body);
    }
    assert_eq!(body["messages"], serde_json::json!([]), "{body}");
    assert_eq!(body["threads"], serde_json::json!([]), "{body}");
    landed(
        state,
        &RefreshKey::timeline(
            ChannelId(SLACK_CH.to_owned()),
            TimelineView::Thread,
            Some(thread),
            50,
        ),
        None,
    )
    .await;
    call(state, uri, WRITE_TOKEN).await
}

#[tokio::test]
async fn a_thread_with_both_rows_is_system_until_the_owner_joins_it() {
    // `#3453`. A root edited between the two fixed titles, or a
    // trace-classed reply in the weekly thread, leaves both rows standing.
    // Transcripts leave every view, so without the veto nothing would show
    // this thread and the owner joining couldn't bring it back. Threads
    // with `include_system=true` is the decisive check for that reason.
    let (state, fake, clock, _dir) =
        slack_system_sequence_deployment("system-transcript-veto").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(660, 0),
                slack_fake::SELF_USER,
                "vibe-talk",
                "Definition request: what does gate mean here?",
            ),
        );
        // Real trace metadata, so Slack classes the answer at ingest and the
        // copy carries that class. The day route then has to clear a carried
        // class rather than merely finding nothing there.
        let mut answer = slack_fake::profiled(
            &slack_fake::ts(720, 0),
            SYSTEM_APP,
            "agent",
            "Definition answer: a gate is the validation run a change passes.",
        );
        answer["metadata"] = trace_meta("entry", "2026-12-21");
        slack_fake::add_reply_message(fixture, SLACK_CH, &weekly, answer);
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        state
            .store
            .system_thread(&channel, &weekly)
            .await
            .expect("reads")
            .is_some(),
        "the title wasn't recorded"
    );

    // Classification won't record this beside a known system row, which is
    // why the both-rows state has to be seeded in the store. The ghost trace
    // is the index control: the index reads only the store.
    for (thread, agent) in [(weekly.as_str(), "liaison"), ("ghost-trace", "tracebot")] {
        state
            .store
            .set_thread_class(
                &channel,
                thread,
                &vibe_talk::transcripts::ThreadClass {
                    agent: agent.to_owned(),
                    team: None,
                    day: "2026-12-21".to_owned(),
                    source: vibe_talk::transcripts::ClassSource::Metadata,
                },
            )
            .await
            .expect("the transcript row is stored");
    }
    assert!(state
        .store
        .thread_class(&channel, &weekly)
        .await
        .expect("reads")
        .is_some());

    let index_ids = |body: &Value| -> Vec<String> {
        body["transcripts"]
            .as_array()
            .expect("transcripts")
            .iter()
            .map(|row| row["thread_id"].as_str().expect("an id").to_owned())
            .collect()
    };
    let card = |body: &Value| {
        body["threads"]
            .as_array()
            .expect("threads")
            .iter()
            .find(|thread| thread["id"] == weekly.as_str())
            .unwrap_or_else(|| panic!("no weekly card: {body}"))
            .clone()
    };
    let day = format!("/api/v1/transcripts/{SLACK_CH}/{weekly}?limit=50");

    let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert_eq!(index_ids(&index), ["ghost-trace"], "{index}");
    let (status, body) = transcript_day_settled(&state, &day, &weekly).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(!thread_ids(&hidden).contains(&weekly), "{hidden}");
    assert!(thread_ids(&hidden).contains(&ordinary), "{hidden}");
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    let weekly_card = card(&shown);
    assert_eq!(
        weekly_card["system"],
        serde_json::json!({"kind": "glossary_definitions", "source": "title"}),
        "{weekly_card}"
    );
    assert!(weekly_card.get("class").is_none(), "{weekly_card}");
    assert!(weekly_card["root"].is_object(), "{weekly_card}");
    assert!(
        weekly_card["root"]["thread"].get("class").is_none(),
        "{weekly_card}"
    );

    // A deep link gets the system notice, never the transcript one.
    let thread = |flag: &str| {
        path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50{flag}"),
        )
    };
    let detail = ok(&state, &thread(""), WRITE_TOKEN).await;
    assert!(texts(&detail).is_empty(), "{detail}");
    assert!(
        detail["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Show system messages")),
        "{detail}"
    );

    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(1020, 0),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "Thanks, that definition works for me.",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;

    // The thread read meets the owner reply and surfaces it in that answer,
    // so the whole exchange comes back ordinary.
    let detail = ok(&state, &thread(""), WRITE_TOKEN).await;
    assert_eq!(
        texts(&detail),
        [
            title.as_str(),
            "Definition request: what does gate mean here?",
            "Definition answer: a gate is the validation run a change passes.",
            "Thanks, that definition works for me.",
        ],
        "{detail}"
    );
    assert!(
        detail["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|message| {
                message["thread"].get("class").is_none()
                    && message["thread"].get("system").is_none()
            }),
        "a class survived surfacing: {detail}"
    );
    let threads = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let weekly_card = card(&threads);
    assert!(weekly_card.get("class").is_none(), "{weekly_card}");
    assert!(weekly_card.get("system").is_none(), "{weekly_card}");
    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        system_row(&main, 600)["thread"]["unread_count"].is_u64(),
        "{main}"
    );

    // Surfacing doesn't resurrect the transcript, and the stored row stays.
    let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert_eq!(index_ids(&index), ["ghost-trace"], "{index}");
    let (status, body) = transcript_day_settled(&state, &day, &weekly).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        state
            .store
            .thread_class(&channel, &weekly)
            .await
            .expect("reads")
            .is_some(),
        "the stored transcript row should stay"
    );
    assert!(state
        .store
        .system_thread(&channel, &weekly)
        .await
        .expect("reads")
        .is_some_and(|row| row.surfaced_ms.is_some()));
}

/// The sequence fixture with `replies` already in its weekly thread, filled
/// through internal reads alone. The root's title stands in the copy and
/// nothing has classed it, which is the precondition the held-root tests
/// want, so it's asserted here rather than assumed.
async fn held_system_deployment(
    tag: &str,
    replies: &[(i64, &str, String)],
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let (state, fake, clock, dir) = slack_system_sequence_deployment(tag).await;
    let weekly = slack_fake::ts(600, 0);
    fake.with(|fixture| {
        for (at, author, text) in replies {
            let display = if *author == SYSTEM_OWNER {
                "Ada Lovelace"
            } else if *author == slack_fake::SELF_USER {
                "vibe-talk"
            } else {
                "agent"
            };
            slack_fake::add_reply_message(
                fixture,
                SLACK_CH,
                &weekly,
                slack_fake::profiled(&slack_fake::ts(*at, 0), author, display, text),
            );
        }
    });
    fill_system_stage(&state, &clock, &[slack_fake::ts(60, 0), weekly.clone()]).await;
    assert!(
        stored_system(&state, &weekly).await.is_none(),
        "the internal fill classed the weekly thread"
    );
    (state, fake, clock, dir)
}

async fn stored_system(
    state: &AppState,
    thread: &str,
) -> Option<vibe_talk::store::SystemThreadRow> {
    state
        .store
        .system_thread(&ChannelId(SLACK_CH.to_owned()), thread)
        .await
        .expect("reads")
}

async fn stored_transcript(
    state: &AppState,
    thread: &str,
) -> Option<vibe_talk::transcripts::ThreadClass> {
    state
        .store
        .thread_class(&ChannelId(SLACK_CH.to_owned()), thread)
        .await
        .expect("reads")
}

/// A trace already standing in the copy, which nothing has recorded yet:
/// an ordinary thread at 60, twenty-five trace entries from 660, and an
/// ordinary message after them, with the trace newest by activity. The
/// delta review's probes found this shape answering differently depending
/// on which surface the owner opened first, because every transcript
/// fixture before them seeded or recorded the class first.
///
/// The root's text isn't the fixed trace title, and that matters more than
/// it looks. Real metadata classes the root and every entry at ingest, so
/// the copy carries the class either way, but a root still wearing its
/// title would also arrive as a title candidate and class the thread
/// whatever the carried evidence did. Renaming it leaves the class the
/// rows carry as the only evidence there is. Twenty-five entries serve
/// every surface from one fixture, since they're past the twenty replies
/// All carries of a thread as well as past the ordinary thread's activity.
///
/// Internal reads fill the copy and the store is asserted empty afterwards,
/// rather than assumed to be. Slack refuses from then on, so an answer
/// below is the copy's and no read behind it can record the class
/// mid-request. `stored: false` swaps the store out before the fill, which
/// is the deployment that could never heal at all.
async fn held_transcript_deployment(
    tag: &str,
    stored: bool,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let mut fixture = slack_fake::FakeState::default();
    let mut root = slack_fake::profiled(
        &slack_fake::ts(600, 0),
        "ULIAISON1",
        "liaison-bot",
        "liaison's day, renamed",
    );
    root["metadata"] = trace_meta("root", "2026-11-18");
    fixture.history.insert(
        SLACK_CH.to_owned(),
        vec![
            slack_fake::profiled(&slack_fake::ts(0, 0), "UADA00001", "Ada", "ordinary before"),
            slack_fake::profiled(&slack_fake::ts(60, 0), "UADA00001", "Ada", "ordinary root"),
            root,
            slack_fake::profiled(
                &slack_fake::ts(3000, 0),
                "UADA00001",
                "Ada",
                "ordinary after",
            ),
        ],
    );
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &slack_fake::ts(60, 0),
        slack_fake::profiled(
            &slack_fake::ts(120, 0),
            "UADA00001",
            "Ada",
            "ordinary reply",
        ),
    );
    for n in 0..25 {
        let mut entry = slack_fake::profiled(
            &slack_fake::ts(660 + n * 60, 0),
            "ULIAISON1",
            "liaison-bot",
            &format!("thinking {n}"),
        );
        entry["metadata"] = trace_meta("entry", "2026-11-18");
        slack_fake::add_reply_message(&mut fixture, SLACK_CH, &slack_fake::ts(600, 0), entry);
    }
    let (mut state, fake, clock, dir) = slack_sequence_deployment_with(tag, fixture).await;
    if !stored {
        state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    }
    fill_system_stage(
        &state,
        &clock,
        &[slack_fake::ts(60, 0), slack_fake::ts(600, 0)],
    )
    .await;
    // Guards, so a hidden trace below means the resolver saw the class the
    // copy carries rather than the copy never holding it, and a recorded
    // one afterwards means the read under test really was first sight.
    let held = state
        .message_cache
        .held_message(&ChannelId(SLACK_CH.to_owned()), &system_id(600))
        .await
        .expect("the copy holds the trace root");
    assert_eq!(held.content, "liaison's day, renamed", "{held:?}");
    assert!(
        held.thread
            .as_ref()
            .is_some_and(|thread| thread.class.is_some()),
        "the copy's root carries no class: {held:?}"
    );
    if stored {
        assert!(
            stored_transcript(&state, &slack_fake::ts(600, 0))
                .await
                .is_none(),
            "the internal fill recorded the trace"
        );
    }
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    (state, fake, clock, dir)
}

/// Twenty-five agent answers, from 660 to 2100. That's past the layout's
/// `limit + 2` rows and past the twenty replies Slack's All carries of a
/// thread, so both windows leave the root out.
fn many_definition_answers() -> Vec<(i64, &'static str, String)> {
    (0..25)
        .map(|n| (660 + n * 60, SYSTEM_APP, format!("definition answer {n}")))
        .collect()
}

#[tokio::test]
async fn a_layout_below_its_root_classes_a_title_only_thread_and_records_nothing() {
    // `#3453`. The newest stretch a layout reads doesn't reach a root
    // twenty-five replies below it, and no store row names the thread, so
    // only looking the held root up can class these entries. Slack replies
    // carry a root id and the thread record names the root too, so this
    // doesn't isolate which of the two the lookup used.
    let replies = many_definition_answers();
    let (state, fake, _clock, _dir) = held_system_deployment("system-held-layout", &replies).await;
    let weekly = slack_fake::ts(600, 0);
    let before = slack_calls(&fake);

    let hidden = ok(&state, &layout_path(&weekly, "?limit=1"), READ_TOKEN).await;
    assert_eq!(hidden["entries"], serde_json::json!([]), "{hidden}");
    assert!(hidden["total"].is_null(), "{hidden}");
    assert!(stored_system(&state, &weekly).await.is_none());

    // Hidden and shown can share one deployment honestly, because layout
    // records nothing whichever token asks.
    let shown = ok(
        &state,
        &layout_path(&weekly, "?limit=1&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        shown["entries"].as_array().expect("entries").len(),
        1,
        "{shown}"
    );
    assert_eq!(
        shown["entries"][0]["id"],
        system_id(2100).0.as_str(),
        "{shown}"
    );
    assert_eq!(shown["total"], 25, "{shown}");
    assert_eq!(shown["more_before"], true, "{shown}");
    assert!(
        stored_system(&state, &weekly).await.is_none(),
        "a layout read of the copy wrote a sticky row"
    );
    assert_eq!(slack_calls(&fake), before, "the layout read Slack");
}

#[tokio::test]
async fn around_a_reply_older_than_all_carries_classes_it_from_its_held_root() {
    // `#3453`. Flat anchors a reply on its root and rides the thread's
    // newest twenty replies along, so the oldest of twenty-five is the one
    // target that comes back alone. Main wouldn't prove anything here,
    // since it holds no ordinary replies either. Around does record, which
    // is why the two flags get a deployment each: a shown call beside the
    // hidden one could pass through the row that call wrote.
    async fn around_oldest(
        tag: &str,
        flag: &str,
    ) -> (Value, Option<vibe_talk::store::SystemThreadRow>) {
        let replies = many_definition_answers();
        let (state, fake, _clock, _dir) = held_system_deployment(tag, &replies).await;
        // Slack refuses from here, so a read behind the answer can't record
        // the title mid-request and let the route pass through the store.
        rate_limit(&fake, "conversations.history");
        rate_limit(&fake, "conversations.replies");
        let body = ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=flat&around={}&below=1&above=1{flag}",
                    system_id(660).0
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
        let row = stored_system(&state, &slack_fake::ts(600, 0)).await;
        (body, row)
    }

    let (hidden, row) = around_oldest("system-held-around-hidden", "").await;
    assert_eq!(hidden["around"]["held"], false, "{hidden}");
    assert_eq!(hidden["around"]["more_below"], true, "{hidden}");
    assert_eq!(hidden["around"]["more_above"], true, "{hidden}");
    assert!(
        hidden["around"].get("replies_left_out").is_none(),
        "{hidden}"
    );
    assert!(texts(&hidden).is_empty(), "unheld in full: {hidden}");
    // The ordinary thread at 60 is still there, and the recount above the
    // replacement made this from the threads the view may see. Answering
    // `false` here put it beside a channel summary counting that thread,
    // while keeping it confirms nothing about the one being hidden.
    assert_eq!(
        hidden["has_threads"], true,
        "hiding the target took the ordinary threads with it: {hidden}"
    );
    // The recorded row is what keeps this from passing vacuously. A target
    // the copy didn't hold would have classed nothing, and a bare reply
    // can't have produced that week.
    let row = row.expect("the held root was recorded");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert_eq!(row.root_message_id, Some(system_id(600)), "{row:?}");
    assert_eq!(row.system.source, "title", "{row:?}");
    assert!(row.surfaced_ms.is_none(), "{row:?}");

    let (shown, row) = around_oldest("system-held-around-shown", "&include_system=true").await;
    assert_eq!(
        texts(&shown),
        ["definition answer 0"],
        "the reply alone, its root nowhere in the window: {shown}"
    );
    assert_eq!(shown["around"]["held"], true, "{shown}");
    assert_eq!(
        shown["around"]["target"],
        system_id(660).0.as_str(),
        "{shown}"
    );
    let answer = system_row(&shown, 660);
    assert_eq!(
        answer["thread"]["system"]["kind"], "glossary_definitions",
        "{answer}"
    );
    assert_eq!(answer["thread"]["system"]["source"], "title", "{answer}");
    assert!(row.is_some_and(|row| row.surfaced_ms.is_none()));
}

#[tokio::test]
async fn a_main_page_surfaces_an_owner_reply_it_doesnt_hold_and_detail_agrees() {
    // `#3470`. The server was down while the owner joined and agent
    // traffic followed, so a detail page of two holds neither the root
    // nor the owner's words, and a Main page holds roots alone. The
    // resolved classifier re-derives surfacing from the held replies, so
    // Main itself surfaces the thread on its way through rather than
    // hiding it until somebody opens the detail.
    let replies = vec![
        (660, SYSTEM_OWNER, "the owner joined early".to_owned()),
        (720, SYSTEM_APP, "agent traffic 0".to_owned()),
        (780, SYSTEM_APP, "agent traffic 1".to_owned()),
        (840, SYSTEM_APP, "agent traffic 2".to_owned()),
        (900, SYSTEM_APP, "agent traffic 3".to_owned()),
    ];
    let (state, _fake, _clock, _dir) = held_system_deployment("system-held-detail", &replies).await;
    let weekly = slack_fake::ts(600, 0);

    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let root = system_row(&main, 600);
    assert!(
        root["thread"].get("system").is_none(),
        "Main didn't surface a held owner reply: {main}"
    );
    assert!(root["thread"]["unread_count"].is_u64(), "{root}");
    let row = stored_system(&state, &weekly)
        .await
        .expect("the title landed");
    assert!(
        row.surfaced_ms.is_some(),
        "the held reply didn't surface it: {row:?}"
    );
    layout_agrees_with_main(&state, "held surfacing").await;

    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=2"),
        ),
        WRITE_TOKEN,
    )
    .await;
    // Without the held check this clears the rows, the cursor and the
    // summary together and leaves the toggle notice instead.
    assert_eq!(
        texts(&detail),
        ["agent traffic 2", "agent traffic 3"],
        "the owner's words aren't on this page: {detail}"
    );
    assert!(detail["notice"].is_null(), "{detail}");
    assert_eq!(detail["has_more"], true, "{detail}");
    assert!(
        detail["next_before"].is_string(),
        "the way back stands: {detail}"
    );
    assert!(
        system_row(&detail, 900)["thread"].get("system").is_none(),
        "the page wasn't restamped after surfacing: {detail}"
    );
    let row = stored_system(&state, &weekly)
        .await
        .expect("the row stands");
    assert!(
        row.surfaced_ms.is_some(),
        "the held reply didn't surface it: {row:?}"
    );
}

#[tokio::test]
async fn cache_counts_and_sentences_follow_the_view_while_cursors_stay_raw() {
    // `#3470`. The weekly thread is the channel's only thread and All
    // would cut it at twenty replies, so every count the copy makes has
    // something hidden to describe: Main and its older step, All's notice,
    // the thread list and around. Slack refuses after the fill, which
    // keeps each answer the copy's, and the flags get a deployment each
    // because these reads record.
    async fn only_weekly(tag: &str, flag: &str) -> (Value, Value, Value, Value, Value) {
        let (state, fake, clock, _dir) = slack_system_sequence_deployment(tag).await;
        let weekly = slack_fake::ts(600, 0);
        fake.with(|fixture| {
            fixture
                .replies
                .remove(&(SLACK_CH.to_owned(), slack_fake::ts(60, 0)));
            for message in fixture.history.get_mut(SLACK_CH).expect("history") {
                if message["ts"] == slack_fake::ts(60, 0) {
                    let message = message.as_object_mut().expect("a message");
                    message.remove("thread_ts");
                    message.remove("reply_count");
                    message.remove("latest_reply");
                }
            }
            for (at, author, text) in many_definition_answers() {
                slack_fake::add_reply_message(
                    fixture,
                    SLACK_CH,
                    &weekly,
                    slack_fake::profiled(&slack_fake::ts(at, 0), author, "agent", &text),
                );
            }
        });
        fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
        assert!(
            stored_system(&state, &weekly).await.is_none(),
            "the internal fill classed the weekly thread"
        );
        rate_limit(&fake, "conversations.history");
        rate_limit(&fake, "conversations.replies");
        let get = |query: String| {
            let state = &state;
            async move { ok(state, &path(SLACK_CH, &query), WRITE_TOKEN).await }
        };
        let main = get(format!("/timeline?view=main&limit=1{flag}")).await;
        let cursor = main["next_before"]
            .as_str()
            .unwrap_or_else(|| panic!("a way back from a page this view emptied: {main}"))
            .to_owned();
        let older = get(format!(
            "/timeline?view=main&limit=1&reason=older&before={}{flag}",
            url_encode(&cursor)
        ))
        .await;
        let flat = get(format!("/timeline?view=flat&limit=50{flag}")).await;
        let threads = get(format!("/timeline?view=threads&limit=50{flag}")).await;
        let around = get(format!(
            "/timeline?view=main&around={}&below=1&above=1{flag}",
            system_id(0).0
        ))
        .await;
        (main, older, flat, threads, around)
    }

    let (main, older, flat, threads, around) = only_weekly("system-counts-hidden", "").await;
    assert!(texts(&main).is_empty(), "the weekly root alone: {main}");
    assert_eq!(main["has_threads"], false, "{main}");
    assert_eq!(
        texts(&older),
        ["ordinary root"],
        "the raw cursor still walked back: {older}"
    );
    assert_eq!(older["has_threads"], false, "{older}");
    assert_eq!(texts(&flat), ["ordinary before", "ordinary root"], "{flat}");
    assert!(
        flat["notice"].is_null(),
        "All counted a thread it didn't show: {flat}"
    );
    assert!(
        !flat["refresh_failed"]
            .as_str()
            .unwrap_or_default()
            .contains("thread"),
        "{flat}"
    );
    assert_eq!(flat["has_threads"], false, "{flat}");
    assert_eq!(threads["threads"], serde_json::json!([]), "{threads}");
    assert_eq!(threads["has_threads"], false, "{threads}");
    assert_eq!(around["around"]["held"], true, "{around}");
    assert_eq!(around["has_threads"], false, "{around}");

    let flag = "&include_system=true";
    let (main, older, flat, threads, around) = only_weekly("system-counts-shown", flag).await;
    assert_eq!(
        texts(&main),
        [vibe_talk::system_threads::glossary_definition_title(
            "2026-12-21"
        )],
        "{main}"
    );
    for body in [&main, &older, &flat, &threads, &around] {
        assert_eq!(body["has_threads"], true, "{body}");
    }
    assert_eq!(texts(&older), ["ordinary root"], "{older}");
    assert_eq!(
        flat["notice"],
        "Some threads' replies are not in All: 1 thread here has more than 20 \
         replies, and All brings the newest 20 of each; open a thread to \
         read all of it.",
        "{flat}"
    );
    assert_eq!(
        threads["threads"].as_array().expect("threads").len(),
        1,
        "{threads}"
    );
}

#[tokio::test]
async fn a_message_looked_up_by_id_classes_from_its_held_root_without_a_flag() {
    // `#3453`. The lookup takes no system flag at all, and Slack's pinned
    // read returns that one reply without its root, so whatever classes the
    // answer came from the copy. An explicit ask stays readable; it just
    // doesn't read as ordinary.
    async fn lookup(state: &AppState, at: i64, thread: &str) -> Value {
        ok(
            state,
            &path(
                SLACK_CH,
                &format!("/messages/{}?thread_id={thread}", system_id(at).0),
            ),
            WRITE_TOKEN,
        )
        .await
    }
    let weekly = slack_fake::ts(600, 0);

    let replies = vec![
        (660, slack_fake::SELF_USER, "definition request".to_owned()),
        (720, SYSTEM_APP, "definition answer".to_owned()),
    ];
    let (state, _fake, _clock, _dir) = held_system_deployment("system-lookup", &replies).await;
    let answer = lookup(&state, 720, &weekly).await;
    assert_eq!(
        answer["message"]["content"], "definition answer",
        "{answer}"
    );
    assert_eq!(
        answer["message"]["thread"]["id"],
        weekly.as_str(),
        "{answer}"
    );
    assert_eq!(answer["message"]["thread"]["is_root"], false, "{answer}");
    assert_eq!(
        answer["message"]["thread"]["system"]["kind"], "glossary_definitions",
        "{answer}"
    );
    assert_eq!(
        answer["message"]["thread"]["system"]["source"], "title",
        "{answer}"
    );
    let row = stored_system(&state, &weekly).await.expect("recorded");
    assert_eq!(row.root_message_id, Some(system_id(600)), "{row:?}");
    assert!(row.surfaced_ms.is_none(), "{row:?}");

    // The ordinary reply beside it, so the stamp means the class and not
    // the route.
    let ordinary = lookup(&state, 180, &slack_fake::ts(60, 0)).await;
    assert_eq!(
        ordinary["message"]["content"], "ordinary reply",
        "{ordinary}"
    );
    assert!(
        ordinary["message"]["thread"].get("system").is_none(),
        "{ordinary}"
    );
    assert!(stored_system(&state, &slack_fake::ts(60, 0))
        .await
        .is_none());

    // A fresh copy, where the lookup is the first HTTP read to meet the
    // owner's reply. The same call records the thread and surfaces it, in
    // that order, and the answer comes back ordinary rather than stamped.
    let replies = vec![
        (660, slack_fake::SELF_USER, "definition request".to_owned()),
        (720, SYSTEM_OWNER, "the owner answered this one".to_owned()),
    ];
    let (state, _fake, _clock, _dir) =
        held_system_deployment("system-lookup-owner", &replies).await;
    let answer = lookup(&state, 720, &weekly).await;
    assert_eq!(
        answer["message"]["content"], "the owner answered this one",
        "{answer}"
    );
    assert!(
        answer["message"]["thread"].get("system").is_none(),
        "the owner joined it, so it's ordinary: {answer}"
    );
    let row = stored_system(&state, &weekly)
        .await
        .expect("the row stands");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert!(row.surfaced_ms.is_some(), "{row:?}");
}

#[tokio::test]
async fn a_title_only_thread_detail_below_its_root_still_classes_from_the_copy() {
    // `#3453`. The detail test above had Main record the title first, and
    // this is the same page without that favour: no store row, and a page
    // of two that holds neither the root nor a summary. Around and layout
    // look the held root up for exactly this shape, so detail has to as
    // well, or a deep link at a small limit reads infrastructure as
    // ordinary traffic.
    async fn detail(
        tag: &str,
        owner_joined: bool,
    ) -> (Value, Option<vibe_talk::store::SystemThreadRow>) {
        let first = if owner_joined {
            (660, SYSTEM_OWNER, "the owner joined early".to_owned())
        } else {
            (660, SYSTEM_APP, "agent traffic before".to_owned())
        };
        let mut replies = vec![first];
        replies.extend((0..4).map(|n| (720 + n * 60, SYSTEM_APP, format!("agent traffic {n}"))));
        let (state, fake, _clock, _dir) = held_system_deployment(tag, &replies).await;
        // Slack refuses from here. Without this the read behind the answer
        // races the route's own classification and sometimes records the
        // title first, which would hide the case in a busy suite.
        rate_limit(&fake, "conversations.history");
        rate_limit(&fake, "conversations.replies");
        let weekly = slack_fake::ts(600, 0);
        let body = ok(
            &state,
            &path(
                SLACK_CH,
                &format!("/timeline?view=thread&thread_id={weekly}&limit=2"),
            ),
            WRITE_TOKEN,
        )
        .await;
        let row = stored_system(&state, &weekly).await;
        (body, row)
    }

    let (quiet, row) = detail("system-held-detail-quiet", false).await;
    assert!(
        texts(&quiet).is_empty(),
        "a title-only thread leaked below its root: {quiet}"
    );
    assert!(
        quiet["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Show system messages")),
        "{quiet}"
    );
    assert_eq!(quiet["has_more"], false, "{quiet}");
    let row = row.expect("the held root was recorded");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert!(row.surfaced_ms.is_none(), "{row:?}");

    // With the owner's reply on the same held stretch, the check that
    // surfaces a known system thread has a thread to ask about.
    let (joined, row) = detail("system-held-detail-joined", true).await;
    assert_eq!(
        texts(&joined),
        ["agent traffic 2", "agent traffic 3"],
        "{joined}"
    );
    assert!(joined["notice"].is_null(), "{joined}");
    assert!(
        row.is_some_and(|row| row.surfaced_ms.is_some()),
        "the held owner reply didn't surface it"
    );
}

#[tokio::test]
async fn no_store_still_hides_shows_and_surfaces_the_weekly_thread() {
    // `#3470`. An unavailable store isn't an error here: the classifier is
    // title-only, it can't remember surfacing, and it re-derives it from
    // the held replies on every read. `#3468` could therefore turn the
    // capability on here too, and the claim stands beside the title-only
    // thread the flag actually shows below rather than on its own.
    let (mut state, fake, clock, _dir) = slack_system_sequence_deployment("system-no-store").await;
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let weekly = slack_fake::ts(600, 0);
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.with(|fixture| {
        for (at, author, text) in [
            (660, slack_fake::SELF_USER, "Definition request: gate?"),
            (720, SYSTEM_APP, "Definition answer: the validation run."),
        ] {
            slack_fake::add_reply_message(
                fixture,
                SLACK_CH,
                &weekly,
                slack_fake::profiled(&slack_fake::ts(at, 0), author, "someone", text),
            );
        }
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;

    let config = ok(&state, "/api/v1/client-config", READ_TOKEN).await;
    assert_eq!(
        config["system_messages_supported"], true,
        "a deployment with no store didn't claim the flag it honours: {config}"
    );
    // Layout first, before any read could have recorded anything — there
    // is nowhere to record it, which is the point.
    layout_agrees_with_main(&state, "no store, quiet").await;
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(!texts(&hidden).iter().any(|t| t == &title), "{hidden}");
    assert!(hidden["dismissed"].as_array().is_some_and(Vec::is_empty));
    let shown = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50&include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    let root = system_row(&shown, 600);
    // The other half of the capability above: with nowhere to record a
    // class, the flag still brings this thread back from its title alone.
    assert_eq!(root["content"], title, "{root}");
    assert_eq!(root["system"]["kind"], "glossary_definitions", "{root}");
    assert_eq!(root["system"]["source"], "title", "{root}");
    assert_eq!(root["thread"]["system"]["source"], "title", "{root}");
    assert!(root["thread"].get("unread_count").is_none(), "{root}");
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert!(texts(&detail).is_empty(), "{detail}");
    assert!(
        detail["notice"]
            .as_str()
            .is_some_and(|n| n.contains("Show system messages")),
        "{detail}"
    );
    assert!(detail["refresh_failed"].is_null(), "{detail}");
    for route in [
        "/messages?limit=50",
        "/page?limit=50",
        "/timeline?view=flat&limit=50",
        "/timeline?view=threads&limit=50",
    ] {
        let hidden = ok(&state, &path(SLACK_CH, route), WRITE_TOKEN).await;
        assert!(
            !hidden.to_string().contains("Definition answer"),
            "{route} leaked store-less: {hidden}"
        );
    }

    // The owner joins in Slack. Nothing remembers it, so each read below
    // re-derives the surfacing from the held reply — and they all agree.
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(780, 0),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "Thanks, that works.",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    for _ in 0..2 {
        let main = ok(
            &state,
            &path(SLACK_CH, "/timeline?view=main&limit=50"),
            WRITE_TOKEN,
        )
        .await;
        let root = system_row(&main, 600);
        assert!(
            root["thread"].get("system").is_none(),
            "store-less surfacing didn't re-derive: {main}"
        );
        assert!(root["thread"]["unread_count"].is_u64(), "{root}");
    }
    layout_agrees_with_main(&state, "no store, surfaced").await;
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&detail).len(), 4, "{detail}");
}

/// A weekly thread the store already classed, which the owner has since
/// joined, with a placeholder still standing in the exchange (`#3470`
/// delta review). The order is the fixture. The store has to hold the
/// system row before the owner's reply arrives, because a noise filter
/// judged from the store alone only withholds the flag from a thread it
/// knows is infrastructure; class the thread any later and the placeholder
/// reads as noise on its own, so a test below would pass without the fix.
/// Internal reads fill every stage, and the guards say out loud that
/// nothing surfaced the thread before the read under test.
async fn weekly_joined_after_it_was_recorded(
    tag: &str,
) -> (
    AppState,
    slack_fake::Fake,
    Arc<ManualClock>,
    TempDir,
    String,
) {
    let (state, fake, clock, dir) = slack_system_sequence_deployment(tag).await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    fill_system_stage(&state, &clock, &[slack_fake::ts(60, 0), weekly.clone()]).await;
    // A real read records the title, rather than a row seeded by hand.
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    let row = stored_system(&state, &weekly)
        .await
        .expect("the Main read didn't record the weekly thread");
    assert!(row.surfaced_ms.is_none(), "{row:?}");
    fake.with(|fixture| {
        for (at, author, text) in [
            (690, SYSTEM_APP, "_Working…_"),
            (
                720,
                SYSTEM_APP,
                "Definition answer: a gate is the validation run a change passes.",
            ),
            (780, SYSTEM_OWNER, "Thanks, that definition works for me."),
        ] {
            slack_fake::add_reply_message(
                fixture,
                SLACK_CH,
                &weekly,
                slack_fake::profiled(&slack_fake::ts(at, 0), author, "someone", text),
            );
        }
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &slack_fake::ts(960, 0),
                "UADA00001",
                "Ada",
                "ordinary after",
            ));
    });
    // The internal window read brings the exchange into the copy, well
    // past serving freshness so it reads upstream. A timeline fill won't
    // do here: a page answered from the copy refreshes behind itself, and
    // what that refresh publishes is classed, which would surface the
    // thread before the window under test ever saw it. The guards below
    // are what caught exactly that.
    clock.advance(HOUR);
    vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(50))
        .await
        .expect("the internal window read answered");
    filled(&state).await;
    assert!(
        state
            .message_cache
            .held_message(&channel, &system_id(780))
            .await
            .is_some(),
        "the copy doesn't hold the owner's reply"
    );
    assert!(
        stored_system(&state, &weekly)
            .await
            .is_some_and(|row| row.surfaced_ms.is_none()),
        "the internal fill surfaced the thread, so the window under test wouldn't"
    );
    assert!(
        state.live.surfaced_in_process(&channel).is_empty(),
        "the internal fill noted a surfacing"
    );
    (state, fake, clock, dir, weekly)
}

#[tokio::test]
async fn bankruptcy_doesnt_dismiss_a_placeholder_in_a_thread_its_window_surfaced() {
    // `#3470` delta review. Bankruptcy's window arrived with noise judged
    // from the store, where this thread still stood as infrastructure, and
    // the clearing trusted that flag after its own window had surfaced the
    // thread. Recording the placeholder is what the noise module exists to
    // prevent, since the answer an agent edits it into would already be
    // dealt with.
    let (state, _fake, _clock, _dir, weekly) =
        weekly_joined_after_it_was_recorded("system-bankruptcy-surfacing").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let cleared = vibe_talk::ops::declare_bankruptcy(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        &system_id(960),
        Some(50),
    )
    .await
    .expect("clears");
    assert_eq!(
        cleared.messages,
        [0, 60, 180, 600, 720, 960].map(system_id),
        "bankruptcy didn't clear the ordinary work around the exchange"
    );
    assert!(
        stored_system(&state, &weekly)
            .await
            .is_some_and(|row| row.surfaced_ms.is_some()),
        "the window didn't surface the thread, so this proves nothing"
    );
    // The store itself, since a payload could drop a mark it had written.
    // The owner's reply starts Done through own-read, which is ordinary
    // behaviour for a thread the owner joined.
    let held = state.store.dismissals(&channel).await.expect("reads");
    for at in [120, 690] {
        assert!(
            !held.contains(&system_id(at)),
            "the placeholder at {at} took a dismissal: {held:?}"
        );
    }
    for at in [600, 720, 780, 960] {
        assert!(
            held.contains(&system_id(at)),
            "{at} wasn't dealt with: {held:?}"
        );
    }
}

#[tokio::test]
async fn the_window_routes_flag_a_placeholder_in_a_thread_their_answer_surfaced() {
    // `#3470` delta review, bankruptcy's transient sibling. Each route
    // gets its own deployment, because whichever read goes first records
    // the surfacing and a second one would get the flag from the store
    // alone, fix or no fix. Slack's page lists no thread reply, so only
    // `/messages` can witness the placeholder here; the page below it
    // proves that route surfaces the thread through the same
    // `classify_messages`, which is where the re-mark lives.
    {
        let route = "/messages?limit=50";
        let (state, _fake, _clock, _dir, weekly) =
            weekly_joined_after_it_was_recorded("system-messages-surfacing").await;
        let body = ok(&state, &path(SLACK_CH, route), WRITE_TOKEN).await;
        assert!(
            texts(&body)
                .iter()
                .any(|text| text.contains("Definition answer")),
            "{route} didn't answer with the exchange it surfaced: {body}"
        );
        assert!(
            system_row(&body, 600)["thread"].get("system").is_none(),
            "{route}: the surfaced root kept its stamp: {body}"
        );
        assert_eq!(
            system_row(&body, 690)["noise"],
            true,
            "{route} served the freshly surfaced placeholder without its flag: {body}"
        );
        // The pair, so the flag above means something: the ordinary
        // thread's placeholder was noise all along, and the answer is a
        // real message in either thread.
        assert_eq!(system_row(&body, 120)["noise"], true, "{route}: {body}");
        assert!(
            system_row(&body, 720).get("noise").is_none(),
            "{route} called the answer noise: {body}"
        );
        assert!(
            stored_system(&state, &weekly)
                .await
                .is_some_and(|row| row.surfaced_ms.is_some()),
            "{route} didn't surface the thread, so this proves nothing"
        );
    }
    let (state, _fake, _clock, _dir, weekly) =
        weekly_joined_after_it_was_recorded("system-page-surfacing").await;
    let body = ok(&state, &path(SLACK_CH, "/page?limit=50"), WRITE_TOKEN).await;
    assert!(
        system_row(&body, 600)["thread"].get("system").is_none(),
        "/page hid or stamped a root its own answer surfaced: {body}"
    );
    assert!(
        !texts(&body).iter().any(|text| text.contains("Working")),
        "Slack's page started listing replies, so witness the flag here too: {body}"
    );
    assert!(
        stored_system(&state, &weekly)
            .await
            .is_some_and(|row| row.surfaced_ms.is_some()),
        "/page didn't surface the thread, so this proves nothing"
    );
}

/// A store-less copy that already holds the whole exchange, the owner's
/// reply included, with nothing having classed it yet (`#3470`).
async fn weekly_joined_without_a_store(
    tag: &str,
) -> (
    AppState,
    slack_fake::Fake,
    Arc<ManualClock>,
    TempDir,
    String,
) {
    let (mut state, fake, clock, dir) = slack_system_sequence_deployment(tag).await;
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let weekly = slack_fake::ts(600, 0);
    fake.with(|fixture| {
        for (at, author, text) in [
            (660, slack_fake::SELF_USER, "Definition request: gate?"),
            (690, SYSTEM_APP, "_Working…_"),
            (720, SYSTEM_APP, "Definition answer: the validation run."),
            (780, SYSTEM_OWNER, "Thanks, that works."),
        ] {
            slack_fake::add_reply_message(
                fixture,
                SLACK_CH,
                &weekly,
                slack_fake::profiled(&slack_fake::ts(at, 0), author, "someone", text),
            );
        }
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    assert!(
        state
            .live
            .surfaced_in_process(&ChannelId(SLACK_CH.to_owned()))
            .is_empty(),
        "the internal fill noted a surfacing"
    );
    (state, fake, clock, dir, weekly)
}

/// Take the owner's reply out of the copy, as a pushed delete does, and
/// wait for the writer rather than for a while.
async fn delete_held_owner_reply(state: &AppState, channel: &ChannelId) {
    let reply = state
        .message_cache
        .held_message(channel, &system_id(780))
        .await
        .expect("the copy holds the owner's reply");
    assert!(state.live.publish_ingested(
        "owner-reply-gone".to_owned(),
        LiveKind::Delete,
        false,
        channel,
        reply,
    ));
    settled(state).await;
    assert!(
        state
            .message_cache
            .held_message(channel, &system_id(780))
            .await
            .is_none(),
        "the copy still holds the deleted reply"
    );
}

#[tokio::test]
async fn layout_alone_notes_a_surfacing_so_a_deleted_owner_reply_cant_rehide_it() {
    // `#3470` delta review. Layout resolves without writing the store, and
    // the note used to be gated on recording, so a thread only layout had
    // met re-hid whole once the owner's reply left the copy. There's no
    // store here at all and layout is the only surface that meets the
    // reply, which is what makes the in-process note the whole of the
    // answer below.
    let (state, _fake, _clock, _dir, weekly) =
        weekly_joined_without_a_store("system-layout-surfacing").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let flat = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
    for at in [600, 660, 690, 720, 780] {
        assert!(
            layout_ids(&flat).contains(&system_id(at).0),
            "layout hid {at} of a thread the owner joined: {flat}"
        );
    }
    let flags = |body: &Value, at: i64| {
        let place = layout_ids(body)
            .iter()
            .position(|id| *id == system_id(at).0)
            .unwrap_or_else(|| panic!("no layout row at {at}: {body}"));
        layout_flags(body)[place]
    };
    assert_eq!(
        flags(&flat, 600) & u64::from(vibe_talk::channel_layout::FLAG_SYSTEM),
        0,
        "the surfaced root kept its system bit: {flat}"
    );
    assert_ne!(
        flags(&flat, 690) & u64::from(vibe_talk::channel_layout::FLAG_NOISE),
        0,
        "an ordinary thread's placeholder isn't noise in layout: {flat}"
    );
    assert_eq!(
        state
            .live
            .surfaced_in_process(&channel)
            .iter()
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>(),
        [weekly],
        "layout derived the surfacing and noted it nowhere"
    );

    delete_held_owner_reply(&state, &channel).await;
    let flat = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
    for at in [600, 660, 690, 720] {
        assert!(
            layout_ids(&flat).contains(&system_id(at).0),
            "deleting the owner's reply re-hid {at}: {flat}"
        );
    }
    assert!(!layout_ids(&flat).contains(&system_id(780).0), "{flat}");
    let main = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert!(
        layout_ids(&main).contains(&system_id(600).0),
        "Main lost the surfaced root with the reply: {main}"
    );
}

#[tokio::test]
async fn the_test_credential_surfaces_in_its_answer_and_notes_nothing() {
    // The other half of the layout fix (`#3470`): the gate moved from
    // recording to the test credential, and this is the caller that has
    // to keep writing nothing at all, memory included. Around is the
    // read it can really reach, since the timeline route carries it.
    let (state, _fake, _clock, _dir, _weekly) =
        weekly_joined_without_a_store("system-test-credential").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let (_, page, around, _) = vibe_talk::ops::timeline_around(
        &state,
        vibe_talk::auth::Scope::TestRead,
        SLACK_CH,
        TimelineView::Flat,
        &system_id(720),
        (5, 5),
        false,
    )
    .await
    .expect("around answered");
    assert!(around.held, "the copy didn't hold the answer");
    let ids: Vec<&str> = page.messages.iter().map(|m| m.id.as_str()).collect();
    for at in [600, 720, 780] {
        assert!(
            ids.contains(&system_id(at).0.as_str()),
            "the test credential didn't get the answer an ordinary caller would at {at}: {ids:?}"
        );
    }
    assert!(
        state.live.surfaced_in_process(&channel).is_empty(),
        "the test credential noted a surfacing"
    );

    // And the note really is absent rather than merely unlisted: with the
    // reply gone, an ordinary layout read hides the thread again, which
    // is the price of a credential that writes nothing.
    delete_held_owner_reply(&state, &channel).await;
    let flat = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
    for at in [600, 720] {
        assert!(
            !layout_ids(&flat).contains(&system_id(at).0),
            "a test read left {at} surfaced behind it: {flat}"
        );
    }
    assert!(
        layout_ids(&flat).contains(&system_id(0).0),
        "ordinary work went with it: {flat}"
    );
}

#[tokio::test]
async fn a_page_reply_surfaces_the_weekly_thread_without_a_store() {
    // `#3470`. The reply goes out as the bot, so no held copy can
    // re-derive the surfacing and there's no store to hold it: this
    // process's registry is the only memory, and every classifier has to
    // consult it.
    let (mut state, _fake, clock, _dir) =
        slack_system_sequence_deployment("system-no-store-post").await;
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let weekly = slack_fake::ts(600, 0);
    fill_system_stage(&state, &clock, &[]).await;
    let (status, body) = post(
        &state,
        &path(SLACK_CH, "/reply"),
        &serde_json::json!({
            "text": "I have a question about this definition.",
            "thread_id": weekly,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let main = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let root = system_row(&main, 600);
    assert!(
        root["thread"].get("system").is_none(),
        "a landed page reply didn't surface it store-less: {main}"
    );
    layout_agrees_with_main(&state, "no store, page reply").await;
}

// --- `#3470` cold review: shapes a warm Slack cache can't see ----------

#[tokio::test]
async fn a_cursor_naming_a_system_reply_the_copy_cant_place_is_refused_by_its_thread() {
    // The sequence test sends `thread_id` too, but its answer stands in
    // the copy, so placement alone would refuse that cursor. Here only
    // Main is ever read: the weekly root classes the thread through the
    // real route, while the answer stays at the provider, and then the
    // copy closes. Nothing can place the reply after that, which leaves
    // the thread the request names as the one thing that can refuse a
    // monotonic cursor it would otherwise move for good.
    let (state, fake, clock, _dir) =
        slack_system_sequence_deployment("system-cursor-unplaced").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let weekly = slack_fake::ts(600, 0);
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(720, 0),
                SYSTEM_APP,
                "agent",
                "Definition answer: a gate is the validation run.",
            ),
        );
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &slack_fake::ts(960, 0),
                "UADA00001",
                "Ada",
                "ordinary after",
            ));
    });
    clock.advance(MINUTE);
    in_band(&state, SLACK_CH, ask(TimelineView::Main, 50)).await;
    filled(&state).await;
    assert!(
        stored_system(&state, &weekly).await.is_none(),
        "the internal fill classed the weekly thread"
    );
    // Slack refuses from here, so no read behind the route can bring the
    // answer in while the test is proving the copy hasn't got it.
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    let row = stored_system(&state, &weekly)
        .await
        .expect("the Main read recorded the title");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert!(
        state
            .message_cache
            .held_message(&channel, &system_id(720))
            .await
            .is_none(),
        "the copy held the answer after all"
    );
    assert!(
        state.live.known_copy(&channel, &system_id(720)).is_none(),
        "the hub could place the answer"
    );
    state
        .message_cache
        .cache()
        .expect("a cache")
        .erase_file(false)
        .expect("close the copy");

    let (status, marked) = post(
        &state,
        &path(SLACK_CH, "/read"),
        &serde_json::json!({ "message_id": system_id(0).0 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["applied"], true, "{marked}");
    let (status, refused) = post(
        &state,
        &path(SLACK_CH, "/read"),
        &serde_json::json!({ "message_id": system_id(720).0, "thread_id": weekly }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{refused}");
    assert_eq!(
        refused["applied"], false,
        "the cursor moved onto a reply nothing could place: {refused}"
    );
    assert_eq!(
        refused["mark"]["last_read"],
        system_id(0).0.as_str(),
        "a refused mark answers the standing one: {refused}"
    );
    assert_eq!(refused["epoch"], marked["epoch"], "{refused}");
    assert_eq!(
        state
            .store
            .read_mark(&channel)
            .await
            .expect("reads")
            .expect("the standing mark")
            .last_read,
        system_id(0),
        "the store moved even though the answer didn't"
    );

    // An ordinary message past the exchange still moves it, so the
    // refusal above was the thread and not a cursor that stopped working
    // when the copy closed.
    let (status, after) = post(
        &state,
        &path(SLACK_CH, "/read"),
        &serde_json::json!({ "message_id": system_id(960).0 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["applied"], true, "{after}");
    assert_eq!(after["mark"]["last_read"], system_id(960).0.as_str());
}

#[tokio::test]
async fn a_provider_counts_no_thread_where_its_only_one_is_the_weekly_thread() {
    // The cache twin of this test rate-limits Slack on purpose, which is
    // why it never saw a provider page keeping its own `has_threads` and
    // its own sentence about All. Every view here gets a cold deployment
    // of its own: the first read answers dated and empty, the read behind
    // it lands, and the second read takes the provider's page ahead of
    // the copy. `settled` in between lets the writer catch up, so the
    // channel summary counts from a copy that really holds the thread
    // rather than agreeing at zero because it holds nothing.
    //
    // Fifty-five replies matter. The copy's All caps a thread at twenty,
    // while Slack's own All brings fifty, so the twenty-five answers the
    // cache test uses wouldn't earn a provider notice at all.
    async fn provider_page(tag: &str, view: TimelineView, flag: &str) -> Value {
        let (state, fake, _clock, _dir) = slack_system_sequence_deployment(tag).await;
        let weekly = slack_fake::ts(600, 0);
        fake.with(|fixture| {
            fixture
                .replies
                .remove(&(SLACK_CH.to_owned(), slack_fake::ts(60, 0)));
            for message in fixture.history.get_mut(SLACK_CH).expect("history") {
                if message["ts"] == slack_fake::ts(60, 0) {
                    let message = message.as_object_mut().expect("a message");
                    message.remove("thread_ts");
                    message.remove("reply_count");
                    message.remove("latest_reply");
                }
            }
            for n in 0..55 {
                slack_fake::add_reply_message(
                    fixture,
                    SLACK_CH,
                    &weekly,
                    slack_fake::profiled(
                        &slack_fake::ts(660 + n * 30, 0),
                        SYSTEM_APP,
                        "agent",
                        &format!("definition answer {n}"),
                    ),
                );
            }
        });
        let name = match view {
            TimelineView::Main => "main",
            TimelineView::Flat => "flat",
            TimelineView::Threads => "threads",
            TimelineView::Thread => unreachable!("a detail knows only its own thread"),
        };
        let uri = path(SLACK_CH, &format!("/timeline?view={name}&limit=50{flag}"));
        let cold = ok(&state, &uri, WRITE_TOKEN).await;
        assert!(texts(&cold).is_empty(), "{name}{flag}: {cold}");
        assert_eq!(
            cold["threads"],
            serde_json::json!([]),
            "{name}{flag}: {cold}"
        );
        assert!(
            cold["refresh_failed"].is_string(),
            "{name}{flag} wasn't a cold miss: {cold}"
        );
        landed(&state, &newest_key(SLACK_CH, view, 50), None).await;
        settled(&state).await;
        let page = ok(&state, &uri, WRITE_TOKEN).await;
        assert!(
            page.get("refresh_failed").is_none(),
            "{name}{flag} answered from the copy, not the landed page: {page}"
        );
        assert!(
            stored_system(&state, &weekly).await.is_some(),
            "{name}{flag} never classed the thread it counted"
        );
        page
    }

    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let weekly = slack_fake::ts(600, 0);
    let summary = |body: &Value| {
        body["channel_summary"]["thread_count"]
            .as_u64()
            .unwrap_or_else(|| panic!("no channel summary: {body}"))
    };

    let main = provider_page("system-provider-main", TimelineView::Main, "").await;
    assert_eq!(texts(&main), ["ordinary before", "ordinary root"], "{main}");
    assert_eq!(main["has_threads"], false, "{main}");
    assert_eq!(summary(&main), 0, "{main}");

    let flat = provider_page("system-provider-flat", TimelineView::Flat, "").await;
    assert_eq!(texts(&flat), ["ordinary before", "ordinary root"], "{flat}");
    assert_eq!(flat["has_threads"], false, "{flat}");
    assert_eq!(summary(&flat), 0, "{flat}");
    assert!(
        flat["notice"].is_null(),
        "All counted replies from a thread it didn't show: {flat}"
    );

    let threads = provider_page("system-provider-threads", TimelineView::Threads, "").await;
    assert_eq!(threads["threads"], serde_json::json!([]), "{threads}");
    assert_eq!(threads["has_threads"], false, "{threads}");
    assert_eq!(summary(&threads), 0, "{threads}");

    // Shown, the same provider pages count the one thread they carry.
    // Without this half, a recount that simply answered no threads
    // everywhere would pass everything above.
    let flag = "&include_system=true";
    let main = provider_page("system-provider-main-shown", TimelineView::Main, flag).await;
    assert!(texts(&main).iter().any(|text| text == &title), "{main}");
    assert_eq!(main["has_threads"], true, "{main}");
    assert_eq!(summary(&main), 1, "{main}");
    assert_eq!(
        system_row(&main, 600)["thread"]["system"]["kind"],
        "glossary_definitions",
        "{main}"
    );

    let flat = provider_page("system-provider-flat-shown", TimelineView::Flat, flag).await;
    assert!(
        texts(&flat)
            .iter()
            .any(|text| text == "definition answer 54"),
        "{flat}"
    );
    assert!(
        !texts(&flat)
            .iter()
            .any(|text| text == "definition answer 0"),
        "the provider brought the whole long thread: {flat}"
    );
    assert_eq!(flat["has_threads"], true, "{flat}");
    assert_eq!(summary(&flat), 1, "{flat}");
    assert_eq!(
        flat["notice"],
        "Some threads' replies are not in All: 1 thread here has more than 50 \
         replies, and All brings the newest 50 of each; open a thread to \
         read all of it.",
        "{flat}"
    );

    let threads = provider_page("system-provider-threads-shown", TimelineView::Threads, flag).await;
    assert_eq!(thread_ids(&threads), [weekly], "{threads}");
    assert_eq!(threads["has_threads"], true, "{threads}");
    assert_eq!(summary(&threads), 1, "{threads}");
    assert!(threads["threads"][0]["system"].is_object(), "{threads}");
}

#[tokio::test]
async fn a_transcript_pin_comes_back_and_unpins_beside_a_hidden_system_pin() {
    // A pin isn't a view, so transcript class shouldn't swallow one the
    // owner made before the trace entry classed its thread. Both pins
    // go through the route while the server has read nothing, which is
    // that order exactly, and the Main read afterwards is what classes
    // the trace and the weekly neighbour through the real code. System
    // traffic goes on following the flag beside it, since the flag is a
    // way back to that pin and transcripts never had one.
    let (state, fake, clock, _dir) = slack_transcript_deployment("transcript-pin-system").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let trace = slack_fake::ts(600, 0);
    let weekly = slack_fake::ts(300, 0);
    fake.with(|fixture| {
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(slack_fake::profiled(
                &weekly,
                "UVIBETALK",
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ));
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(690, 0),
                "ULIAISON1",
                "liaison-bot",
                "definition answer",
            ),
        );
    });
    for (at, thread, content, author, author_id) in [
        (
            660,
            &trace,
            "thinking about the cache",
            "liaison-bot",
            "ULIAISON1",
        ),
        (
            690,
            &weekly,
            "definition answer",
            "liaison-bot",
            "ULIAISON1",
        ),
    ] {
        let (status, answer) = put(
            &state,
            &path(SLACK_CH, &format!("/pins/{}", system_id(at).0)),
            &serde_json::json!({
                "author": author,
                "author_id": author_id,
                "author_is_bot": true,
                "content": content,
                "timestamp": "2026-11-18T12:00:00Z",
                "thread_id": thread,
                "thread_root": false,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["changed"], true, "{answer}");
    }

    clock.advance(MINUTE);
    in_band(&state, SLACK_CH, ask(TimelineView::Main, 50)).await;
    for thread in [&trace, &weekly] {
        in_band(
            &state,
            SLACK_CH,
            vibe_talk::threads::TimelineRequest {
                thread_id: Some(thread.clone()),
                ..ask(TimelineView::Thread, 50)
            },
        )
        .await;
    }
    filled(&state).await;
    assert!(
        state
            .store
            .thread_class(&channel, &trace)
            .await
            .expect("reads")
            .is_none()
            && stored_system(&state, &weekly).await.is_none(),
        "the internal fill classed something"
    );
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    assert!(
        state
            .store
            .thread_class(&channel, &trace)
            .await
            .expect("reads")
            .is_some(),
        "the Main read didn't class the trace"
    );
    assert!(
        stored_system(&state, &weekly).await.is_some(),
        "the Main read didn't class the weekly thread"
    );

    let pin_ids = |body: &Value| -> Vec<String> {
        body["pins"]
            .as_array()
            .expect("pins")
            .iter()
            .map(|pin| pin["message_id"].as_str().expect("an id").to_owned())
            .collect()
    };
    let hidden = ok(&state, &path(SLACK_CH, "/pins"), WRITE_TOKEN).await;
    assert_eq!(
        pin_ids(&hidden),
        [system_id(660).0],
        "the transcript pin didn't come back, or the system one did: {hidden}"
    );
    assert!(hidden["pins"][0].get("system").is_none(), "{hidden}");
    assert_eq!(
        hidden["pins"][0]["content"], "thinking about the cache",
        "{hidden}"
    );
    let shown = ok(
        &state,
        &path(SLACK_CH, "/pins?include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        pin_ids(&shown),
        [system_id(660).0, system_id(690).0],
        "{shown}"
    );
    assert_eq!(
        shown["pins"][1]["system"],
        serde_json::json!({"kind": "glossary_definitions", "source": "title"}),
        "{shown}"
    );
    assert_eq!(
        hidden["revision"], shown["revision"],
        "filtering moved the revision"
    );

    // The point of coming back: the page can unpin what it can see.
    let (status, unpinned) = write(
        &state,
        "DELETE",
        &path(SLACK_CH, &format!("/pins/{}", system_id(660).0)),
        &serde_json::json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{unpinned}");
    assert_eq!(unpinned["pinned"], false, "{unpinned}");
    assert_eq!(unpinned["changed"], true, "{unpinned}");
    let hidden = ok(&state, &path(SLACK_CH, "/pins"), WRITE_TOKEN).await;
    assert_eq!(hidden["pins"], serde_json::json!([]), "{hidden}");
    let shown = ok(
        &state,
        &path(SLACK_CH, "/pins?include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        pin_ids(&shown),
        [system_id(690).0],
        "unpinning the trace took the system record with it: {shown}"
    );
}

#[tokio::test]
async fn the_transcripts_index_doesnt_list_a_root_that_now_carries_the_weekly_title() {
    // The mirror of the both-rows test, without seeding either row. A
    // trace root earns its transcript row from a real Main read, and
    // then somebody edits that root to the weekly title at the provider.
    // An internal fill brings the edit into the copy and classes
    // nothing, so the index meets a title-only system thread holding a
    // transcript row. Store rows alone list it; the resolved view
    // doesn't, and the control trace beside it says the index still
    // works.
    let (state, fake, clock, _dir) = slack_transcript_deployment("transcripts-index-title").await;
    let channel = ChannelId(SLACK_CH.to_owned());
    let edited = slack_fake::ts(600, 0);
    let control = slack_fake::ts(1500, 0);
    fake.with(|fixture| {
        let mut root = slack_fake::profiled(
            &control,
            "ULIAISON1",
            "liaison-bot",
            "control main session trace, 2026-11-18 ET",
        );
        root["metadata"] = trace_meta("root", "2026-11-18");
        fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .push(root);
        let mut entry = slack_fake::profiled(
            &slack_fake::ts(1560, 0),
            "ULIAISON1",
            "liaison-bot",
            "control thinking",
        );
        entry["metadata"] = trace_meta("entry", "2026-11-18");
        slack_fake::add_reply_message(fixture, SLACK_CH, &control, entry);
    });
    let index_ids = |body: &Value| -> Vec<String> {
        body["transcripts"]
            .as_array()
            .expect("transcripts")
            .iter()
            .map(|row| row["thread_id"].as_str().expect("an id").to_owned())
            .collect()
    };

    clock.advance(MINUTE);
    in_band(&state, SLACK_CH, ask(TimelineView::Main, 50)).await;
    filled(&state).await;
    ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    filled(&state).await;
    let before = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert!(
        index_ids(&before).contains(&edited) && index_ids(&before).contains(&control),
        "the fixture's traces never listed: {before}"
    );

    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.with(|fixture| {
        let root = fixture
            .history
            .get_mut(SLACK_CH)
            .expect("the channel")
            .iter_mut()
            .find(|message| message["ts"] == edited)
            .expect("the trace root");
        root["text"] = Value::String(title.clone());
        root.as_object_mut().expect("a message").remove("metadata");
    });
    clock.advance(MINUTE);
    // The edit reaches the copy as a lookup stores it. A timeline fill
    // would class it on the way through a behind page or a correction,
    // and then this wouldn't be title-only at all.
    let mut root = state
        .message_cache
        .held_message(&channel, &system_id(600))
        .await
        .expect("the copy holds the root");
    root.content = title.clone();
    if let Some(thread) = &mut root.thread {
        thread.class = None;
    }
    state
        .message_cache
        .begin_foreground(vibe_talk::auth::Scope::Write, &channel)
        .expect("a fill")
        .offer_looked_up(&[root], None);
    filled(&state).await;
    assert_eq!(
        state
            .message_cache
            .held_message(&channel, &system_id(600))
            .await
            .expect("the copy holds the root")
            .content,
        title,
        "the edit never reached the copy"
    );
    assert!(
        stored_system(&state, &edited).await.is_none(),
        "something recorded the weekly thread, so this isn't title-only"
    );
    assert!(
        state
            .store
            .thread_class(&channel, &edited)
            .await
            .expect("reads")
            .is_some(),
        "the transcript row went away with the edit"
    );

    let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert!(
        !index_ids(&index).contains(&edited),
        "the index listed infrastructure it would refuse to open: {index}"
    );
    assert!(
        index_ids(&index).contains(&control),
        "the control trace went with it: {index}"
    );
    assert!(
        stored_system(&state, &edited).await.is_none(),
        "an index read recorded a sticky row"
    );
}

#[tokio::test]
async fn a_cached_thread_list_at_one_skips_the_hidden_newest_thread_on_first_sight() {
    // The list carries no cursor of its own, so reading one raw summary
    // and dropping the weekly thread from it answered no threads beside
    // `has_threads: true` and no way back. Nothing has classed the
    // thread before this read, which makes it a first-sight count as
    // well as a limit: the copy has to exclude in SQL what the same
    // request only learned from the copy. Ageing the remembered
    // upstream list away matters, since a merged list of fifty would
    // hand the ordinary thread over whatever the cache's limit did.
    let replies = vec![
        (660, slack_fake::SELF_USER, "definition request".to_owned()),
        (720, SYSTEM_APP, "definition answer".to_owned()),
    ];
    let (state, fake, _clock, _dir) =
        held_system_deployment("system-thread-list-one", &replies).await;
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    state
        .message_cache
        .age_upstream_reads(Duration::from_secs(3600));
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");

    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=1"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        thread_ids(&hidden),
        [ordinary],
        "the hidden newest thread filled the only place: {hidden}"
    );
    assert_eq!(hidden["has_threads"], true, "{hidden}");
    assert_eq!(
        hidden["has_more"], false,
        "nothing listable remains: {hidden}"
    );
    assert_eq!(hidden["channel_summary"]["thread_count"], 1, "{hidden}");
    assert!(
        stored_system(&state, &weekly).await.is_some(),
        "this read didn't class the thread, so it wasn't first sight"
    );

    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=1&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&shown), [weekly], "{shown}");
    assert_eq!(shown["has_threads"], true, "{shown}");
    assert_eq!(
        shown["has_more"], true,
        "the ordinary thread remains past the limit: {shown}"
    );
    assert_eq!(shown["channel_summary"]["thread_count"], 2, "{shown}");
    assert!(shown["threads"][0]["system"].is_object(), "{shown}");
}

// --- `#3470` delta review: a trace nobody has recorded yet ---------------

#[tokio::test]
async fn a_cached_thread_list_at_one_skips_an_unrecorded_trace_on_first_sight() {
    // The weekly twin above passed while this didn't, because the resolver
    // could see a title in the copy and couldn't see a class. The list
    // spent its only place on the trace and then dropped it, answering no
    // threads beside `has_threads: true`, and `has_more` was the only way
    // back. This is the first HTTP read of the deployment, so nothing has
    // had a chance to record anything before it.
    let (state, _fake, _clock, _dir) =
        held_transcript_deployment("transcript-thread-list-one", true).await;
    let trace = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    // Ageing the remembered upstream list away matters, as it does for the
    // weekly thread: a merged list of fifty would hand the ordinary thread
    // over whatever the cache's own limit did.
    state
        .message_cache
        .age_upstream_reads(Duration::from_secs(3600));

    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=1"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        thread_ids(&hidden),
        [ordinary.as_str()],
        "the unrecorded trace filled the only place: {hidden}"
    );
    assert_eq!(hidden["has_threads"], true, "{hidden}");
    assert_eq!(
        hidden["has_more"], false,
        "nothing listable remains: {hidden}"
    );
    assert_eq!(hidden["channel_summary"]["thread_count"], 1, "{hidden}");
    assert!(
        stored_transcript(&state, &trace).await.is_some(),
        "this read didn't class the trace, so it wasn't first sight"
    );

    // Showing system messages doesn't bring a transcript back, so the
    // limit has to skip it in that state as well.
    filled(&state).await;
    state
        .message_cache
        .age_upstream_reads(Duration::from_secs(3600));
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=1&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&shown), [ordinary.as_str()], "{shown}");
    assert_eq!(shown["has_more"], false, "{shown}");
    assert_eq!(shown["channel_summary"]["thread_count"], 1, "{shown}");
}

#[tokio::test]
async fn all_doesnt_count_an_unrecorded_trace_in_its_notice_on_first_sight() {
    // A separate deployment whose first read is All, since these reads
    // record and a shared one could pass through the row another surface
    // wrote. All hid every trace row while its notice counted the trace as
    // the one long thread, which is the answer describing a channel it
    // isn't showing.
    let (state, _fake, _clock, _dir) =
        held_transcript_deployment("transcript-all-first", true).await;
    let trace = slack_fake::ts(600, 0);

    let first = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&first),
        [
            "ordinary before",
            "ordinary root",
            "ordinary reply",
            "ordinary after"
        ],
        "{first}"
    );
    assert!(
        first["notice"].is_null(),
        "the notice counted a thread the rows don't hold: {first}"
    );
    assert!(first["incompleteness"].is_null(), "{first}");
    assert_eq!(first["has_threads"], true, "{first}");
    assert_eq!(first["channel_summary"]["thread_count"], 1, "{first}");
    assert!(
        stored_transcript(&state, &trace).await.is_some(),
        "this read didn't class the trace, so it wasn't first sight"
    );

    filled(&state).await;
    let shown = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=flat&limit=50&include_system=true"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&shown), texts(&first), "{shown}");
    assert!(shown["notice"].is_null(), "{shown}");
}

#[tokio::test]
async fn layout_leaves_an_unrecorded_trace_out_and_records_nothing() {
    // Layout holds no rows, so no page could ever teach it this class and
    // the root stood in its rows and its total while the timeline hid it.
    // It goes first here, in both views, and the store is still empty
    // afterwards: resolving the view before counting anything shouldn't
    // turn a layout read into a writing one.
    let (state, _fake, _clock, _dir) =
        held_transcript_deployment("transcript-layout-first", true).await;
    let trace = slack_fake::ts(600, 0);

    let main = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
    assert_eq!(
        layout_ids(&main),
        [system_id(3000).0, system_id(60).0, system_id(0).0],
        "the trace root stood in Main's layout: {main}"
    );
    assert_eq!(main["total"], 3, "{main}");
    let flat = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
    assert_eq!(
        layout_ids(&flat),
        [
            system_id(3000).0,
            system_id(120).0,
            system_id(60).0,
            system_id(0).0
        ],
        "trace entries stood in All's layout: {flat}"
    );
    assert_eq!(flat["total"], 4, "{flat}");
    let shown = ok(
        &state,
        &channel_layout_path("?view=main&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        layout_ids(&shown),
        layout_ids(&main),
        "showing system messages brought a transcript root back: {shown}"
    );
    assert_eq!(shown["total"], 3, "{shown}");
    let thread = ok(&state, &layout_path(&trace, ""), READ_TOKEN).await;
    assert_eq!(thread["entries"], serde_json::json!([]), "{thread}");
    assert!(
        stored_transcript(&state, &trace).await.is_none(),
        "a layout read recorded the class it derived"
    );

    // The timeline agrees, and this read is the one that records it.
    let timeline = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&timeline),
        ["ordinary before", "ordinary root", "ordinary after"],
        "{timeline}"
    );
    assert!(
        stored_transcript(&state, &trace).await.is_some(),
        "the timeline didn't record what layout had already derived"
    );
}

#[tokio::test]
async fn no_store_still_hides_an_unrecorded_trace_everywhere_and_again() {
    // One deployment carries every surface and a repeat, because nothing
    // records and each read has to derive the decision again from the
    // copy. That's the case that never healed: the list answered no
    // threads at a limit of one for good, and layout kept the root standing
    // beside a timeline that hid it.
    let (state, _fake, _clock, _dir) =
        held_transcript_deployment("transcript-no-store", false).await;
    let ordinary = slack_fake::ts(60, 0);

    for round in 0..2 {
        state
            .message_cache
            .age_upstream_reads(Duration::from_secs(3600));
        let list = ok(
            &state,
            &path(SLACK_CH, "/timeline?view=threads&limit=1"),
            WRITE_TOKEN,
        )
        .await;
        assert_eq!(
            thread_ids(&list),
            [ordinary.as_str()],
            "round {round}: the trace filled the only place: {list}"
        );
        assert_eq!(list["has_more"], false, "round {round}: {list}");
        assert_eq!(list["channel_summary"]["thread_count"], 1, "{list}");

        let all = ok(
            &state,
            &path(SLACK_CH, "/timeline?view=flat&limit=50"),
            WRITE_TOKEN,
        )
        .await;
        assert_eq!(
            texts(&all),
            [
                "ordinary before",
                "ordinary root",
                "ordinary reply",
                "ordinary after"
            ],
            "round {round}: {all}"
        );
        assert!(all["notice"].is_null(), "round {round}: {all}");

        let main = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
        assert_eq!(
            layout_ids(&main),
            [system_id(3000).0, system_id(60).0, system_id(0).0],
            "round {round}: layout and the timeline disagree: {main}"
        );
        assert_eq!(main["total"], 3, "round {round}: {main}");
        let flat = ok(&state, &channel_layout_path("?view=flat"), READ_TOKEN).await;
        assert_eq!(flat["total"], 4, "round {round}: {flat}");
        assert!(
            !layout_ids(&flat).contains(&system_id(600).0),
            "round {round}: {flat}"
        );

        // Around a trace entry answers unheld in full, and it keeps the
        // thread count the recount made from the ordinary thread beside it.
        let around = ok(
            &state,
            &path(
                SLACK_CH,
                &format!(
                    "/timeline?view=flat&around={}&below=5&above=5",
                    system_id(660).0
                ),
            ),
            WRITE_TOKEN,
        )
        .await;
        assert_eq!(around["around"]["held"], false, "round {round}: {around}");
        assert!(texts(&around).is_empty(), "round {round}: {around}");
        assert_eq!(
            around["has_threads"], true,
            "round {round}: hiding the target took the ordinary thread with it: {around}"
        );
        filled(&state).await;
    }
}

#[tokio::test]
async fn a_carried_trace_class_doesnt_outrank_the_weekly_thread_it_stands_in() {
    // The order the evidence is taught in, proved by what the store holds
    // afterwards. Nothing is seeded here: the weekly root is a title
    // candidate and the answer inside it carries real trace metadata, so
    // teaching the carried classes first would write the transcript row the
    // veto exists to prevent, and the store would still hold it once the
    // system row landed. Surfacing is the other half, since a transcript
    // leaves every view and the owner joining has to bring this thread back
    // ordinary.
    let (state, fake, clock, _dir) =
        slack_system_sequence_deployment("transcript-veto-carried").await;
    let weekly = slack_fake::ts(600, 0);
    let ordinary = slack_fake::ts(60, 0);
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(660, 0),
                slack_fake::SELF_USER,
                "vibe-talk",
                "Definition request: what does gate mean here?",
            ),
        );
        let mut answer = slack_fake::profiled(
            &slack_fake::ts(720, 0),
            SYSTEM_APP,
            "agent",
            "Definition answer: a gate is the validation run a change passes.",
        );
        answer["metadata"] = trace_meta("entry", "2026-12-21");
        slack_fake::add_reply_message(fixture, SLACK_CH, &weekly, answer);
    });
    fill_system_stage(&state, &clock, &[ordinary.clone(), weekly.clone()]).await;
    assert!(stored_system(&state, &weekly).await.is_none());
    assert!(
        stored_transcript(&state, &weekly).await.is_none(),
        "the internal fill recorded the trace class"
    );

    // Shown, because that's the decisive read: a transcript wouldn't come
    // back for it, and this thread does.
    let shown = ok(
        &state,
        &path(
            SLACK_CH,
            "/timeline?view=threads&limit=50&include_system=true",
        ),
        WRITE_TOKEN,
    )
    .await;
    let card = shown["threads"]
        .as_array()
        .expect("threads")
        .iter()
        .find(|thread| thread["id"] == weekly.as_str())
        .unwrap_or_else(|| panic!("the weekly thread didn't show: {shown}"));
    assert_eq!(
        card["system"],
        serde_json::json!({"kind": "glossary_definitions", "source": "title"}),
        "{card}"
    );
    assert!(card.get("class").is_none(), "{card}");
    filled(&state).await;
    assert!(stored_system(&state, &weekly).await.is_some());
    assert!(
        stored_transcript(&state, &weekly).await.is_none(),
        "the carried class was recorded before the system row could veto it"
    );
    let hidden = ok(
        &state,
        &path(SLACK_CH, "/timeline?view=threads&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&hidden), [ordinary], "{hidden}");

    fake.with(|fixture| {
        slack_fake::add_reply_message(
            fixture,
            SLACK_CH,
            &weekly,
            slack_fake::profiled(
                &slack_fake::ts(1020, 0),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "Thanks, that definition works for me.",
            ),
        );
    });
    fill_system_stage(&state, &clock, std::slice::from_ref(&weekly)).await;
    let detail = ok(
        &state,
        &path(
            SLACK_CH,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50"),
        ),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&detail),
        [
            title.as_str(),
            "Definition request: what does gate mean here?",
            "Definition answer: a gate is the validation run a change passes.",
            "Thanks, that definition works for me.",
        ],
        "the owner's reply didn't surface a thread holding both classes: {detail}"
    );
    assert!(
        detail["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|message| {
                message["thread"].get("class").is_none()
                    && message["thread"].get("system").is_none()
            }),
        "a class survived surfacing: {detail}"
    );
    assert!(
        stored_transcript(&state, &weekly).await.is_none(),
        "surfacing let the carried class in through the back"
    );
}

#[tokio::test]
async fn a_threadless_discord_root_adopts_its_replies_until_the_owner_joins_it() {
    // Discord gives a top-level message no thread record until a thread
    // exists, and the copy can still hold it that way beside replies
    // that name both their thread and their root. Two seeds make the
    // shape, which the test proves from the copy rather than assuming:
    // the held root really has no thread, and the held answer really
    // names it. The root hiding on its own was never enough, because
    // the request and answer read as ordinary work and no owner reply
    // could surface a thread that had no system row.
    //
    // Ada is seeded first because the fake numbers authors as it meets
    // them, and the owner has to be configured before the server starts.
    let text = testing::config_toml() + "\n[owner]\nuser_ids = [\"2000000000000000001\"]\n";
    let (state, fake, _store) = testing::state_with_store_from_toml(&text);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let weekly = "3000000000000000001";
    let ordinary_thread = "3000000000000000002";
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let before = fake.seed_at(&channel, "Ada", "ordinary before", T0);
    let ordinary = fake.seed_thread_at(
        &channel,
        "Ada",
        "ordinary root",
        ordinary_thread,
        true,
        None,
        Some(T0 + MINUTE),
    );
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "ordinary reply",
        ordinary_thread,
        false,
        Some(&ordinary),
        Some(T0 + 2 * MINUTE),
    );
    let root = fake.seed_at(&channel, "agent-bot", &title, T0 + 10 * MINUTE);
    let request = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "Definition request: what does gate mean here?",
        weekly,
        false,
        Some(&root),
        Some(T0 + 11 * MINUTE),
    );
    let answer = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "Definition answer: a gate is the validation run.",
        weekly,
        false,
        Some(&root),
        Some(T0 + 12 * MINUTE),
    );
    let after = fake.seed_at(&channel, "Ada", "ordinary after", T0 + 20 * MINUTE);
    let dir = TempDir::new("system-discord-threadless");
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;

    async fn fill(state: &AppState, clock: &ManualClock, threads: &[&str]) {
        clock.advance(MINUTE);
        in_band(state, WRITE_CHANNEL, ask(TimelineView::Main, 50)).await;
        for thread in threads {
            in_band(
                state,
                WRITE_CHANNEL,
                vibe_talk::threads::TimelineRequest {
                    thread_id: Some((*thread).to_owned()),
                    ..ask(TimelineView::Thread, 50)
                },
            )
            .await;
        }
        filled(state).await;
    }
    fill(&state, &clock, &[weekly, ordinary_thread]).await;
    let held_root = state
        .message_cache
        .held_message(&channel, &root)
        .await
        .expect("the copy holds the root");
    assert!(
        held_root.thread.is_none(),
        "the fixture's root gained a thread: {held_root:?}"
    );
    let held_answer = state
        .message_cache
        .held_message(&channel, &answer)
        .await
        .expect("the copy holds the answer");
    assert_eq!(
        held_answer.thread.as_ref().map(|thread| (
            thread.id.as_str(),
            thread.root_message_id.clone(),
            thread.is_root
        )),
        Some((weekly, Some(root.clone()), false)),
        "{held_answer:?}"
    );
    assert!(
        state
            .store
            .system_thread(&channel, weekly)
            .await
            .expect("reads")
            .is_none(),
        "the internal fill classed the weekly thread"
    );

    // Layout first, because it records nothing: the join it makes from
    // the copy is the whole proof, and no earlier route can have
    // written a row for it to lean on.
    let layout = |query: &str| path(WRITE_CHANNEL, &format!("/layout{query}"));
    let hidden = ok(&state, &layout("?view=main"), READ_TOKEN).await;
    assert_eq!(
        layout_ids(&hidden),
        [after.0.clone(), ordinary.0.clone(), before.0.clone()],
        "{hidden}"
    );
    assert_eq!(hidden["total"], 3, "{hidden}");
    let shown = ok(
        &state,
        &layout("?view=main&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        layout_ids(&shown),
        [
            after.0.clone(),
            root.0.clone(),
            ordinary.0.clone(),
            before.0.clone()
        ],
        "{shown}"
    );
    assert_eq!(shown["total"], 4, "{shown}");
    let system_bit = u64::from(vibe_talk::channel_layout::FLAG_SYSTEM);
    for (id, flags) in layout_ids(&shown).iter().zip(layout_flags(&shown)) {
        assert_eq!(flags & system_bit != 0, id == &root.0, "{id}: {shown}");
    }
    let thread_layout =
        |query: &str| path(WRITE_CHANNEL, &format!("/threads/{weekly}/layout{query}"));
    let hidden = ok(&state, &thread_layout(""), READ_TOKEN).await;
    assert_eq!(hidden["entries"], serde_json::json!([]), "{hidden}");
    assert!(hidden["total"].is_null(), "{hidden}");
    let shown = ok(&state, &thread_layout("?include_system=true"), READ_TOKEN).await;
    assert_eq!(
        shown["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["id"].as_str().expect("an id").to_owned())
            .collect::<Vec<_>>(),
        [request.0.clone(), answer.0.clone()],
        "{shown}"
    );
    // The record's count isn't exact, so thread layout honestly answers
    // no total; the entries are the proof here.
    assert!(shown["total"].is_null(), "{shown}");
    assert!(
        state
            .store
            .system_thread(&channel, weekly)
            .await
            .expect("reads")
            .is_none(),
        "a layout read recorded the join"
    );

    let detail = |flag: &str| {
        path(
            WRITE_CHANNEL,
            &format!("/timeline?view=thread&thread_id={weekly}&limit=50{flag}"),
        )
    };
    let hidden = ok(&state, &detail(""), WRITE_TOKEN).await;
    assert!(
        texts(&hidden).is_empty(),
        "a deep link read the exchange as ordinary work: {hidden}"
    );
    assert!(
        hidden["notice"]
            .as_str()
            .is_some_and(|notice| notice.contains("Show system messages")),
        "{hidden}"
    );
    assert_eq!(hidden["has_more"], false, "{hidden}");
    let row = state
        .store
        .system_thread(&channel, weekly)
        .await
        .expect("reads")
        .expect("the detail recorded the joined thread");
    assert_eq!(row.week.as_deref(), Some("2026-12-21"), "{row:?}");
    assert_eq!(row.root_message_id, Some(root.clone()), "{row:?}");
    assert!(row.surfaced_ms.is_none(), "{row:?}");
    let shown = ok(&state, &detail("&include_system=true"), WRITE_TOKEN).await;
    assert!(
        texts(&shown)
            .iter()
            .any(|text| text.contains("Definition answer")),
        "{shown}"
    );
    assert!(
        shown["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter(|message| message["id"] == answer.0.as_str())
            .all(|message| message["thread"]["system"].is_object()),
        "{shown}"
    );
    let main = ok(
        &state,
        &path(WRITE_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&main),
        ["ordinary before", "ordinary root", "ordinary after"],
        "{main}"
    );

    // The owner joins in Discord. A thread with no system row couldn't
    // surface at all before the join, so this half is the one that says
    // the row the detail wrote is a real thread rather than a label.
    fake.seed_thread_at(
        &channel,
        "Ada",
        "Thanks, that definition works for me.",
        weekly,
        false,
        Some(&root),
        Some(T0 + 30 * MINUTE),
    );
    fill(&state, &clock, &[weekly]).await;
    let detail = ok(&state, &detail(""), WRITE_TOKEN).await;
    assert!(
        texts(&detail)
            .iter()
            .any(|text| text.contains("Definition answer"))
            && texts(&detail)
                .iter()
                .any(|text| text == "Thanks, that definition works for me."),
        "the owner's reply didn't surface the joined thread: {detail}"
    );
    assert!(detail["notice"].is_null(), "{detail}");
    assert!(
        detail["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .all(|message| message["thread"].get("system").is_none()),
        "a system stamp survived surfacing: {detail}"
    );
    assert!(
        state
            .store
            .system_thread(&channel, weekly)
            .await
            .expect("reads")
            .is_some_and(|row| row.surfaced_ms.is_some()),
        "the surfacing wasn't recorded"
    );
    let main = ok(
        &state,
        &path(WRITE_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    assert!(texts(&main).iter().any(|text| text == &title), "{main}");
    let layout = ok(&state, &layout("?view=main"), READ_TOKEN).await;
    assert_eq!(
        layout_ids(&layout),
        [after.0, root.0, ordinary.0, before.0],
        "{layout}"
    );
    assert!(
        layout_flags(&layout)
            .iter()
            .all(|flags| flags & system_bit == 0),
        "layout still priced the joined thread as infrastructure: {layout}"
    );
}

// --- `#3470` delta-2: Discord trace shapes and the index first ----------

/// Internal Discord fills for the trace fixtures below. Those reads class
/// nothing, so whatever a surface hides afterwards it derived itself;
/// `threads_first` fills the thread scopes before Main, which is the order
/// that leaves a trace root standing in the copy without a thread record.
async fn fill_discord_trace(
    state: &AppState,
    clock: &ManualClock,
    threads: &[&str],
    threads_first: bool,
) {
    clock.advance(MINUTE);
    let detail = |thread: &str| vibe_talk::threads::TimelineRequest {
        view: TimelineView::Thread,
        limit: 50,
        thread_id: Some(thread.to_owned()),
        ..Default::default()
    };
    let mut requests = Vec::new();
    if threads_first {
        requests.extend(threads.iter().map(|thread| detail(thread)));
    }
    requests.push(ask(TimelineView::Threads, 50));
    requests.push(ask(TimelineView::Main, 50));
    if !threads_first {
        requests.extend(threads.iter().map(|thread| detail(thread)));
    }
    for request in requests {
        in_band(state, WRITE_CHANNEL, request).await;
    }
    filled(state).await;
}

/// The Transcripts index as `(thread_id, agent, day, source)` rows.
fn index_rows(body: &Value) -> Vec<(String, String, String, String)> {
    body["transcripts"]
        .as_array()
        .expect("transcripts")
        .iter()
        .map(|row| {
            (
                row["thread_id"].as_str().expect("an id").to_owned(),
                row["agent"].as_str().expect("an agent").to_owned(),
                row["day"].as_str().expect("a day").to_owned(),
                row["source"].as_str().expect("a source").to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_threadless_discord_trace_hides_where_its_threaded_twin_does() {
    // The delta-2 blocker, in the shape the transcript phrase was added
    // for: Discord gives the trace root no thread record, its entry names
    // both halves, and the evidence carried the candidate and the join
    // together while the classifier asked only the weekly title. A
    // threaded twin beside it hid correctly, which is what makes the
    // comparison clean, and there's no store at all, so every surface
    // below derives the decision again rather than leaning on a row an
    // earlier one wrote.
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&testing::config_toml());
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let trace = "3000000000000000001";
    let twin = "3000000000000000002";
    let talk =
        "coordx main session trace, 2026-12-25 ET\nand why a long root discussing traces isn't one";
    let before = fake.seed_at(&channel, "Ada", "ordinary before", T0);
    let ordinary = fake.seed_thread_at(
        &channel,
        "Ada",
        "ordinary root",
        "9001",
        true,
        None,
        Some(T0 + MINUTE),
    );
    let ordinary_reply = fake.seed_thread_at(
        &channel,
        "someone",
        "ordinary reply",
        "9001",
        false,
        Some(&ordinary),
        Some(T0 + 2 * MINUTE),
    );
    let talk_id = fake.seed_at(&channel, "Ada", talk, T0 + 8 * MINUTE);
    let root = fake.seed_at(
        &channel,
        "agent-bot",
        "coordx main session trace, 2026-12-25 ET",
        T0 + 10 * MINUTE,
    );
    let entry = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "SECRET TRACE ENTRY",
        trace,
        false,
        Some(&root),
        Some(T0 + 12 * MINUTE),
    );
    // Nobody has answered this one, so no join can save it: it hides by
    // its own id, as its weekly twin already did.
    let unanswered = fake.seed_at(
        &channel,
        "agent-bot",
        "solo main session trace, 2026-12-25 ET",
        T0 + 13 * MINUTE,
    );
    let twin_root = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "coordx main session trace, 2026-12-24 ET",
        twin,
        true,
        None,
        Some(T0 + 14 * MINUTE),
    );
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "TWIN ENTRY",
        twin,
        false,
        Some(&twin_root),
        Some(T0 + 15 * MINUTE),
    );
    let after = fake.seed_at(&channel, "Ada", "ordinary after", T0 + 20 * MINUTE);
    let dir = TempDir::new("trace-discord-threadless");
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fill_discord_trace(&state, &clock, &[trace, "9001", twin], true).await;

    // Guards, so a hidden trace means the join classed it rather than the
    // copy never holding the shape.
    let held_root = state
        .message_cache
        .held_message(&channel, &root)
        .await
        .expect("the copy holds the root");
    assert!(
        held_root.thread.is_none(),
        "the fixture's root gained a thread: {held_root:?}"
    );
    let held_entry = state
        .message_cache
        .held_message(&channel, &entry)
        .await
        .expect("the copy holds the entry");
    assert_eq!(
        held_entry
            .thread
            .as_ref()
            .map(|thread| (thread.id.as_str(), thread.root_message_id.clone())),
        Some((trace, Some(root.clone()))),
        "{held_entry:?}"
    );
    assert!(state
        .message_cache
        .held_message(&channel, &unanswered)
        .await
        .is_some());

    // Layout first, in both views and both flag states: it holds no rows,
    // so only the resolved view can take the traces out of its counts.
    let layout = |query: &str| path(WRITE_CHANNEL, &format!("/layout{query}"));
    for flag in ["", "&include_system=true"] {
        let main = ok(&state, &layout(&format!("?view=main{flag}")), READ_TOKEN).await;
        assert_eq!(
            layout_ids(&main),
            [
                after.0.clone(),
                talk_id.0.clone(),
                ordinary.0.clone(),
                before.0.clone()
            ],
            "flag {flag}: {main}"
        );
        assert_eq!(main["total"], 4, "flag {flag}: {main}");
        let flat = ok(&state, &layout(&format!("?view=flat{flag}")), READ_TOKEN).await;
        assert_eq!(
            layout_ids(&flat),
            [
                after.0.clone(),
                talk_id.0.clone(),
                ordinary_reply.0.clone(),
                ordinary.0.clone(),
                before.0.clone()
            ],
            "flag {flag}: a trace entry stood in All's layout: {flat}"
        );
        assert_eq!(flat["total"], 5, "flag {flag}: {flat}");
    }
    let thread_layout = ok(
        &state,
        &path(WRITE_CHANNEL, &format!("/threads/{trace}/layout")),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        thread_layout["entries"],
        serde_json::json!([]),
        "{thread_layout}"
    );

    let timeline = |query: String| path(WRITE_CHANNEL, &format!("/timeline?{query}"));
    let main = ok(
        &state,
        &timeline("view=main&limit=50".to_owned()),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&main),
        ["ordinary before", "ordinary root", talk, "ordinary after"],
        "{main}"
    );
    assert_eq!(main["channel_summary"]["thread_count"], 1, "{main}");
    filled(&state).await;
    let flat = ok(
        &state,
        &timeline("view=flat&limit=50".to_owned()),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&flat),
        [
            "ordinary before",
            "ordinary root",
            "ordinary reply",
            talk,
            "ordinary after"
        ],
        "{flat}"
    );
    filled(&state).await;
    let list = ok(
        &state,
        &timeline("view=threads&limit=50".to_owned()),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(thread_ids(&list), ["9001"], "{list}");
    assert_eq!(list["channel_summary"]["thread_count"], 1, "{list}");
    filled(&state).await;

    for thread in [trace, twin] {
        let detail = ok(
            &state,
            &timeline(format!("view=thread&thread_id={thread}&limit=50")),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            texts(&detail).is_empty(),
            "{thread} leaked in detail: {detail}"
        );
        assert_eq!(detail["channel_summary"]["thread_count"], 1, "{detail}");
        filled(&state).await;
    }
    // Around the entry and around the unanswered root, which are the two
    // targets a bare id reaches without a thread to name.
    for target in [&entry, &unanswered, &root] {
        let around = ok(
            &state,
            &timeline(format!("view=flat&around={}&below=5&above=5", target.0)),
            WRITE_TOKEN,
        )
        .await;
        assert!(
            texts(&around).is_empty(),
            "around {target} leaked: {around}"
        );
        assert_eq!(around["around"]["held"], false, "around {target}: {around}");
        assert_eq!(
            around["has_threads"], true,
            "hiding the target took the ordinary thread with it: {around}"
        );
        filled(&state).await;
    }

    // And the index includes exactly the threads those surfaces excluded.
    // The unanswered root isn't there, since there's no thread to open.
    let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert_eq!(
        index_rows(&index),
        [
            (
                trace.to_owned(),
                "coordx".to_owned(),
                "2026-12-25".to_owned(),
                "title".to_owned()
            ),
            (
                twin.to_owned(),
                "coordx".to_owned(),
                "2026-12-24".to_owned(),
                "title".to_owned()
            ),
        ],
        "{index}"
    );
}

#[tokio::test]
async fn a_forum_trace_named_by_its_thread_hides_and_the_weekly_name_still_wins() {
    // The same hole one surface over (`#3470`): held-name evidence
    // searched only the weekly phrase, and a rooted summary read the
    // transcript title from the root's text rather than the name Discord
    // holds. The weekly side treats that name as the primary Discord
    // signal, so a forum trace hides like its weekly twin now — while a
    // long root discussing traces stays conversation, and a forum weekly
    // name whose root is itself a trace title stays system. No store, so
    // each surface derives it from the copy again.
    use vibe_talk::chat::ChatClient as _;
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&testing::config_toml());
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    fake.mark_thread_container(&channel);
    let weekly = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let trace_title = "coordx main session trace, 2026-12-25 ET";
    let talk_title = "solo main session trace, 2026-12-24 ET";
    let talk = format!("{talk_title}\nand why a long root discussing traces isn't one");
    let ordinary = fake
        .open_thread(&channel, "Weekly planning", "plan here", None)
        .await
        .expect("the forum opens it");
    let ordinary_reply = fake.seed_thread_at(
        &channel,
        "someone",
        "ordinary reply",
        &ordinary.id.0,
        false,
        Some(&ordinary.id),
        None,
    );
    let trace = fake
        .open_thread(&channel, trace_title, "first trace entry text", None)
        .await
        .expect("the forum opens it");
    let trace_reply = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "SECRET FORUM TRACE ENTRY",
        &trace.id.0,
        false,
        Some(&trace.id),
        None,
    );
    let conversation = fake
        .open_thread(&channel, talk_title, &talk, None)
        .await
        .expect("the forum opens it");
    let conversation_reply = fake.seed_thread_at(
        &channel,
        "someone",
        "traces are interesting",
        &conversation.id.0,
        false,
        Some(&conversation.id),
        None,
    );
    let both = fake
        .open_thread(&channel, &weekly, trace_title, None)
        .await
        .expect("the forum opens it");
    let both_reply = fake.seed_thread_at(
        &channel,
        "agent-bot",
        "definition answer",
        &both.id.0,
        false,
        Some(&both.id),
        None,
    );
    let dir = TempDir::new("trace-discord-forum");
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fill_discord_trace(
        &state,
        &clock,
        &[&ordinary.id.0, &trace.id.0, &conversation.id.0, &both.id.0],
        false,
    )
    .await;
    assert_eq!(
        state
            .message_cache
            .held_message(&channel, &trace.id)
            .await
            .expect("the copy holds the forum root")
            .content,
        "first trace entry text",
        "the root's own words could class it, so this isn't the name's case"
    );
    assert!(state
        .message_cache
        .held_message(&channel, &trace_reply)
        .await
        .is_some());

    let layout = |query: &str| path(WRITE_CHANNEL, &format!("/layout{query}"));
    let hidden = ok(&state, &layout("?view=flat"), READ_TOKEN).await;
    assert_eq!(
        layout_ids(&hidden),
        [
            conversation_reply.0.clone(),
            conversation.id.0.clone(),
            ordinary_reply.0.clone(),
            ordinary.id.0.clone()
        ],
        "{hidden}"
    );
    assert_eq!(hidden["total"], 4, "{hidden}");
    // Shown brings the weekly thread back and nothing else, which is the
    // veto and the trace in one answer.
    let shown = ok(
        &state,
        &layout("?view=flat&include_system=true"),
        READ_TOKEN,
    )
    .await;
    assert_eq!(
        layout_ids(&shown),
        [
            both_reply.0.clone(),
            both.id.0.clone(),
            conversation_reply.0.clone(),
            conversation.id.0.clone(),
            ordinary_reply.0.clone(),
            ordinary.id.0.clone()
        ],
        "{shown}"
    );
    let system_bit = u64::from(vibe_talk::channel_layout::FLAG_SYSTEM);
    for (id, flags) in layout_ids(&shown).iter().zip(layout_flags(&shown)) {
        assert_eq!(
            flags & system_bit != 0,
            id == &both.id.0 || id == &both_reply.0,
            "{id}: {shown}"
        );
    }

    let timeline = |query: String| path(WRITE_CHANNEL, &format!("/timeline?{query}"));
    let main = ok(
        &state,
        &timeline("view=main&limit=50".to_owned()),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(texts(&main), ["plan here", talk.as_str()], "{main}");
    assert_eq!(main["channel_summary"]["thread_count"], 2, "{main}");
    filled(&state).await;
    let shown = ok(
        &state,
        &timeline("view=main&limit=50&include_system=true".to_owned()),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        texts(&shown),
        ["plan here", talk.as_str(), trace_title],
        "{shown}"
    );
    filled(&state).await;

    let detail = ok(
        &state,
        &timeline(format!("view=thread&thread_id={}&limit=50", trace.id.0)),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&detail).is_empty(),
        "the forum trace leaked in detail: {detail}"
    );
    filled(&state).await;
    let shown = ok(
        &state,
        &timeline(format!(
            "view=thread&thread_id={}&limit=50&include_system=true",
            both.id.0
        )),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&shown).iter().any(|text| text == "definition answer"),
        "the weekly name didn't win its trace root: {shown}"
    );
    filled(&state).await;
    let around = ok(
        &state,
        &timeline(format!(
            "view=flat&around={}&below=5&above=5",
            trace_reply.0
        )),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&around).is_empty(),
        "around the entry leaked: {around}"
    );
    assert_eq!(around["around"]["held"], false, "{around}");

    let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
    assert_eq!(
        index_rows(&index),
        [(
            trace.id.0.clone(),
            "coordx".to_owned(),
            "2026-12-25".to_owned(),
            "title".to_owned()
        )],
        "{index}"
    );
}

#[tokio::test]
async fn the_transcripts_index_first_lists_what_the_copy_already_classes() {
    // `#3470`, the delta-2 major. The index read store rows first and
    // resolved only the channels they named, so opening it first answered
    // no transcripts beside a layout that had already hidden the trace —
    // the routing rule broken in the other direction. The index is the
    // first HTTP read of each deployment here, and the store-less one is
    // the half that never healed at all. Neither read records anything,
    // since resolving a view shouldn't turn an index into a writing one.
    for stored in [true, false] {
        let tag = if stored {
            "transcript-index-first"
        } else {
            "transcript-index-first-no-store"
        };
        let (state, _fake, _clock, _dir) = held_transcript_deployment(tag, stored).await;
        let trace = slack_fake::ts(600, 0);

        let index = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
        assert_eq!(
            index_rows(&index),
            [(
                trace.clone(),
                "liaison".to_owned(),
                "2026-11-18".to_owned(),
                "metadata".to_owned()
            )],
            "stored {stored}: the index first didn't list the trace: {index}"
        );
        assert_eq!(
            index["transcripts"][0]["channel"]["id"], SLACK_CH,
            "{index}"
        );
        if stored {
            assert!(
                stored_transcript(&state, &trace).await.is_none(),
                "an index read recorded the class it derived"
            );
        }

        // Layout agrees afterwards, and the index still does: the two
        // halves of the routing rule, in the order that used to split them.
        let layout = ok(&state, &channel_layout_path("?view=main"), READ_TOKEN).await;
        assert_eq!(layout["total"], 3, "stored {stored}: {layout}");
        assert!(!layout_ids(&layout).contains(&system_id(600).0), "{layout}");
        let again = ok(&state, "/api/v1/transcripts", WRITE_TOKEN).await;
        assert_eq!(index_rows(&again), index_rows(&index), "stored {stored}");
        if stored {
            assert!(stored_transcript(&state, &trace).await.is_none());
        }
    }
}

// --- `#3468`: search includes infrastructure only when asked ---------------

/// One search partition's texts, newest first as the answer carries them.
fn search_texts(body: &Value, field: &str) -> Vec<String> {
    body[field]
        .as_array()
        .map(|hits| {
            hits.iter()
                .map(|hit| hit["content"].as_str().expect("content").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A Slack copy whose classes nothing has recorded yet: ordinary hits
/// below a trace the copy's whole rows class, a weekly thread its title
/// classes, threadless roots of both kinds, and a placeholder on each side
/// of the weekly thread. Internal reads fill it and Slack refuses from
/// then on, so search is the first surface to derive any of it. The store
/// is asserted empty rather than assumed to be, and `stored: false` is the
/// deployment that has nowhere to remember a decision.
async fn held_search_deployment(
    tag: &str,
    stored: bool,
    owner_joined: bool,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    held_search_deployment_shifted(tag, stored, owner_joined, 0).await
}

/// [`held_search_deployment`] with every message `shift` seconds later
/// (`#3468`). The generated CLI's windows run back from the real clock —
/// `recent-activity` and `recap` offer no way to ask about 2023 — so its
/// test shifts the same channel to the present rather than growing a
/// second fixture that would drift from this one. The cache's clock moves
/// with the messages, or the copy would hold rows from its own future.
async fn held_search_deployment_shifted(
    tag: &str,
    stored: bool,
    owner_joined: bool,
    shift: i64,
) -> (AppState, slack_fake::Fake, Arc<ManualClock>, TempDir) {
    let ts = |at: i64| slack_fake::ts(shift + at, 0);
    let mut fixture = slack_fake::FakeState::default();
    let mut trace_root = slack_fake::profiled(
        &ts(600),
        "ULIAISON1",
        "liaison-bot",
        "liaison's day, renamed",
    );
    trace_root["metadata"] = trace_meta("root", "2026-11-18");
    fixture.history.insert(
        SLACK_CH.to_owned(),
        vec![
            slack_fake::profiled(&ts(0), "UADA00001", "Ada", "ordinary root"),
            slack_fake::profiled(&ts(60), "UADA00001", "Ada", "quokka ordinary one"),
            slack_fake::profiled(&ts(180), "UADA00001", "Ada", "quokka ordinary two"),
            trace_root,
            slack_fake::profiled(
                &ts(900),
                slack_fake::SELF_USER,
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ),
            slack_fake::profiled(
                &ts(1200),
                slack_fake::SELF_USER,
                "vibe-talk",
                &vibe_talk::system_threads::glossary_definition_title("2026-12-28"),
            ),
            slack_fake::profiled(
                &ts(1260),
                "ULIAISON1",
                "liaison-bot",
                "coordx main session trace, 2026-12-25 ET",
            ),
            slack_fake::profiled(&ts(1320), "UADA00001", "Ada", "ordinary after"),
        ],
    );
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &ts(0),
        slack_fake::profiled(&ts(120), SYSTEM_APP, "agent", "_Working…_"),
    );
    for n in [660, 720, 780] {
        let mut entry = slack_fake::profiled(
            &ts(n),
            "ULIAISON1",
            "liaison-bot",
            &format!("quokka trace entry {n}"),
        );
        entry["metadata"] = trace_meta("entry", "2026-11-18");
        slack_fake::add_reply_message(&mut fixture, SLACK_CH, &ts(600), entry);
    }
    for n in [960, 1020, 1080] {
        let mut answer = slack_fake::profiled(
            &ts(n),
            SYSTEM_APP,
            "agent",
            &format!("quokka definition answer {n}"),
        );
        if n == 1080 {
            // A trace-classed reply in the weekly thread: the copy carries
            // both classes, and the system row has to win or showing
            // system messages would put the answer in the trace bucket.
            answer["metadata"] = trace_meta("entry", "2026-12-21");
        }
        slack_fake::add_reply_message(&mut fixture, SLACK_CH, &ts(900), answer);
    }
    slack_fake::add_reply_message(
        &mut fixture,
        SLACK_CH,
        &ts(900),
        slack_fake::profiled(&ts(1140), SYSTEM_APP, "agent", "_Working…_"),
    );
    if owner_joined {
        slack_fake::add_reply_message(
            &mut fixture,
            SLACK_CH,
            &ts(900),
            slack_fake::profiled(
                &ts(1170),
                SYSTEM_OWNER,
                "Ada Lovelace",
                "quokka owner reply",
            ),
        );
    }
    let (mut state, fake, clock, dir) = slack_sequence_deployment_with(tag, fixture).await;
    clock.set(slack_ms(shift + 3_600));
    if !stored {
        state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    }
    fill_system_stage(&state, &clock, &[ts(0), ts(600), ts(900)]).await;
    // Guards: the copy really holds the classed rows, and nothing recorded
    // a class for either thread while filling it.
    let channel = ChannelId(SLACK_CH.to_owned());
    for at in [600, 780, 900, 1080, 1200, 1260] {
        assert!(
            state
                .message_cache
                .held_message(&channel, &system_id(shift + at))
                .await
                .is_some(),
            "the copy doesn't hold the row at {at}"
        );
    }
    if stored {
        assert!(stored_system(&state, &ts(900)).await.is_none());
        assert!(stored_transcript(&state, &ts(600)).await.is_none());
    }
    rate_limit(&fake, "conversations.history");
    rate_limit(&fake, "conversations.replies");
    (state, fake, clock, dir)
}

#[tokio::test]
async fn search_hides_system_without_spending_slots_and_shows_it_marked_when_asked() {
    // `#3468`, search first in each deployment. The old search cut every
    // channel to the limit, merged, and only then partitioned transcripts
    // from a carried stamp or a store row, so the answers and entries
    // newest here would have answered a limit of two with no ordinary hit
    // at all — and system traffic would have stood in `hits` unasked.
    for stored in [true, false] {
        let tag = if stored {
            "system-search"
        } else {
            "system-search-no-store"
        };
        let (state, _fake, _clock, _dir) = held_search_deployment(tag, stored, false).await;
        let search = |query: &str, rest: &str| format!("{}&{rest}", search_path(SLACK_CH, query));

        let hidden = ok(&state, &search("quokka", "limit=2"), READ_TOKEN).await;
        assert_eq!(
            hit_texts(&hidden),
            ["quokka ordinary two", "quokka ordinary one"],
            "stored {stored}: {hidden}"
        );
        assert_eq!(
            search_texts(&hidden, "transcript_hits"),
            ["quokka trace entry 780", "quokka trace entry 720"],
            "stored {stored}: the bucket didn't take its own limit: {hidden}"
        );
        assert_eq!(
            hidden["scopes"][0]["examined"], 9,
            "stored {stored}: hidden rows were tested: {hidden}"
        );
        assert_eq!(
            hidden["transcript_hits"][0]["thread"]["class"]["agent"], "liaison",
            "stored {stored}: {hidden}"
        );
        // The next answer goes on below the ordinary cut, and finds the
        // root the first one didn't test rather than repeating a hit.
        let resume = hidden["resume_below_ms"].as_i64().expect("more below");
        assert_eq!(resume, slack_ms(60), "stored {stored}: {hidden}");
        let next = ok(
            &state,
            &search("quokka", &format!("limit=2&below={resume}")),
            READ_TOKEN,
        )
        .await;
        assert!(hit_texts(&next).is_empty(), "stored {stored}: {next}");
        assert!(search_texts(&next, "transcript_hits").is_empty(), "{next}");

        // Absent and `false` are one answer, and `=1` isn't a spelling.
        let false_flag = ok(
            &state,
            &search("quokka", "limit=2&include_system=false"),
            READ_TOKEN,
        )
        .await;
        assert_eq!(false_flag, hidden, "stored {stored}");
        let (status, body) = call(
            &state,
            &search("quokka", "limit=2&include_system=1"),
            READ_TOKEN,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "stored {stored}: {body}");

        // Shown, the answers take the slots where they stand, marked, and
        // the stretch stops before any trace.
        let shown = ok(
            &state,
            &search("quokka", "limit=2&include_system=true"),
            READ_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&shown),
            [
                "quokka definition answer 1080",
                "quokka definition answer 1020"
            ],
            "stored {stored}: {shown}"
        );
        assert!(
            search_texts(&shown, "transcript_hits").is_empty(),
            "{shown}"
        );
        for hit in shown["hits"].as_array().expect("hits") {
            assert_eq!(
                hit["thread"]["system"]["kind"], "glossary_definitions",
                "stored {stored}: {hit}"
            );
            assert_eq!(hit["thread"]["system"]["source"], "title", "{hit}");
            assert!(hit.get("noise").is_none(), "absent is false: {hit}");
            assert!(
                hit["thread"].get("class").is_none(),
                "a trace class survived the system row: {hit}"
            );
            assert!(
                hit["thread"].get("unread_count").is_none(),
                "a shown system hit claimed read state: {hit}"
            );
        }
        // Every channel at once takes the same flag.
        let all = ok(
            &state,
            "/api/v1/search?q=quokka&tz=UTC&limit=2&include_system=true",
            READ_TOKEN,
        )
        .await;
        assert_eq!(hit_texts(&all), hit_texts(&shown), "stored {stored}: {all}");

        // Room for everything: system and ordinary share `hits` in time
        // order, and the bucket doesn't move.
        let whole = ok(
            &state,
            &search("quokka", "limit=10&include_system=true"),
            WRITE_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&whole),
            [
                "quokka definition answer 1080",
                "quokka definition answer 1020",
                "quokka definition answer 960",
                "quokka ordinary two",
                "quokka ordinary one",
            ],
            "stored {stored}: {whole}"
        );
        assert_eq!(search_texts(&whole, "transcript_hits").len(), 3, "{whole}");

        // The threadless roots, by the titles that classed them, and the
        // placeholders, judged from the same view that filtered the rows.
        let titles = ok(&state, &search("glossary", "limit=10"), READ_TOKEN).await;
        assert!(hit_texts(&titles).is_empty(), "stored {stored}: {titles}");
        let titles = ok(
            &state,
            &search("glossary", "limit=10&include_system=true"),
            READ_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&titles),
            [
                vibe_talk::system_threads::glossary_definition_title("2026-12-28"),
                vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ],
            "stored {stored}: {titles}"
        );
        let session = ok(&state, &search("session", "limit=10"), READ_TOKEN).await;
        assert!(hit_texts(&session).is_empty(), "stored {stored}: {session}");
        assert_eq!(
            search_texts(&session, "transcript_hits"),
            ["coordx main session trace, 2026-12-25 ET"],
            "stored {stored}: {session}"
        );
        let working = ok(&state, &search("Working", "limit=10"), READ_TOKEN).await;
        assert_eq!(
            working["hits"].as_array().expect("hits").len(),
            1,
            "{working}"
        );
        assert_eq!(working["hits"][0]["id"], system_id(120).0.as_str());
        assert_eq!(working["hits"][0]["noise"], true, "{working}");
        let working = ok(
            &state,
            &search("Working", "limit=10&include_system=true"),
            READ_TOKEN,
        )
        .await;
        let noise: Vec<(String, bool)> = working["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .map(|hit| {
                (
                    hit["id"].as_str().expect("id").to_owned(),
                    hit["noise"].as_bool().unwrap_or(false),
                )
            })
            .collect();
        assert_eq!(
            noise,
            [(system_id(1140).0, false), (system_id(120).0, true)],
            "stored {stored}: {working}"
        );

        // A copy read records no class, whichever token asked.
        if stored {
            assert!(stored_system(&state, &slack_fake::ts(900, 0))
                .await
                .is_none());
            assert!(stored_transcript(&state, &slack_fake::ts(600, 0))
                .await
                .is_none());
        }
        // `#3468` turned the capability on once search, the tools and the
        // CLI all honoured the flag, and it's true with a store and true
        // without one. The shown weekly roots stand beside the claim in
        // each deployment, because true on its own would also pass against
        // a server that had stopped filtering anything: these threads are
        // title-only in both halves, since no read above recorded a class.
        let config = ok(&state, "/api/v1/client-config", READ_TOKEN).await;
        assert_eq!(
            config["system_messages_supported"], true,
            "stored {stored}: {config}"
        );
        let titles = ok(
            &state,
            &search("glossary", "limit=10&include_system=true"),
            READ_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&titles),
            [
                vibe_talk::system_threads::glossary_definition_title("2026-12-28"),
                vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            ],
            "stored {stored}: the capability is true but the flag shows nothing: {titles}"
        );
        for hit in titles["hits"].as_array().expect("hits") {
            assert_eq!(hit["system"]["source"], "title", "stored {stored}: {hit}");
        }
    }
}

#[tokio::test]
async fn an_owner_reply_surfaces_the_weekly_thread_in_search_without_the_flag() {
    // `#3468`. Surfacing is re-derived from the held replies where there's
    // no store, and the search that derives it judges noise from the same
    // view, so the placeholder inside the thread carries its flag on the
    // first answer. The unanswered weekly root beside it stays hidden,
    // which is what proves the reply did it rather than the flag leaking.
    for stored in [true, false] {
        let tag = if stored {
            "system-search-surfaced"
        } else {
            "system-search-surfaced-no-store"
        };
        let (state, _fake, _clock, _dir) = held_search_deployment(tag, stored, true).await;
        let body = ok(
            &state,
            &format!("{}&limit=10", search_path(SLACK_CH, "quokka")),
            READ_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&body),
            [
                "quokka owner reply",
                "quokka definition answer 1080",
                "quokka definition answer 1020",
                "quokka definition answer 960",
                "quokka ordinary two",
                "quokka ordinary one",
            ],
            "stored {stored}: {body}"
        );
        for hit in body["hits"].as_array().expect("hits") {
            assert!(
                hit["thread"].get("system").is_none(),
                "stored {stored}: a surfaced hit kept its stamp: {hit}"
            );
        }
        assert_eq!(search_texts(&body, "transcript_hits").len(), 3, "{body}");

        let titles = ok(
            &state,
            &format!("{}&limit=10", search_path(SLACK_CH, "glossary")),
            READ_TOKEN,
        )
        .await;
        assert_eq!(
            hit_texts(&titles),
            [vibe_talk::system_threads::glossary_definition_title(
                "2026-12-21"
            )],
            "stored {stored}: {titles}"
        );
        let working = ok(
            &state,
            &format!("{}&limit=10", search_path(SLACK_CH, "Working")),
            READ_TOKEN,
        )
        .await;
        let noise: Vec<(String, bool)> = working["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .map(|hit| {
                (
                    hit["id"].as_str().expect("id").to_owned(),
                    hit["noise"].as_bool().unwrap_or(false),
                )
            })
            .collect();
        assert_eq!(
            noise,
            [(system_id(1140).0, true), (system_id(120).0, true)],
            "stored {stored}: {working}"
        );
        if stored {
            assert!(
                stored_system(&state, &slack_fake::ts(900, 0))
                    .await
                    .is_none(),
                "a read-scope search recorded the surfacing it derived"
            );
        }
    }
}

#[tokio::test]
async fn a_store_that_cant_answer_refuses_the_search_instead_of_showing_infrastructure() {
    // `#3468`. Loading fails closed everywhere, and search is no
    // exception worth making: guessing an empty classification would
    // return the definition answers as ordinary work exactly when
    // something's already wrong. The failure is one-shot, so the same
    // search answering cleanly afterwards is the control.
    let (mut state, _fake, _clock, _dir) =
        held_search_deployment("system-search-store-down", true, false).await;
    let store = Arc::new(vibe_talk::store::fake::FakeStore::new());
    state.store = store.clone();
    let channels = state.all_channels();
    let ask = vibe_talk::server_search::Ask {
        q: "quokka".to_owned(),
        limit: Some(2),
        ..Default::default()
    };
    // Directly, because `fail_next` fires on whatever operation comes
    // first and a router built for the call would spend it elsewhere.
    store.fail_next("the disk is gone");
    let refused =
        vibe_talk::server_search::search(&state, vibe_talk::auth::Scope::Read, channels, &ask)
            .await;
    assert!(
        matches!(refused, Err(vibe_talk::ops::OpError::Store(_))),
        "a store that can't answer searched anyway"
    );

    let uri = format!("{}&limit=2", search_path(SLACK_CH, "quokka"));
    let body = ok(&state, &uri, READ_TOKEN).await;
    assert_eq!(
        hit_texts(&body),
        ["quokka ordinary two", "quokka ordinary one"],
        "{body}"
    );
}

#[tokio::test]
async fn a_channel_whose_evidence_the_copy_refuses_is_one_scope_not_the_whole_search() {
    // `#3468`: the checked evidence read's refusal travels to its own
    // channel's scope, while the healthy channel beside it answers with
    // its infrastructure still hidden. The unrouted channel stands first,
    // so the hits' preparation has to find the second channel's view
    // rather than leaning on the classifications lining up without gaps.
    // This seam can't make a gate open between evidence and rows — the
    // sink's own test pins the checked read keeping its refusal — but it
    // does pin the search treating that refusal as one scope.
    let (state, _fake, _clock, _dir) =
        held_search_deployment("system-search-evidence-refused", false, false).await;
    let healthy = state
        .all_channels()
        .into_iter()
        .find(|channel| channel.id.as_str() == SLACK_CH)
        .expect("the held channel");
    let mut unrouted = healthy.clone();
    unrouted.id = ChannelId("C0000NOWHERE".to_owned());
    unrouted.label = "nowhere".to_owned();
    let answer = vibe_talk::server_search::search(
        &state,
        vibe_talk::auth::Scope::Read,
        vec![unrouted, healthy],
        &vibe_talk::server_search::Ask {
            q: "quokka".to_owned(),
            tz: Some("UTC".to_owned()),
            limit: Some(2),
            ..Default::default()
        },
    )
    .await
    .expect("one refused channel doesn't refuse the search");
    assert_eq!(answer.scopes.len(), 2);
    assert_eq!(answer.scopes[0].channel.id.as_str(), "C0000NOWHERE");
    assert_eq!(answer.scopes[0].state, "not_searched");
    assert_eq!(answer.scopes[0].reason, Some("not_kept"));
    assert_eq!(answer.scopes[0].examined, 0);
    assert_eq!(answer.scopes[1].channel.id.as_str(), SLACK_CH);
    assert_eq!(answer.scopes[1].state, "searched");
    assert_eq!(
        answer
            .hits
            .iter()
            .map(|hit| hit.content.as_str())
            .collect::<Vec<_>>(),
        ["quokka ordinary two", "quokka ordinary one"],
        "the healthy channel searched on classes only the store proved"
    );
    assert_eq!(answer.transcript_hits.len(), 2);
}

#[tokio::test]
async fn a_forum_name_classes_search_before_any_other_surface_reads_the_channel() {
    // `#3468`, the Discord shape a title candidate can't see: the provider
    // holds each thread's name apart from its first message, so only the
    // held name classes the trace and the weekly thread. Search is the
    // first HTTP read and there's no store, which is the half that used to
    // depend on what the owner opened first.
    use vibe_talk::chat::ChatClient as _;
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&testing::config_toml());
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    fake.mark_thread_container(&channel);
    let ordinary = fake
        .open_thread(&channel, "Weekly planning", "plan here", None)
        .await
        .expect("the forum opens it");
    fake.seed_thread_at(
        &channel,
        "someone",
        "quokka ordinary reply",
        &ordinary.id.0,
        false,
        Some(&ordinary.id),
        None,
    );
    let trace = fake
        .open_thread(
            &channel,
            "coordx main session trace, 2026-12-25 ET",
            "first trace entry text",
            None,
        )
        .await
        .expect("the forum opens it");
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "quokka forum trace entry",
        &trace.id.0,
        false,
        Some(&trace.id),
        None,
    );
    let weekly = fake
        .open_thread(
            &channel,
            &vibe_talk::system_threads::glossary_definition_title("2026-12-21"),
            "definition requests",
            None,
        )
        .await
        .expect("the forum opens it");
    fake.seed_thread_at(
        &channel,
        "agent-bot",
        "quokka definition answer",
        &weekly.id.0,
        false,
        Some(&weekly.id),
        None,
    );
    let dir = TempDir::new("system-search-forum");
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    fill_discord_trace(
        &state,
        &clock,
        &[&ordinary.id.0, &trace.id.0, &weekly.id.0],
        false,
    )
    .await;

    let hidden = ok(
        &state,
        &format!("{}&limit=1", search_path(WRITE_CHANNEL, "quokka")),
        READ_TOKEN,
    )
    .await;
    assert_eq!(hit_texts(&hidden), ["quokka ordinary reply"], "{hidden}");
    assert_eq!(
        search_texts(&hidden, "transcript_hits"),
        ["quokka forum trace entry"],
        "{hidden}"
    );
    let shown = ok(
        &state,
        &format!(
            "{}&limit=1&include_system=true",
            search_path(WRITE_CHANNEL, "quokka")
        ),
        READ_TOKEN,
    )
    .await;
    // The fake stamps every row with one snowflake millisecond, so a
    // limit of one keeps the whole millisecond in each partition. The
    // classification is this test's point; the slots are the Slack one's.
    assert_eq!(
        hit_texts(&shown),
        ["quokka definition answer", "quokka ordinary reply"],
        "{shown}"
    );
    assert_eq!(
        shown["hits"][0]["thread"]["system"]["source"], "title",
        "{shown}"
    );
    assert_eq!(
        search_texts(&shown, "transcript_hits"),
        ["quokka forum trace entry"],
        "{shown}"
    );
}

// --- `#3468`: every agent tool and CLI command honours the flag ------------

/// The message ids a tool answer lists, in the order it lists them. A
/// digest or page line opens with its id, while a ranked or searched one
/// names its kind first; both carry `| exact`, which no header does.
fn tool_line_ids(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains(" | exact "))
        .map(|line| {
            let fields: Vec<&str> = line.trim_start_matches('[').split(" | ").collect();
            match fields[0] {
                "BEST" | "ALTERNATIVE" | "HIT" => fields[1].to_owned(),
                id => id.to_owned(),
            }
        })
        .collect()
}

/// The one line of a tool answer that carries `id`.
fn tool_line<'a>(text: &'a str, id: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(" | exact ") && line.contains(id))
        .unwrap_or_else(|| panic!("no line for {id}: {text}"))
}

/// The ids of one JSON array of messages or entries, in order.
fn json_ids(rows: &Value) -> Vec<String> {
    rows.as_array()
        .expect("rows")
        .iter()
        .map(|row| row["id"].as_str().expect("an id").to_owned())
        .collect()
}

#[tokio::test]
async fn every_mcp_read_hides_system_traffic_until_the_flag_asks_for_it() {
    // `#3468`, through real MCP dispatch over the search fixture: an
    // ordinary thread with a placeholder, a trace with entries, an answered
    // weekly thread whose last reply is placeholder-shaped, an unanswered
    // weekly root at 1200, a threadless trace root at 1260, and ordinary
    // work after them, with Slack rate-limited from the fill on. The numbers
    // stand beside the rows in each state, because an answer that hid the
    // weekly text while counting it would pass a grep and still tell a
    // model the channel was busier than it is.
    //
    // The recent windows don't backfill. A digest and a find read the same
    // fixed stretch flagged or not, so they come back short rather than
    // reaching below it for ordinary work; what the flag changes there is
    // which rows of that stretch get a line or a candidacy.
    let (state, _fake, _clock, _dir) =
        held_search_deployment("system-mcp-tools", true, false).await;
    // Boxed sections, because one debug future holding every dispatch
    // overflowed the test thread's stack before it asserted anything.
    Box::pin(mcp_digest_and_page(&state)).await;
    Box::pin(mcp_find_search_read_and_count(&state)).await;
    Box::pin(mcp_activity_cache_copy(&state)).await;
}

/// The digest and page halves of the MCP check above.
async fn mcp_digest_and_page(state: &AppState) {
    let ids = |ats: &[i64]| ats.iter().map(|at| system_id(*at).0).collect::<Vec<_>>();
    let weekly = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let unanswered = vibe_talk::system_threads::glossary_definition_title("2026-12-28");

    // Digest, whole window first. Cached windows never claim to be the
    // whole channel, so `complete` stays false in both states and the
    // cursor stands at the raw oldest row the fetch reached.
    let hidden = agent_tool(
        state,
        "digest_channel",
        serde_json::json!({ "channel_id": SLACK_CH }),
    )
    .await;
    assert_eq!(
        tool_line_ids(&hidden),
        ids(&[0, 60, 180, 600, 660, 720, 780, 1260, 1320]),
        "{hidden}"
    );
    assert!(hidden.contains("the 9 most recent messages"), "{hidden}");
    assert!(!hidden.contains("the whole channel"), "{hidden}");
    assert!(
        hidden.contains(&format!("before={}.", system_id(0).0)),
        "{hidden}"
    );
    assert!(
        hidden.contains("One placeholder message"),
        "the ordinary placeholder stopped counting as noise: {hidden}"
    );
    assert!(!hidden.contains("definition answer"), "{hidden}");
    // A trace keeps its lines on this door, entries and threadless root alike.
    assert!(
        tool_line(&hidden, &system_id(1260).0).contains(" | unread]"),
        "{hidden}"
    );

    let shown = agent_tool(
        state,
        "digest_channel",
        serde_json::json!({ "channel_id": SLACK_CH, "include_system": true }),
    )
    .await;
    assert_eq!(
        tool_line_ids(&shown),
        ids(&[0, 60, 180, 600, 660, 720, 780, 900, 960, 1020, 1080, 1140, 1200, 1260, 1320]),
        "{shown}"
    );
    assert!(shown.contains("the 15 most recent messages"), "{shown}");
    assert!(!shown.contains("the whole channel"), "{shown}");
    assert!(
        shown.contains(&format!(
            "before={} and include_system=true.",
            system_id(0).0
        )),
        "the step back dropped the flag it was asked with: {shown}"
    );
    assert!(
        shown.contains("One placeholder message"),
        "the weekly Working… became noise beside its own thread: {shown}"
    );
    for at in [900, 960, 1020, 1080, 1140, 1200] {
        let line = tool_line(&shown, &system_id(at).0);
        assert!(line.contains(" | system]"), "{at}: {line}");
        assert!(
            !line.contains("unread") && !line.contains(" | read]"),
            "{at}: system traffic took a read state: {line}"
        );
    }
    // The unanswered root is the case `Message::system` exists for: nobody
    // replied to it, and it still arrives marked rather than as news.
    assert!(
        tool_line(&shown, &system_id(1200).0).ends_with(&unanswered),
        "{shown}"
    );

    // A short digest reads four Main roots and their replies either way.
    // Hidden, it holds two lines and reaches for nothing below them, while
    // its cursor still names the weekly root at the raw front of the fetch.
    let hidden = agent_tool(
        state,
        "digest_channel",
        serde_json::json!({ "channel_id": SLACK_CH, "limit": 4 }),
    )
    .await;
    assert_eq!(tool_line_ids(&hidden), ids(&[1260, 1320]), "{hidden}");
    assert!(hidden.contains("the 2 most recent messages"), "{hidden}");
    assert!(
        hidden.contains(&format!("before={}.", system_id(900).0)),
        "the cursor moved off the raw front of the fetch: {hidden}"
    );
    let shown = agent_tool(
        state,
        "digest_channel",
        serde_json::json!({ "channel_id": SLACK_CH, "limit": 4, "include_system": true }),
    )
    .await;
    assert_eq!(
        tool_line_ids(&shown),
        ids(&[900, 960, 1020, 1080, 1140, 1200, 1260, 1320]),
        "{shown}"
    );
    assert!(shown.contains("the 8 most recent messages"), "{shown}");
    assert!(
        shown.contains(&format!(
            "before={} and include_system=true.",
            system_id(900).0
        )),
        "{shown}"
    );

    // Page: the same four Main roots, short with the raw cursor when the
    // weekly roots are hidden. MCP asks about system traffic alone, so the
    // trace root stands here in both states; the CLI test pins the route
    // dropping it, beside this answer.
    let hidden = agent_tool(
        state,
        "read_page",
        serde_json::json!({ "channel_id": SLACK_CH, "limit": 4 }),
    )
    .await;
    assert_eq!(tool_line_ids(&hidden), ids(&[1260, 1320]), "{hidden}");
    assert!(hidden.contains("2 messages returned"), "{hidden}");
    assert!(
        hidden.contains(&format!("before={} to step back", system_id(900).0)),
        "a short page lost the cursor that gets past it: {hidden}"
    );
    let shown = agent_tool(
        state,
        "read_page",
        serde_json::json!({ "channel_id": SLACK_CH, "limit": 4, "include_system": true }),
    )
    .await;
    assert_eq!(
        tool_line_ids(&shown),
        ids(&[900, 1200, 1260, 1320]),
        "{shown}"
    );
    assert!(shown.contains("4 messages returned"), "{shown}");
    assert!(
        shown.contains(&format!(
            "before={} and include_system=true to step back",
            system_id(900).0
        )),
        "{shown}"
    );
    for at in [900, 1200] {
        assert!(
            tool_line(&shown, &system_id(at).0).contains(" | system]"),
            "{at}: {shown}"
        );
    }
    assert!(
        tool_line(&shown, &system_id(900).0).ends_with(&weekly),
        "{shown}"
    );
    assert!(
        tool_line(&shown, &system_id(1260).0).contains(" | unread]"),
        "{shown}"
    );
    // Unread never includes infrastructure, whatever the flag says.
    let unread = agent_tool(
        state,
        "read_page",
        serde_json::json!({
            "channel_id": SLACK_CH, "limit": 4,
            "include_system": true, "unread_only": true
        }),
    )
    .await;
    assert_eq!(tool_line_ids(&unread), ids(&[1260, 1320]), "{unread}");
    assert!(unread.contains("2 messages returned"), "{unread}");
    assert!(
        unread.contains(&format!("before={}", system_id(900).0)),
        "{unread}"
    );
}

/// Find, search, an explicit read, the cache count and the channel list.
async fn mcp_find_search_read_and_count(state: &AppState) {
    let ids = |ats: &[i64]| ats.iter().map(|at| system_id(*at).0).collect::<Vec<_>>();

    // Find: hidden envelopes are neither the match nor an alternative, and
    // `searched` doesn't count them — nine candidates of sixteen rows, the
    // placeholder already out. Shown, all three answers rank, marked.
    let hidden = agent_tool(
        state,
        "find_message",
        serde_json::json!({ "channel_id": SLACK_CH, "query": "definition" }),
    )
    .await;
    assert!(
        hidden.contains("No message among the 9 searched"),
        "{hidden}"
    );
    assert!(tool_line_ids(&hidden).is_empty(), "{hidden}");
    let shown = agent_tool(
        state,
        "find_message",
        serde_json::json!({
            "channel_id": SLACK_CH, "query": "definition", "include_system": true
        }),
    )
    .await;
    assert!(shown.contains("searched 15 messages"), "{shown}");
    assert_eq!(tool_line_ids(&shown), ids(&[1080, 1020, 960]), "{shown}");
    for at in [1080, 1020, 960] {
        assert!(
            tool_line(&shown, &system_id(at).0).contains(" | system]"),
            "{at}: {shown}"
        );
    }
    // The fixed window again: four roots and their replies leave two
    // candidates hidden, and the trace below the window isn't pulled in.
    let hidden = agent_tool(
        state,
        "find_message",
        serde_json::json!({ "channel_id": SLACK_CH, "query": "definition", "limit": 4 }),
    )
    .await;
    assert!(hidden.contains("the 2 searched"), "{hidden}");
    // Transcripts stay searchable on the terms they already were.
    let trace = agent_tool(
        state,
        "find_message",
        serde_json::json!({ "channel_id": SLACK_CH, "query": "session trace" }),
    )
    .await;
    assert!(trace.contains("searched 9 messages"), "{trace}");
    assert_eq!(
        tool_line_ids(&trace),
        ids(&[1260, 780, 720, 660]),
        "{trace}"
    );

    // Search: the core already dropped hidden hits in SQL, and the tool now
    // passes the flag and marks what it shows. Transcript hits stay a bucket
    // this tool never opens, flagged or not.
    let hidden = agent_tool(
        state,
        "search",
        serde_json::json!({ "channel_id": SLACK_CH, "query": "quokka", "limit": 2 }),
    )
    .await;
    assert!(hidden.contains("2 hit(s)"), "{hidden}");
    assert_eq!(tool_line_ids(&hidden), ids(&[180, 60]), "{hidden}");
    let shown = agent_tool(
        state,
        "search",
        serde_json::json!({
            "channel_id": SLACK_CH, "query": "quokka", "limit": 10, "include_system": true
        }),
    )
    .await;
    assert!(shown.contains("5 hit(s)"), "{shown}");
    assert_eq!(
        tool_line_ids(&shown),
        ids(&[1080, 1020, 960, 180, 60]),
        "a trace entry reached the tool through the bucket: {shown}"
    );
    for at in [1080, 1020, 960] {
        assert!(
            tool_line(&shown, &system_id(at).0).contains(" | system | "),
            "{at}: {shown}"
        );
    }
    for at in [180, 60] {
        assert!(
            !tool_line(&shown, &system_id(at).0).contains(" | system"),
            "{at}: {shown}"
        );
    }
    let titles = agent_tool(
        state,
        "search",
        serde_json::json!({ "channel_id": SLACK_CH, "query": "glossary", "limit": 10 }),
    )
    .await;
    assert!(titles.contains("0 hit(s)"), "{titles}");
    let titles = agent_tool(
        state,
        "search",
        serde_json::json!({
            "channel_id": SLACK_CH, "query": "glossary", "limit": 10, "include_system": true
        }),
    )
    .await;
    assert_eq!(tool_line_ids(&titles), ids(&[1200, 900]), "{titles}");
    assert!(
        tool_line(&titles, &system_id(1200).0).contains(" | system | "),
        "{titles}"
    );

    // An explicit ask stays explicit, with no flag on the tool to ask again:
    // the unanswered root and a reply whose root only the copy holds both
    // come back marked system rather than unread, and a trace keeps the
    // read state infrastructure never takes.
    for at in [1200, 1080] {
        let read = agent_tool(
            state,
            "read_message",
            serde_json::json!({ "channel_id": SLACK_CH, "message_id": system_id(at).0 }),
        )
        .await;
        assert_eq!(tool_line_ids(&read), ids(&[at]), "{read}");
        let line = tool_line(&read, &system_id(at).0);
        assert!(line.contains(" | system]"), "{at}: {line}");
        assert!(!line.contains("unread"), "{at}: {line}");
    }
    let read = agent_tool(
        state,
        "read_message",
        serde_json::json!({ "channel_id": SLACK_CH, "message_id": system_id(1260).0 }),
    )
    .await;
    assert!(
        tool_line(&read, &system_id(1260).0).contains(" | unread]"),
        "{read}"
    );

    // Count, on the cache path a tool caller's `since` takes. The span holds
    // four Main roots and the cap is four, so the two weekly roots spend half
    // the ceiling when they're shown; hidden, the count is the trace and the
    // ordinary root, and the copy's coverage still makes both answers lower
    // bounds rather than totals. A cap the weekly roots alone push the raw
    // span past is the check below this one, since that's where the copy
    // has to be asked for more than the cap plus one.
    let since = vibe_talk::clock::iso_from_ms(slack_ms(700));
    let hidden = agent_tool(
        state,
        "count_messages",
        serde_json::json!({ "channel_id": SLACK_CH, "since": since, "cap": 4 }),
    )
    .await;
    assert!(
        hidden.contains(&format!("holds AT LEAST 2 messages since {since}")),
        "{hidden}"
    );
    assert!(
        hidden.contains("Counted from this server's copy"),
        "{hidden}"
    );
    let shown = agent_tool(
        state,
        "count_messages",
        serde_json::json!({
            "channel_id": SLACK_CH, "since": since, "cap": 4, "include_system": true
        }),
    )
    .await;
    assert!(
        shown.contains(&format!("holds AT LEAST 4 messages since {since}")),
        "{shown}"
    );
    assert!(shown.contains("Counted from this server's copy"), "{shown}");

    // Nothing to filter, and no flag offered for it.
    let channels = agent_tool(state, "list_channels", serde_json::json!({})).await;
    assert!(channels.contains(SLACK_CH), "{channels}");
}

/// Activity from the cache copy, dismissal last so nothing above sees it.
async fn mcp_activity_cache_copy(state: &AppState) {
    let ids = |ats: &[i64]| ats.iter().map(|at| system_id(*at).0).collect::<Vec<_>>();
    let unanswered = vibe_talk::system_threads::glossary_definition_title("2026-12-28");

    // Activity's cache copy, through `ops` at the fixtures' clock, since a
    // tool call would count its hours back from the real one and find 2023
    // empty. The copy carries the channel whole, so counted, noise, the
    // newest message and the lines all have to agree about the flag.
    let hidden = slack_catch_up(state, 12, false, false).await;
    let part = &hidden.channels[0];
    assert!(
        matches!(part.currency, vibe_talk::ops::Currency::Cached { .. }),
        "the catch-up didn't answer from the cache: {:?}",
        part.currency
    );
    let read = part.read.as_ref().expect("answered");
    assert_eq!((read.counted, read.noise, read.owners), (9, 1, 0));
    assert!(!read.complete, "a cache copy claimed the whole channel");
    assert_eq!(
        read.messages
            .iter()
            .map(|m| m.id.0.clone())
            .collect::<Vec<_>>(),
        ids(&[0, 60, 180, 600, 660, 720, 780, 1260, 1320])
    );
    assert!(read.messages.iter().all(|m| m.system.is_none()));
    assert_eq!(
        read.newest
            .as_ref()
            .map(|n| (n.at_ms, n.entry.summary.as_str())),
        Some((slack_ms(1320), "ordinary after"))
    );

    let shown = slack_catch_up(state, 12, false, true).await;
    let read = shown.channels[0].read.as_ref().expect("answered");
    assert_eq!((read.counted, read.noise, read.owners), (15, 1, 0));
    assert!(!read.complete);
    // Ten lines of fifteen counted: the per-channel limit cuts the oldest,
    // and the weekly exchange stands whole inside what remains.
    assert_eq!(
        read.messages
            .iter()
            .map(|m| m.id.0.clone())
            .collect::<Vec<_>>(),
        ids(&[720, 780, 900, 960, 1020, 1080, 1140, 1200, 1260, 1320])
    );
    for message in &read.messages {
        let system = [900, 960, 1020, 1080, 1140, 1200]
            .iter()
            .any(|at| system_id(*at) == message.id);
        assert_eq!(
            message.system.as_ref().map(|s| s.kind.as_str()),
            system.then_some("glossary_definitions"),
            "{}: {:?}",
            message.content,
            message.system
        );
        assert!(
            !system || !read.read.contains(&message.id),
            "{} took a read state",
            message.content
        );
    }
    // The entry beside the message carries the same stamp, unanswered root
    // included: a digest line has no thread of its own to read one from.
    let entry = read
        .entries
        .iter()
        .find(|e| e.id == system_id(1200).0)
        .expect("the unanswered root has a line");
    assert_eq!(entry.summary, unanswered);
    assert_eq!(
        entry.system.as_ref().map(|s| s.source.as_str()),
        Some("title")
    );
    assert_eq!(
        read.newest.as_ref().map(|n| n.entry.summary.as_str()),
        Some("ordinary after")
    );

    // With the newest ordinary message Done, unread is a real filter rather
    // than a copy of the whole window — and it excludes infrastructure even
    // when the caller asked to see it, because a weekly envelope's marks are
    // dropped on the way out and that used to leave it standing as unread.
    let (status, body) = post(
        state,
        &path(SLACK_CH, "/dismiss"),
        &serde_json::json!({ "messages": [system_id(1320).0] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1, "{body}");
    for show in [false, true] {
        let unread = slack_catch_up(state, 12, true, show).await;
        let read = unread.channels[0].read.as_ref().expect("answered");
        assert_eq!((read.counted, read.noise), (8, 1), "show {show}");
        assert_eq!(
            read.messages
                .iter()
                .map(|m| m.id.0.clone())
                .collect::<Vec<_>>(),
            ids(&[0, 60, 180, 600, 660, 720, 780, 1260]),
            "show {show}"
        );
        assert!(read.read.is_empty(), "show {show}");
    }
    let shown = slack_catch_up(state, 12, false, true).await;
    let read = shown.channels[0].read.as_ref().expect("answered");
    assert_eq!(read.counted, 15);
    assert_eq!(
        read.read.iter().collect::<Vec<_>>(),
        [&system_id(1320)],
        "only the ordinary dismissal is a read state here"
    );
}

#[tokio::test]
async fn a_cache_count_weekly_roots_push_over_the_cap_doesnt_go_to_a_refusing_slack() {
    // `#3468`, on the search fixture: since 700 the span holds four Main
    // roots, the answered and unanswered weekly ones at 900 and 1200 beside
    // the trace and the ordinary root, and the cap is two. The first ask of
    // three raw rows therefore ends inside the span and so does the second,
    // which is what makes this sharper than one weekly root over the cap —
    // the copy has to grow by the hidden rows it has shown twice before the
    // trace root at 600 proves it reaches past the span. Slack is refusing
    // history and replies from the fill on, so a count that fell through
    // would meet the rate limit instead of answering, and the calls are
    // counted besides: the test credential starts no refresh behind its
    // answer, so nothing but the count itself could reach Slack here.
    let (state, fake, _clock, _dir) =
        held_search_deployment("system-count-cache-cap", true, false).await;
    async fn tally(
        state: &AppState,
        since: &str,
        include_system: bool,
    ) -> vibe_talk::ops::MessageCount {
        tally_capped(state, since, 2, include_system).await
    }
    async fn tally_capped(
        state: &AppState,
        since: &str,
        cap: u32,
        include_system: bool,
    ) -> vibe_talk::ops::MessageCount {
        vibe_talk::read_reason::ReadReason::Tool
            .scope(vibe_talk::ops::count_within(
                state,
                vibe_talk::auth::Scope::TestRead,
                SLACK_CH,
                Some(since),
                None,
                Some(cap),
                include_system,
            ))
            .await
            .expect("the count answers")
    }
    let since = vibe_talk::clock::iso_from_ms(slack_ms(700));
    let history = fake.calls("conversations.history");
    let replies = fake.calls("conversations.replies");

    let hidden = tally(&state, &since, false).await;
    assert_eq!(
        (hidden.counted, hidden.noise, hidden.cap),
        (2, 0, 2),
        "{hidden:?}"
    );
    assert!(
        hidden.at_least && hidden.as_of.is_some(),
        "the copy's coverage still makes this a lower bound, said as of its listing: \
         {hidden:?}"
    );
    assert_eq!(
        hidden.oldest_seen,
        Some(system_id(900)),
        "the ends stay raw, so the oldest is the weekly root the count didn't count"
    );
    assert_eq!(hidden.newest_seen, Some(system_id(1320)));
    assert_eq!(
        (
            fake.calls("conversations.history"),
            fake.calls("conversations.replies")
        ),
        (history, replies),
        "hidden roots sent a span the copy held whole to a refusing Slack"
    );

    // A `since` before the first message, while Slack still refuses
    // (`#3468`): the copy reaches the channel's start, so it holds the
    // span whole even though no row stands before the boundary to prove
    // the reach the ordinary way. Breaking to the provider here met the
    // rate limit for a channel the copy already had.
    let whole = tally_capped(
        &state,
        &vibe_talk::clock::iso_from_ms(slack_ms(-3_600)),
        500,
        false,
    )
    .await;
    assert_eq!(
        (whole.counted, whole.noise),
        (6, 0),
        "every Main root but the two weekly ones: {whole:?}"
    );
    assert!(
        whole.as_of.is_some(),
        "the copy answered it, dated by its listing: {whole:?}"
    );
    assert_eq!(
        (
            fake.calls("conversations.history"),
            fake.calls("conversations.replies")
        ),
        (history, replies),
        "a copy at the channel's start sent its own span to a refusing Slack"
    );

    // Shown, the same roots spend the cap where they stand: the first ask is
    // already over it in rows this reader may see, nothing enlarges, and
    // the provider's walk is what answers. Slack answers again for this
    // half, since the point is where the count goes rather than how long a
    // rate limit takes to say no.
    fake.with(|fixture| fixture.rate_limit_many.clear());
    let shown = tally(&state, &since, true).await;
    assert_eq!(
        (shown.counted, shown.noise, shown.cap),
        (2, 0, 2),
        "{shown:?}"
    );
    assert!(
        shown.at_least && shown.as_of.is_none(),
        "the cap stopped an upstream walk, so there's no copy to date it by: {shown:?}"
    );
    assert_eq!(
        shown.oldest_seen,
        Some(system_id(1260)),
        "the walk stopped two roots down, weekly roots still below it"
    );
    assert_eq!(shown.newest_seen, Some(system_id(1320)));
    assert!(
        fake.calls("conversations.history") > history,
        "the shown count didn't go upstream at all"
    );
}

/// One generated subcommand, run as the binary runs it: the manifest entry
/// by its subcommand name, the caller's arguments, and a loopback server
/// with a token file. The error is its exact text, since three of these
/// commands don't work at all and a vaguer assertion would pass against a
/// different failure.
async fn generated_cli(
    server: &str,
    token: &std::path::Path,
    name: &str,
    args: &[&str],
) -> Result<String, String> {
    let tool = vibe_talk::tool_cli::generated_tools()
        .into_iter()
        .find(|tool| vibe_talk::tool_cli::subcommand_name(tool) == name)
        .unwrap_or_else(|| panic!("{name} isn't a generated subcommand"));
    let mut argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    argv.extend([
        "--server".to_owned(),
        server.to_owned(),
        "--token-file".to_owned(),
        token.display().to_string(),
    ]);
    vibe_talk::tool_cli::run(&tool, argv)
        .await
        .map_err(|error| format!("{error:#}"))
}

#[tokio::test]
async fn the_generated_cli_and_handwritten_readers_honour_include_system() {
    // `#3468`. The generated subcommands build HTTP requests from the
    // manifest rather than calling the MCP executor, so a manifest argument
    // only does anything once each route declares it — which is why this
    // runs every one of them through the real router on a loopback socket,
    // with the counts beside the rows. The channel is the search fixture
    // shifted to the present, because `recent-activity` and `recap` count
    // their windows back from the real clock, and Slack answers again here:
    // the REST find and count read the provider, unlike their cache-first
    // tool twins.
    let shift = vibe_talk::ops::now_ms() / 1000 - slack_fake::BASE_SECS - 1800;
    let (state, fake, _clock, dir) =
        held_search_deployment_shifted("system-generated-cli", true, false, shift).await;
    fake.with(|fixture| fixture.rate_limit_many.clear());
    let id = |at: i64| system_id(shift + at).0;
    let ids = |ats: &[i64]| ats.iter().map(|at| id(*at)).collect::<Vec<_>>();
    // A document the weekly answer linked, in the index before anything
    // asks for it: without one, the broken document commands below would
    // answer the same 404 a working command gives an unknown key.
    let document_key = "github:octo/widgets@main:docs/report.md";
    state.documents.index.apply_message(
        SLACK_CH,
        &id(1080),
        Some(slack_ms(shift + 1080)),
        "agent",
        Some(&slack_fake::ts(shift + 900, 0)),
        "[report](https://github.com/octo/widgets/blob/main/docs/report.md)",
    );
    assert!(
        state.documents.index.get(document_key).is_some(),
        "the control document isn't in the index"
    );

    let app = vibe_talk::http::router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server = format!("http://127.0.0.1:{port}");
    let read_token = dir.path().join("read-token");
    std::fs::write(&read_token, format!("{READ_TOKEN}\n")).expect("token");
    let write_token = dir.path().join("write-token");
    std::fs::write(&write_token, format!("{WRITE_TOKEN}\n")).expect("token");
    let json = |text: String| serde_json::from_str::<Value>(&text).expect("the CLI printed JSON");

    // Recent activity, as digest lines. Whether the cache or the read
    // behind it answers, the counted, the noise and the lines agree; the
    // copy's age isn't asserted, since that race isn't this slice's.
    let hidden = json(
        generated_cli(
            &server,
            &read_token,
            "recent-activity",
            &["--hours", "24", "--json"],
        )
        .await
        .expect("recent-activity runs"),
    );
    let part = &hidden["channels"][0];
    assert_eq!(part["counted"], 9, "{hidden}");
    assert_eq!(part["noise"], 1, "{hidden}");
    assert_eq!(
        json_ids(&part["entries"]),
        ids(&[0, 60, 180, 600, 660, 720, 780, 1260, 1320]),
        "{hidden}"
    );
    assert!(part["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .all(|entry| entry.get("system").is_none()));
    assert_eq!(hidden["newest"]["entry"]["id"], id(1320), "{hidden}");
    let shown = json(
        generated_cli(
            &server,
            &read_token,
            "recent-activity",
            &["--hours", "24", "--include-system", "--json"],
        )
        .await
        .expect("recent-activity runs flagged"),
    );
    let part = &shown["channels"][0];
    assert_eq!(part["counted"], 15, "{shown}");
    assert_eq!(part["noise"], 1, "{shown}");
    assert_eq!(
        json_ids(&part["entries"]),
        ids(&[720, 780, 900, 960, 1020, 1080, 1140, 1200, 1260, 1320]),
        "{shown}"
    );
    for entry in part["entries"].as_array().expect("entries") {
        let system = ids(&[900, 960, 1020, 1080, 1140, 1200])
            .contains(&entry["id"].as_str().expect("an id").to_owned());
        assert_eq!(
            entry.get("system").is_some(),
            system,
            "a digest entry lost or gained its stamp: {entry}"
        );
        if system {
            assert_eq!(entry["system"]["kind"], "glossary_definitions", "{entry}");
        }
    }
    assert_eq!(shown["newest"]["entry"]["id"], id(1320), "{shown}");
    // Plain output finds no whole messages in a digest answer and prints it
    // whole, so the entries' own stamps are what a reader sees there.
    let plain = generated_cli(
        &server,
        &read_token,
        "recent-activity",
        &["--hours", "24", "--include-system"],
    )
    .await
    .expect("recent-activity runs plain");
    assert!(plain.contains("\"system\""), "{plain}");
    assert!(plain.contains("glossary_definitions"), "{plain}");

    let channels = json(
        generated_cli(&server, &read_token, "list-channels", &["--json"])
            .await
            .expect("list-channels runs"),
    );
    assert_eq!(channels["channels"].as_array().expect("channels").len(), 1);
    assert_eq!(channels["channels"][0]["id"], SLACK_CH, "{channels}");

    // The transcript split, pinned in both directions in one place. MCP's
    // read_page asks about system traffic alone and keeps the trace root;
    // the route behind read-page drops transcripts always, so the flag
    // brings the weekly roots back there and nothing else. A transcript is
    // work the owner asked an agent to do, held in its own view rather than
    // hidden, and dropping it from the tools would be a change nobody asked
    // for — but the divergence has to be a decision, not an accident of
    // which door a caller used.
    let hidden = json(
        generated_cli(
            &server,
            &read_token,
            "read-page",
            &["--channel-id", SLACK_CH, "--limit", "4", "--json"],
        )
        .await
        .expect("read-page runs"),
    );
    assert_eq!(json_ids(&hidden["messages"]), ids(&[1320]), "{hidden}");
    assert_eq!(hidden["returned"], 1, "{hidden}");
    assert_eq!(hidden["has_more"], true, "{hidden}");
    assert_eq!(
        hidden["next_before"],
        id(900),
        "the cursor left the raw front of the page: {hidden}"
    );
    assert!(hidden["dismissed"].as_array().is_some_and(Vec::is_empty));
    let shown = json(
        generated_cli(
            &server,
            &read_token,
            "read-page",
            &[
                "--channel-id",
                SLACK_CH,
                "--limit",
                "4",
                "--include-system",
                "--json",
            ],
        )
        .await
        .expect("read-page runs flagged"),
    );
    assert_eq!(
        json_ids(&shown["messages"]),
        ids(&[900, 1200, 1320]),
        "the flag brought a transcript back over REST: {shown}"
    );
    assert_eq!(shown["returned"], 3, "{shown}");
    assert_eq!(shown["has_more"], true, "{shown}");
    assert_eq!(shown["next_before"], id(900), "{shown}");
    // The unanswered root, shown and marked on the message itself.
    let root = &shown["messages"][1];
    assert_eq!(root["id"], id(1200), "{root}");
    assert_eq!(root["thread"]["reply_count"], 0, "{root}");
    assert_eq!(root["system"]["kind"], "glossary_definitions", "{root}");
    assert_eq!(root["system"]["source"], "title", "{root}");
    assert!(shown["dismissed"].as_array().is_some_and(Vec::is_empty));
    // The same page over MCP, where the trace root stands in both states.
    for (show, expected) in [
        (false, ids(&[1260, 1320])),
        (true, ids(&[900, 1200, 1260, 1320])),
    ] {
        let page = agent_tool(
            &state,
            "read_page",
            serde_json::json!({ "channel_id": SLACK_CH, "limit": 4, "include_system": show }),
        )
        .await;
        assert_eq!(
            tool_line_ids(&page),
            expected,
            "show {show}: MCP lost the trace the route drops: {page}"
        );
        assert!(page.contains(&format!("before={}", id(900))), "{page}");
    }
    // Plain output marks shown infrastructure in the line itself.
    let plain = generated_cli(
        &server,
        &read_token,
        "read-page",
        &["--channel-id", SLACK_CH, "--limit", "4", "--include-system"],
    )
    .await
    .expect("read-page runs plain");
    let marked: Vec<&str> = plain
        .lines()
        .filter(|line| line.contains("[system: glossary_definitions]"))
        .collect();
    assert_eq!(marked.len(), 2, "{plain}");
    assert!(plain.contains("ordinary after"), "{plain}");
    assert!(!plain.contains("session trace"), "{plain}");

    // Count on the two paths REST reaches. With no instant the walk reads
    // one batch whole and exhausts the channel, so a cap of three still
    // answers the channel's six or eight roots exactly, raw ends included.
    for (flag, counted) in [(&[][..], 6), (&["--include-system"][..], 8)] {
        let mut args = vec!["--channel-id", SLACK_CH, "--cap", "3"];
        args.extend_from_slice(flag);
        args.push("--json");
        let tally = json(
            generated_cli(&server, &read_token, "count-messages", &args)
                .await
                .expect("count-messages runs"),
        );
        assert_eq!(tally["counted"], counted, "{flag:?}: {tally}");
        assert_eq!(tally["at_least"], false, "{flag:?}: {tally}");
        assert_eq!(tally["cap"], 3, "{tally}");
        assert_eq!(tally["noise"], 0, "{tally}");
        assert_eq!(tally["oldest_seen"], id(0), "{tally}");
        assert_eq!(tally["newest_seen"], id(1320), "{tally}");
    }
    // Since an instant, Slack reads by time itself, and this is where the
    // cap proves itself. The span holds five roots, two of them weekly, at
    // a cap of three: shown, the walk stops on the unanswered root with a
    // lower bound, while hidden roots don't spend the cap, so the same walk
    // reaches the trace root below them and the provider proves it done.
    let since = vibe_talk::clock::iso_from_ms(slack_ms(shift + 300));
    let hidden = json(
        generated_cli(
            &server,
            &read_token,
            "count-messages",
            &[
                "--channel-id",
                SLACK_CH,
                "--since",
                &since,
                "--cap",
                "3",
                "--json",
            ],
        )
        .await
        .expect("a range count runs"),
    );
    assert_eq!(hidden["counted"], 3, "{hidden}");
    assert_eq!(
        hidden["at_least"], false,
        "hidden roots spent the cap and left a lower bound standing: {hidden}"
    );
    assert_eq!(hidden["oldest_seen"], id(600), "{hidden}");
    assert_eq!(hidden["newest_seen"], id(1320), "{hidden}");
    let shown = json(
        generated_cli(
            &server,
            &read_token,
            "count-messages",
            &[
                "--channel-id",
                SLACK_CH,
                "--since",
                &since,
                "--cap",
                "3",
                "--include-system",
                "--json",
            ],
        )
        .await
        .expect("a range count runs flagged"),
    );
    assert_eq!(shown["counted"], 3, "{shown}");
    assert_eq!(shown["at_least"], true, "{shown}");
    assert_eq!(
        shown["oldest_seen"],
        id(1200),
        "the cap didn't stop the shown walk on the weekly root: {shown}"
    );

    // Find, over the provider's recent window this time: the body field
    // carries the flag, and searched follows the candidates.
    let hidden = json(
        generated_cli(
            &server,
            &read_token,
            "find-message",
            &["--channel-id", SLACK_CH, "--query", "definition", "--json"],
        )
        .await
        .expect("find-message runs"),
    );
    assert!(hidden["best"].is_null(), "{hidden}");
    assert!(hidden["alternatives"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(hidden["searched"], 9, "{hidden}");
    let shown = json(
        generated_cli(
            &server,
            &read_token,
            "find-message",
            &[
                "--channel-id",
                SLACK_CH,
                "--query",
                "definition",
                "--include-system",
                "--json",
            ],
        )
        .await
        .expect("find-message runs flagged"),
    );
    assert_eq!(shown["searched"], 15, "{shown}");
    assert_eq!(shown["best"]["message"]["id"], id(1080), "{shown}");
    assert_eq!(
        shown["best"]["message"]["system"]["kind"], "glossary_definitions",
        "{shown}"
    );
    let alternatives: Vec<String> = shown["alternatives"]
        .as_array()
        .expect("alternatives")
        .iter()
        .map(|candidate| {
            assert!(candidate["message"].get("system").is_some(), "{candidate}");
            candidate["message"]["id"]
                .as_str()
                .expect("an id")
                .to_owned()
        })
        .collect();
    assert_eq!(alternatives, ids(&[1020, 960]), "{shown}");
    let plain = generated_cli(
        &server,
        &read_token,
        "find-message",
        &[
            "--channel-id",
            SLACK_CH,
            "--query",
            "definition",
            "--include-system",
        ],
    )
    .await
    .expect("find-message runs plain");
    assert_eq!(
        plain.matches("[system: glossary_definitions]").count(),
        3,
        "{plain}"
    );
    // A trace is still the best match for its own description.
    let trace = json(
        generated_cli(
            &server,
            &read_token,
            "find-message",
            &[
                "--channel-id",
                SLACK_CH,
                "--query",
                "session trace",
                "--json",
            ],
        )
        .await
        .expect("find-message finds a trace"),
    );
    assert_eq!(trace["best"]["message"]["id"], id(1260), "{trace}");
    assert_eq!(trace["searched"], 9, "{trace}");

    // Read by id takes no flag, because naming a message is the ask: the
    // unanswered root comes back stamped, and plain output marks it.
    let read = json(
        generated_cli(
            &server,
            &read_token,
            "read-message",
            &[
                "--channel-id",
                SLACK_CH,
                "--message-id",
                &id(1200),
                "--json",
            ],
        )
        .await
        .expect("read-message runs"),
    );
    assert_eq!(read["message"]["id"], id(1200), "{read}");
    assert_eq!(read["message"]["system"]["source"], "title", "{read}");
    let plain = generated_cli(
        &server,
        &read_token,
        "read-message",
        &["--channel-id", SLACK_CH, "--message-id", &id(1200)],
    )
    .await
    .expect("read-message runs plain");
    assert!(plain.contains("[system: glossary_definitions]"), "{plain}");
    let trace = json(
        generated_cli(
            &server,
            &read_token,
            "read-message",
            &[
                "--channel-id",
                SLACK_CH,
                "--message-id",
                &id(1260),
                "--json",
            ],
        )
        .await
        .expect("read-message reads a trace"),
    );
    assert_eq!(trace["message"]["id"], id(1260), "{trace}");
    assert!(trace["message"].get("system").is_none(), "{trace}");

    // The three generated commands that don't work at all, asserted as
    // their exact errors rather than fixed in passing (`#3468` took the
    // census, and `tool_cli` names them). The document commands leave
    // `{key}` literal in the path because the argument is `document_key`,
    // so they miss a document the index plainly holds; fixing the path
    // alone would expose every mention the route prints, system mentions
    // included, and the section command has no home for its heading either.
    // A test that only grepped these answers for weekly text would pass
    // against all three for the wrong reason.
    for (name, args) in [
        ("fetch-document", vec!["--document-key", document_key]),
        (
            "fetch-document-section",
            vec!["--document-key", document_key, "--heading", "Intro"],
        ),
    ] {
        let error = generated_cli(&server, &read_token, name, &args)
            .await
            .expect_err("a broken command answered");
        assert_eq!(
            error,
            format!(
                "{name} failed (404 Not Found): \
                 {{\"error\":\"unknown_document\",\"detail\":\"no such document\"}}"
            )
        );
    }
    // Mark-read sends `message_ids` as one string to a route that declares
    // `messages`, `through` and `limit`, so it marks nothing — which the
    // recap below confirms with DONE 0, beside the refusal itself.
    let error = generated_cli(
        &server,
        &write_token,
        "mark-read",
        &[
            "--channel-id",
            SLACK_CH,
            "--message-ids",
            &id(1320),
            "--user-request",
            "mark that read",
        ],
    )
    .await
    .expect_err("mark-read marked something");
    assert_eq!(
        error,
        "mark-read failed (400 Bad Request): {\"error\":\"bad_request\",\"detail\":\"send \
         `messages` or `through`; an empty request would report success for having done \
         nothing\"}"
    );

    // Search-server, the hand-written door to the same routes: hidden hits
    // don't spend the limit, shown ones are marked in the line and classed
    // in JSON, and the transcript bucket doesn't survive either way.
    let search_server = |query: &'static str, show: bool, as_json: bool| {
        let server = server.clone();
        let token = read_token.clone();
        async move {
            let mut args: Vec<String> = vec![
                query.to_owned(),
                "--channel".to_owned(),
                SLACK_CH.to_owned(),
                "--limit".to_owned(),
                "10".to_owned(),
                "--server".to_owned(),
                server.clone(),
                "--base-url".to_owned(),
                server,
                "--token-file".to_owned(),
                token.display().to_string(),
            ];
            if show {
                args.push("--include-system".to_owned());
            }
            if as_json {
                args.push("--json".to_owned());
            }
            let options = vibe_talk::search_cli::parse(args)
                .expect("search-server parses")
                .expect("no --help");
            vibe_talk::search_cli::run(options)
                .await
                .expect("search-server runs")
        }
    };
    let hidden = json(search_server("quokka", false, true).await);
    assert_eq!(json_ids(&hidden["hits"]), ids(&[180, 60]), "{hidden}");
    assert!(hidden.get("transcript_hits").is_none(), "{hidden}");
    let shown = json(search_server("quokka", true, true).await);
    assert_eq!(
        json_ids(&shown["hits"]),
        ids(&[1080, 1020, 960, 180, 60]),
        "a trace entry reached search-server: {shown}"
    );
    assert!(shown.get("transcript_hits").is_none(), "{shown}");
    for hit in shown["hits"].as_array().expect("hits") {
        let system =
            ids(&[1080, 1020, 960]).contains(&hit["id"].as_str().expect("an id").to_owned());
        assert_eq!(hit.get("system").is_some(), system, "{hit}");
    }
    let plain = search_server("quokka", true, false).await;
    assert_eq!(
        plain.matches("[system: glossary_definitions]").count(),
        3,
        "{plain}"
    );
    assert!(!plain.contains("trace entry"), "{plain}");
    let hidden = search_server("glossary", false, false).await;
    assert!(hidden.contains("No hits"), "{hidden}");
    let shown = json(search_server("glossary", true, true).await);
    assert_eq!(json_ids(&shown["hits"]), ids(&[1200, 900]), "{shown}");
    assert_eq!(shown["hits"][0]["system"]["source"], "title", "{shown}");

    // Recap, the one agent-facing window that still printed a whole day of
    // infrastructure unasked. Unread doesn't move when the flag shows the
    // exchange, system stands beside Done rather than inside it, and the
    // traces keep their groups in both states.
    let config = dir.path().join("app.toml");
    std::fs::write(&config, testing::config_toml()).expect("config");
    let recap = |show: bool, as_json: bool| {
        let server = server.clone();
        let config = config.clone();
        async move {
            let mut args: Vec<String> = vec![
                "--config".to_owned(),
                config.display().to_string(),
                "--server".to_owned(),
                server,
                "--hours".to_owned(),
                "24".to_owned(),
                "--channel".to_owned(),
                SLACK_CH.to_owned(),
                "--max-chars".to_owned(),
                "0".to_owned(),
            ];
            if show {
                args.push("--include-system".to_owned());
            }
            if as_json {
                args.push("--json".to_owned());
            }
            let options = vibe_talk::recap::parse(args)
                .expect("recap parses")
                .expect("no --help");
            vibe_talk::recap::run(options).await.expect("recap runs")
        }
    };
    let recap_ids = |body: &Value| {
        body["channels"][0]["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .flat_map(|group| json_ids(&group["messages"]))
            .collect::<Vec<_>>()
    };
    let hidden = json(recap(false, true).await);
    let counts = &hidden["channels"][0]["counts"];
    assert_eq!(
        counts["done"], 0,
        "the broken mark-read marked something: {hidden}"
    );
    assert_eq!(counts["unread"], 9, "{hidden}");
    assert_eq!(counts["system"], 0, "{hidden}");
    assert_eq!(counts["noise"], 1, "{hidden}");
    assert_eq!(
        recap_ids(&hidden),
        ids(&[0, 60, 180, 600, 660, 720, 780, 1260, 1320]),
        "{hidden}"
    );
    let shown = json(recap(true, true).await);
    let counts = &shown["channels"][0]["counts"];
    assert_eq!(counts["done"], 0, "{shown}");
    assert_eq!(
        counts["unread"], 9,
        "shown infrastructure joined the backlog: {shown}"
    );
    assert_eq!(counts["system"], 6, "{shown}");
    assert_eq!(counts["noise"], 1, "{shown}");
    assert_eq!(
        recap_ids(&shown),
        ids(&[0, 60, 180, 600, 660, 720, 780, 900, 960, 1020, 1080, 1140, 1200, 1260, 1320]),
        "{shown}"
    );
    for group in shown["channels"][0]["groups"].as_array().expect("groups") {
        for message in group["messages"].as_array().expect("messages") {
            if message.get("system").is_some() {
                assert_eq!(message["done"], false, "{message}");
            }
        }
    }
    let plain = recap(true, false).await;
    assert!(
        plain.contains("DONE 0 · UNREAD 9 · SYSTEM 6 · 1 noise hidden"),
        "{plain}"
    );
    assert_eq!(plain.matches("· SYSTEM ·").count(), 6, "{plain}");
    let plain = recap(false, false).await;
    assert!(
        plain.contains("DONE 0 · UNREAD 9 · 1 noise hidden"),
        "{plain}"
    );
    assert!(!plain.contains("SYSTEM"), "{plain}");

    // Post-reply works, and it isn't a read: with a heard ask licensing it,
    // the command proposes into the writable channel and posts nothing to
    // Slack. It goes last, so its proposal can't change what the reads saw.
    let (status, body) = post(
        &state,
        "/api/v1/voice-heard",
        &serde_json::json!({ "key": "c:3:you", "text": "Tell the team the gate is green." }),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let proposal = json(
        generated_cli(
            &server,
            &write_token,
            "post-reply",
            &[
                "--channel-id",
                SLACK_CH,
                "--text",
                "The gate is green.",
                "--user-request",
                "tell the team the gate is green",
                "--yes",
                "--json",
            ],
        )
        .await
        .expect("post-reply runs"),
    );
    assert_eq!(proposal["sent"], false, "{proposal}");
    assert!(
        proposal["result"]
            .as_str()
            .is_some_and(|result| result.starts_with("NOT SENT YET.")),
        "{proposal}"
    );
    assert!(
        fake.requests("chat.postMessage").is_empty(),
        "a proposal reached Slack"
    );
}
