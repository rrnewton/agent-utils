//! `#2280 vibe-talk-state-sync-audit`, step S0: no page request awaits a provider read.
//!
//! The principle: the page talks only to this server, and this server answers page requests
//! from its own state; upstream reads run on the server's own schedule behind the answer.
//! Counting upstream calls cannot tell an awaited call from one begun behind an answer, so
//! each case here holds the next provider call at [`CountingChat`] and requires the page's
//! exact request, driven through the real router, to complete while that call is still held.
//! A route that awaits upstream cannot complete until the hold is released, at any host load;
//! the only clock below is `WAIT`, a hang backstop that turns that case into a failure
//! instead of a stuck suite. Nothing here asserts an answer was fast.
//!
//! Every route the router serves is classified below (`classification`): asserted here
//! (`Held`/`Zero`), local with no upstream await (`Local`), awaited today with its bound and
//! the audit step that removes it (`Awaited`/`NotChat`/`WriteAwaited`), or out of page scope
//! (`Excluded`). A new route with no entry fails, and an awaited entry with no bound or step
//! fails: fixing a route means moving its entry to an asserted class in the same change.
//! Conditions of an asserted route that still go provider-first (a view the cache holds
//! nothing of, above all) are listed in `CONDITIONS` the same way, and the cold-timeline test
//! proves the hold can tell them apart. Model and voice-vendor upstreams do not pass
//! through `ChatClient`, so this file cannot hold them; they stay `NotChat`/`Awaited` until
//! their step adds a double at that seam. The document fetcher has its double
//! below (`#2852 documents-held-first-paint`): both fetch routes answer while
//! it is held, and `wait: true` is a named condition, not the page's shape. Writes are classified, not behaviourally asserted
//! here: S0 gates page reads, and each later step asserts the family it changes.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::cache::{FillGrant, RefreshKey};
use vibe_talk::chat::{ChatClient, ChatError};
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::live::Subscription;
use vibe_talk::model::{ChannelId, MessageId};
use vibe_talk::state::AppState;
use vibe_talk::testing::{
    self, CountingChat, ManualClock, TempDir, TimelineChat, READ_CHANNEL, READ_TOKEN, WRITE_TOKEN,
};
use vibe_talk::threads::TimelineView;

/// 2026-08-18T12:00:00Z, as in `message_cache_serve`: fixture messages a minute apart.
const T0: i64 = 1_787_054_400_000;
const SECOND: i64 = 1_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
/// Hang backstop only (see module docs): the same twenty seconds `message_cache_serve`
/// allows its writer and shadow to settle. Never a latency assertion.
const WAIT: Duration = Duration::from_secs(20);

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

fn url_encode(raw: &str) -> String {
    raw.chars()
        .flat_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => vec![c],
            _ => format!("%{:02X}", u32::from(c)).chars().collect(),
        })
        .collect()
}

/// Wait for every shadow evaluation to be counted, and for the cache's writer.
async fn settled(state: &AppState) {
    assert!(
        state.message_cache.shadow_settled(WAIT).await,
        "every evaluation was counted"
    );
    if let Some(cache) = state.message_cache.cache() {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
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

/// A server counting (and, on request, holding) every upstream call over a timeline fake,
/// with a message cache behind it: twelve messages a minute apart in the read channel.
struct Deployment {
    state: AppState,
    fake: Arc<FakeDiscord>,
    counting: Arc<CountingChat>,
    clock: Arc<ManualClock>,
    ids: Vec<MessageId>,
    _dir: TempDir,
}

async fn deployment(tag: &str) -> Deployment {
    deployment_inner(tag, 12, None).await
}

/// As [`deployment`], with `count` seeded messages and, when given, recent-window
/// durations of `recent_timing` in place of the production ones.
async fn deployment_sized(
    tag: &str,
    count: i64,
    recent_timing: Option<vibe_talk::recent::Timing>,
) -> Deployment {
    deployment_inner(tag, count, recent_timing).await
}

async fn deployment_inner(
    tag: &str,
    count: i64,
    recent_timing: Option<vibe_talk::recent::Timing>,
) -> Deployment {
    let dir = TempDir::new(tag);
    let (mut state, fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let read = ChannelId(READ_CHANNEL.to_owned());
    let ids = (0..count)
        .map(|n| fake.seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE))
        .collect();
    let timeline: Arc<dyn ChatClient> = Arc::new(TimelineChat::new(fake.clone()));
    let counting = Arc::new(CountingChat::new(timeline));
    state.replace_chat(counting.clone());
    let clock = ManualClock::at(T0 + HOUR.max((count + 10) * MINUTE));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let state = match recent_timing {
        Some(timing) => testing::with_recent_timing(state, timing),
        None => state,
    };
    Deployment {
        state,
        fake,
        counting,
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
        // Untagged HTTP is decoupled (`#3204`): the fill is the behind
        // read, waited for as a condition; its landed page and schedule
        // slot are then aged away, as an in-band fill left neither.
        claim_free(&self.state, READ_CHANNEL, TimelineView::Main, 50).await;
        self.state.landed.age(Duration::from_secs(3600));
        self.state.refresh_schedule.age(Duration::from_secs(3600));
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

    /// Fill one thread from a write-token thread read; returns the provider page that
    /// filled it, so a test can tell a seeding miss from a cache miss.
    async fn fill_thread(&self, root: &MessageId) -> Value {
        ok(
            &self.state,
            &path(
                READ_CHANNEL,
                &format!("/timeline?view=thread&thread_id={root}&limit=50"),
            ),
            WRITE_TOKEN,
        )
        .await;
        claim_key_free(
            &self.state,
            RefreshKey::timeline(
                ChannelId(READ_CHANNEL.to_owned()),
                TimelineView::Thread,
                Some(root.as_str()),
                50,
            ),
        )
        .await;
        // The landed page the behind read kept: the provider page that
        // filled the thread.
        ok(
            &self.state,
            &path(
                READ_CHANNEL,
                &format!("/timeline?view=thread&thread_id={root}&limit=50"),
            ),
            WRITE_TOKEN,
        )
        .await
    }
}

/// Drive `uri` with the write token (the page's scope: serving requires it) while the next
/// upstream call of any method is held, and require the answer before that call is released.
async fn answers_while_held(d: &Deployment, uri: &str) -> (StatusCode, Value) {
    answers_while_held_as(d, uri, WRITE_TOKEN).await
}

/// As [`answers_while_held`], with the caller's own token: a read-token case proves the
/// answer it gets (and any work it may start) under that scope, not the page's.
///
/// Either no upstream call begins at all, or one begins behind the answer: both complete
/// here. An answer that awaits upstream completes in neither arm and fails on `WAIT`.
async fn answers_while_held_as(d: &Deployment, uri: &str, token: &str) -> (StatusCode, Value) {
    let before = d.counting.calls().len();
    let mut held = d.counting.hold_next_any();
    let state = d.state.clone();
    let asked = uri.to_owned();
    let token = token.to_owned();
    let mut task = tokio::spawn(async move { call(&state, &asked, &token).await });
    let answered = tokio::select! {
        done = &mut task => done.expect("the request ran"),
        entered = &mut held.entered => {
            entered.expect("the held call's entered side is open");
            tokio::time::timeout(WAIT, &mut task)
                .await
                .unwrap_or_else(|_| panic!("{uri} answered only with upstream: still waiting while the provider call is held; calls begun: {:?}", calls_since(d, before)))
                .expect("the request ran")
        }
    };
    let _ = held.release.send(());
    settled(&d.state).await;
    d.counting.clear_holds();
    answered
}

/// The cache-first stand-in's words (`ops::CACHE_FIRST`): an answer from this server's
/// copy at once, as against a slow stand-in's "did not answer in time", which means the
/// request first waited out its provider deadline. Held cases require the former (or a
/// proven answer with no `refresh_failed` at all): completing while held after a deadline
/// wait is still a wait, and no clock is needed to tell them apart.
fn assert_answered_at_once(body: &Value) {
    match body.get("refresh_failed") {
        None => {}
        // The cache-first words, or the copy's own shortfall named (`#2845
        // discord-all-cache-answer`): both are answered from state at once. A deadline
        // stand-in ("did not answer in time", "still answering", "limiting") is neither.
        Some(why) => assert!(
            why.as_str().is_some_and(|why| {
                why == "Answered from this server's copy while the chat service is read."
                    || why.starts_with("This server's copy may be missing")
            }),
            "answered only after a provider deadline, not from state at once: {body}"
        ),
    }
}

/// As [`answers_while_held`], requiring success.
async fn ok_while_held(d: &Deployment, uri: &str) -> Value {
    let (status, body) = answers_while_held(d, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// As [`answers_while_held_as`], requiring success.
async fn ok_while_held_as(d: &Deployment, uri: &str, token: &str) -> Value {
    let (status, body) = answers_while_held_as(d, uri, token).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// Upstream calls begun since `before` (a `calls().len()` taken earlier), by method.
fn calls_since(d: &Deployment, before: usize) -> Vec<String> {
    d.counting.calls()[before..]
        .iter()
        .map(|call| call.method.to_owned())
        .collect()
}

#[tokio::test]
async fn timeline_newest_thread_and_delta_answer_while_the_provider_is_held() {
    let d = deployment("state-sync-timeline").await;
    // One thread on the fifth message, so its view can be primed like `main`.
    let root = d.ids[5].clone();
    d.fake.seed_reply(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "thread reply",
        &root,
    );
    // The behind read of a decoupled newest read primes the cache; its
    // landed page hands back the forward cursor a poll continues from.
    ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    claim_free(&d.state, READ_CHANNEL, TimelineView::Main, 50).await;
    let first = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    let after = first["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    let filled = d.fill_thread(&root).await;
    assert!(
        texts(&filled).iter().any(|text| text == "thread reply"),
        "the fill read itself carries the reply: {filled}"
    );
    // Too old for the proven-serve rule, as in the cache-first cases there: what answers
    // now is the cache-first stand-in, from this server's copy at once.
    d.clock.advance(2 * HOUR);

    let body = ok_while_held(
        &d,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
    )
    .await;
    assert_answered_at_once(&body);
    // A full history keeps the reply too (`#2846`): its snowflake time
    // is older than every seeded message, so it stands first, as the
    // provider's own page lists it.
    let mut expected = vec!["thread reply".to_owned()];
    expected.extend((0..12).map(|n| format!("message {n}")));
    assert_eq!(texts(&body), expected, "{body}");

    // Catch-up from the provider page's cursor, as a poll continues: also at once.
    let delta = ok_while_held(
        &d,
        &path(
            READ_CHANNEL,
            &format!(
                "/timeline?view=main&limit=50&after={}&reason=visible",
                url_encode(&after)
            ),
        ),
    )
    .await;
    assert_answered_at_once(&delta);
    assert_eq!(texts(&delta).len(), 13, "{delta}");

    // The page's own thread-pane read carries its reason (`side`); untagged, this same
    // request is page-shaped too now (`#3204`).
    let thread = ok_while_held(
        &d,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=thread&thread_id={root}&limit=50&reason=side"),
        ),
    )
    .await;
    assert_answered_at_once(&thread);
    // The held thread copy here is the root observation: this fake's reply carries no
    // thread field for the cache to file it under the thread by (the fill assert above
    // proves the provider page itself carries it; thread-shaped fills are covered by the
    // Slack deployments in `message_cache_serve`). What S0 pins is the at-once answer.
    let seen = texts(&thread);
    assert!(
        seen.iter().any(|text| text == "message 5"),
        "the held root answers the thread view: {thread}"
    );
}

#[tokio::test]
async fn a_threads_layout_answers_while_the_provider_is_held_and_begins_no_call() {
    // `#2385 vibe-talk-thread-open-layout-first`: the page asks for a thread's layout as it draws
    // the boxes for the replies it lacks, just before it reads the thread. It is the copy's alone:
    // answered while the next provider call is held, and stronger than held, no call begun at all,
    // behind included (the thread read beside it schedules any fill). The entries themselves are
    // `message_cache_serve`'s, on a Slack copy whose replies are filed in their thread.
    let d = deployment("state-sync-layout").await;
    let root = d.ids[5].clone();
    d.fake.seed_reply(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "thread reply",
        &root,
    );
    d.fill_timeline().await;
    d.fill_thread(&root).await;
    d.clock.advance(2 * HOUR);
    for token in [WRITE_TOKEN, READ_TOKEN] {
        let before = d.counting.calls().len();
        let body = ok_while_held_as(
            &d,
            &path(READ_CHANNEL, &format!("/threads/{root}/layout")),
            token,
        )
        .await;
        assert!(body["entries"].is_array(), "{body}");
        assert_eq!(body["thread_id"], root.0.as_str(), "{body}");
        assert_eq!(
            calls_since(&d, before),
            Vec::<String>::new(),
            "the layout began a provider call"
        );
    }
}

#[tokio::test]
async fn a_channels_layout_answers_while_the_provider_is_held_and_begins_no_call() {
    // `#2426` R5a: the page reads a channel view's layout to stand its gaps at their height and
    // read around messages it never held. It is the copy's alone, as a thread's layout is:
    // answered while the next provider call is held, and no call begun at all, behind included,
    // for Main and for All, the newest chunk and one below a message. The entries themselves are
    // `message_cache_serve`'s and the cache's own tests'.
    let d = deployment("state-sync-channel-layout").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    let below = d.ids[5].clone();
    // A Done mark: the layout's done bit is the store's archive, read without writing.
    let done = d.ids[3].clone();
    d.state
        .store
        .dismiss(
            &ChannelId(READ_CHANNEL.to_owned()),
            std::slice::from_ref(&done),
        )
        .await
        .expect("the mark is stored");
    for token in [WRITE_TOKEN, READ_TOKEN] {
        for query in [
            "?view=main".to_owned(),
            "?view=flat".to_owned(),
            format!("?view=main&before={below}&limit=3"),
        ] {
            let before = d.counting.calls().len();
            let body =
                ok_while_held_as(&d, &path(READ_CHANNEL, &format!("/layout{query}")), token).await;
            assert!(body["entries"]["ids"].is_array(), "{query}: {body}");
            assert_eq!(body["channel_id"], READ_CHANNEL, "{query}: {body}");
            let ids = body["entries"]["ids"].as_array().expect("ids");
            let flags = body["entries"]["flags"].as_array().expect("flags");
            for (id, word) in ids.iter().zip(flags) {
                let word = word.as_u64().expect("a word");
                assert_eq!(
                    word & 8 != 0,
                    *id == done.0.as_str(),
                    "{query}: only the archived message is done: {body}"
                );
            }
            assert_eq!(
                calls_since(&d, before),
                Vec::<String>::new(),
                "the layout began a provider call: {query}"
            );
        }
    }
}

#[tokio::test]
async fn pinned_threads_answer_while_the_provider_is_held_and_begin_no_call() {
    // `#2919 thread-picker-pinned-paging`: the picker reads the channel's pinned threads
    // from this server's records and copy alone. Answered while the next provider call
    // is held, and no call begun at all, behind included. The paging itself is
    // `thread_pins`' and the cache's own tests'.
    let d = deployment("state-sync-pinned-threads").await;
    let root = d.ids[5].clone();
    d.fake.seed_reply(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "thread reply",
        &root,
    );
    d.fill_timeline().await;
    d.fill_thread(&root).await;
    let pin = Request::builder()
        .method("PUT")
        .uri(path(READ_CHANNEL, &format!("/thread-pins/{root}")))
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let pinned = vibe_talk::http::router(d.state.clone())
        .oneshot(pin)
        .await
        .expect("the router answers");
    assert_eq!(pinned.status(), StatusCode::OK, "the pin is stored");
    d.clock.advance(2 * HOUR);
    for token in [WRITE_TOKEN, READ_TOKEN] {
        let before = d.counting.calls().len();
        let body =
            ok_while_held_as(&d, &path(READ_CHANNEL, "/pinned-threads?limit=5"), token).await;
        let threads = body["threads"].as_array().expect("summaries");
        assert_eq!(threads.len(), 1, "{body}");
        assert_eq!(threads[0]["id"], root.0.as_str(), "{body}");
        assert_eq!(body["total"], 1, "{body}");
        assert_eq!(
            calls_since(&d, before),
            Vec::<String>::new(),
            "the pinned read began a provider call"
        );
    }
}

#[tokio::test]
async fn mention_people_answer_while_the_provider_is_held_and_begin_no_call() {
    // `#2870 vibe-talk-mention-people-read`: the cache alone, write scope.
    let d = deployment("state-sync-mention-people").await;
    d.fill_timeline().await;
    let before = d.counting.calls().len();
    let body = ok_while_held_as(&d, &path(READ_CHANNEL, "/mention-people"), WRITE_TOKEN).await;
    assert_eq!(body["available"], true, "{body}");
    assert!(body["people"].is_array(), "{body}");
    assert_eq!(
        calls_since(&d, before),
        Vec::<String>::new(),
        "the people read began a provider call"
    );
}

#[tokio::test]
async fn short_ref_resolve_answers_while_the_provider_is_held_and_begins_no_call() {
    // `#2927 goto-message`: what a typed reference names, from this server's own
    // short-reference tables. Answered while the next provider call is held, and no
    // call begun at all. The resolution itself is `goto_refs`' tests'. The shared
    // tables: the setting is process-wide, so every seeding is the same seeding.
    testing::seed_shared_short_refs();
    let d = deployment("state-sync-short-ref-resolve").await;
    for token in [WRITE_TOKEN, READ_TOKEN] {
        let before = d.counting.calls().len();
        let body = ok_while_held_as(
            &d,
            &path(READ_CHANNEL, "/short-refs/resolve?kind=message&n=1863"),
            token,
        )
        .await;
        assert_eq!(body["message"], "9001", "{body}");
        assert_eq!(body["thread"], "9000", "{body}");
        assert_eq!(
            calls_since(&d, before),
            Vec::<String>::new(),
            "the resolve began a provider call"
        );
    }
}

#[tokio::test]
async fn a_step_back_from_a_served_page_answers_while_the_provider_is_held() {
    // As `message_cache_serve`'s cursor walk, through the counting hold: a proven page
    // first (hours later, serving on), then its own cursor back into held history.
    let d = deployment("state-sync-older").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    d.clock.advance(SECOND);
    let body = ok_while_held(&d, &path(READ_CHANNEL, "/timeline?view=main&limit=5")).await;
    let cursor = body["next_before"]
        .as_str()
        .expect("a backward cursor")
        .to_owned();
    assert!(
        cursor.starts_with(vibe_talk::timeline_served::PREFIX),
        "the server's own cursor, not a provider's: {body}"
    );
    let older = ok_while_held(
        &d,
        &path(
            READ_CHANNEL,
            &format!("/timeline?view=main&limit=5&before={}", url_encode(&cursor)),
        ),
    )
    .await;
    assert_answered_at_once(&older);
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
}

#[tokio::test]
async fn an_around_read_answers_from_the_copy_while_the_provider_is_held() {
    // `#2426 vibe-talk-sparse-loading-program`, slice A: a message and its neighbours, from
    // the copy, with the provider's next call held. Stronger than held, as search is: no
    // upstream call begins at all, behind the answer included; a target the copy does not
    // hold is answered unheld, not fetched.
    let d = deployment("state-sync-around").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    for (token, label) in [(WRITE_TOKEN, "write"), (READ_TOKEN, "read")] {
        let before = d.counting.calls().len();
        let body = ok_while_held_as(
            &d,
            &path(
                READ_CHANNEL,
                &format!("/timeline?view=main&around={}&below=2&above=2", d.ids[6]),
            ),
            token,
        )
        .await;
        assert_eq!(
            texts(&body),
            [
                "message 4",
                "message 5",
                "message 6",
                "message 7",
                "message 8"
            ],
            "{label}: {body}"
        );
        assert_eq!(body["around"]["held"], true, "{label}: {body}");
        assert_eq!(calls_since(&d, before), Vec::<String>::new(), "{label}");
    }
    let before = d.counting.calls().len();
    let unheld = ok_while_held(
        &d,
        &path(
            READ_CHANNEL,
            "/timeline?view=main&around=404404&below=2&above=2",
        ),
    )
    .await;
    assert_eq!(unheld["around"]["held"], false, "{unheld}");
    assert!(texts(&unheld).is_empty(), "{unheld}");
    assert_eq!(calls_since(&d, before), Vec::<String>::new());
}

#[tokio::test]
async fn an_around_read_of_slack_s_all_answers_from_the_copy_while_slack_is_held() {
    // `#2426`: Slack's All around a message, put together from the copy (Main's stretch and
    // the replies it proves), with every Slack answer held back an hour: the read completes
    // with none begun. `WAIT` is the hang backstop only.
    let (state, fake, _clock, _dir) =
        crate::timeline_around::slack_all_deployment("state-sync-around-all").await;
    fake.with(|fixture| fixture.delay = Some(Duration::from_secs(3_600)));
    let target = vibe_talk::slack::ids::message_id_from_ts(&crate::slack_fake::ts(180, 0))
        .expect("a Slack ts");
    let asked = format!("view=flat&around={target}&below=2&above=2");
    let body = tokio::time::timeout(
        WAIT,
        crate::timeline_around::slack_around(&state, &fake, &asked),
    )
    .await
    .unwrap_or_else(|_| panic!("{asked} waited on Slack"));
    assert_eq!(body["around"]["held"], true, "{body}");
    assert!(
        texts(&body).iter().any(|text| text == "reply 2a"),
        "the proven thread's replies come from the copy: {body}"
    );
}

#[tokio::test]
async fn window_answers_while_the_provider_is_held() {
    // The fresh-window priming of `message_cache_serve`'s window case: fill, five
    // seconds on (the head is still fresh), serving on.
    let d = deployment("state-sync-window").await;
    d.fill_window().await;
    d.clock.advance(5 * SECOND);

    let window = ok_while_held(&d, &path(READ_CHANNEL, "/messages?limit=5")).await;
    assert_answered_at_once(&window);
    assert_eq!(
        texts(&window),
        [
            "message 7",
            "message 8",
            "message 9",
            "message 10",
            "message 11"
        ],
        "{window}"
    );
}

#[tokio::test]
async fn search_never_goes_upstream() {
    let d = deployment("state-sync-search").await;
    d.fill_timeline().await;

    // Search is stronger than held: no upstream call at all, behind included.
    for uri in [
        path(READ_CHANNEL, "/search?q=message"),
        "/api/v1/search?q=message".to_owned(),
    ] {
        let before = d.counting.calls().len();
        let hits = ok_while_held(&d, &uri).await;
        assert!(hits["hits"].is_array(), "{uri}: {hits}");
        assert_eq!(
            hits["upstream"].as_str(),
            Some("none"),
            "{uri}: search says where it looked: {hits}"
        );
        assert_eq!(
            calls_since(&d, before),
            Vec::<String>::new(),
            "{uri} went upstream"
        );
    }
}

#[tokio::test]
async fn a_thread_preview_and_a_cold_transcript_answer_pending_while_the_provider_is_held() {
    // `#3202`/`#3203`: neither route waits upstream. A thread preview
    // holds nothing yet and says one page is behind it; a cold transcript
    // day says its class is pending and carries no rows. Each provider
    // read is really entered and held while its answer stands.
    let d = deployment("state-sync-discuss-transcript").await;
    let root = d.ids[5].clone();
    d.fake.seed_reply(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "thread reply",
        &root,
    );
    let mut held = d.counting.hold_next_any();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            &path(READ_CHANNEL, &format!("/catchup/preview?thread_id={root}")),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the preview answered while the provider was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], 0, "{body}");
    assert_eq!(body["fetch_pending"], true, "{body}");
    tokio::time::timeout(WAIT, &mut held.entered)
        .await
        .expect("the preview page reached the provider")
        .expect("the held call's entered side is open");
    let _ = held.release.send(());
    settled(&d.state).await;
    d.counting.clear_holds();

    // Another thread, still cold, for the transcript route.
    let cold = d.ids[6].clone();
    d.fake.seed_reply(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "cold reply",
        &cold,
    );
    let mut held = d.counting.hold_next_any();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            &format!("/api/v1/transcripts/{READ_CHANNEL}/{cold}?limit=50"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the transcript answered while the provider was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["classification_pending"], true, "{body}");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(body["returned"], 0, "{body}");
    assert_eq!(body["has_more"], false, "{body}");
    assert!(body["refresh_failed"].is_string(), "dated: {body}");
    tokio::time::timeout(WAIT, &mut held.entered)
        .await
        .expect("the transcript read reached the provider")
        .expect("the held call's entered side is open");
    let _ = held.release.send(());
    settled(&d.state).await;
    d.counting.clear_holds();
}

#[tokio::test]
async fn a_cold_channel_directory_answers_pending_while_slack_is_held() {
    // `#3201 vibe-talk-directory-pending-first`: the real Slack client
    // behind the real router, its listing gated at the loopback fake (not
    // CountingChat, which would hold the local read itself). A cold search
    // answers empty pending, the handler's behind refresh really reaches
    // Slack and is held there, the identical request answers pending again
    // while held, and after release the same request carries the rows.
    let fixture = crate::slack_fake::FakeState {
        memberships: vec![
            serde_json::json!({"id": "C0000TEAM1", "name": "team"}),
            serde_json::json!({"id": "C0000OPS01", "name": "eng-ops"}),
        ],
        ..Default::default()
    };
    let fake = crate::slack_fake::Fake::start(fixture, 50).await;
    let gate = crate::slack_fake::ReplyGate::new();
    fake.with(|state| {
        state
            .gates
            .insert("users.conversations".to_owned(), gate.clone());
    });
    let state = crate::slack_group_dm_names::deployment(&fake).await;
    let uri = "/api/v1/channel-directory?limit=10&q=team";
    let (status, body) = tokio::time::timeout(WAIT, call(&state, uri, WRITE_TOKEN))
        .await
        .expect("the cold directory answered while Slack was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pending"], true, "{body}");
    assert_eq!(body["partial"], true, "{body}");
    assert_eq!(body["next_cursor"], Value::Null, "{body}");
    assert_eq!(body["entries"], serde_json::json!([]), "{body}");
    tokio::time::timeout(WAIT, async {
        while gate.arrived() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind listing reached Slack");
    assert_eq!(gate.arrived(), 1);
    let (status, body) = tokio::time::timeout(WAIT, call(&state, uri, WRITE_TOKEN))
        .await
        .expect("the repoll answered while Slack was still held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pending"], true, "{body}");
    gate.open();
    let body = tokio::time::timeout(WAIT, async {
        loop {
            let (status, body) = call(&state, uri, WRITE_TOKEN).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            if body["pending"] == false {
                break body;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the listing landed");
    assert_eq!(body["partial"], false, "{body}");
    assert_eq!(body["entries"][0]["name"], "#team", "{body}");
    assert_eq!(
        fake.calls("users.conversations"),
        1,
        "one behind listing, however many polls"
    );
}

/// Concrete `Zero` cases: (route template, request URI). Each must complete (a missing
/// object may 404: that refusal is this server's own) with no upstream call begun, behind
/// answers included. `every_router_route_is_classified` keeps this list and
/// `classification` in step, so a case cannot silently stop covering its route.
fn zero_cases() -> Vec<(&'static str, String)> {
    let ch = READ_CHANNEL;
    vec![
        ("/api/v1/documents", "/api/v1/documents?limit=5".into()),
        (
            "/api/v1/documents/search",
            "/api/v1/documents/search?q=body".into(),
        ),
        (
            "/api/v1/documents/{key}",
            format!(
                "/api/v1/documents/{}",
                url_encode("github:octo/widgets@main:docs/report.md")
            ),
        ),
        ("/api/v1/channels", "/api/v1/channels".into()),
        ("/api/v1/agent-tools", "/api/v1/agent-tools".into()),
        ("/api/v1/client-config", "/api/v1/client-config".into()),
        ("/api/v1/voice-relays", "/api/v1/voice-relays".into()),
        ("/api/v1/voice-agent", "/api/v1/voice-agent".into()),
        (
            "/api/v1/voice-recap/{id}",
            "/api/v1/voice-recap/missing".into(),
        ),
        ("/api/v1/transcripts", "/api/v1/transcripts?limit=5".into()),
        (
            "/api/v1/channels/{channel_id}/catchup/record",
            path(ch, "/catchup/record"),
        ),
        ("/api/v1/glossary/terms", "/api/v1/glossary/terms".into()),
        (
            "/api/v1/channels/{channel_id}/glossary/grounding",
            path(ch, "/glossary/grounding?term=moonbase"),
        ),
        (
            "/api/v1/channels/{channel_id}/glossary/understanding",
            path(ch, "/glossary/understanding"),
        ),
        ("/api/v1/channels/{channel_id}/drafts", path(ch, "/drafts")),
        (
            "/api/v1/post-proposals",
            "/api/v1/post-proposals?wait=0&sent_after=0".into(),
        ),
        ("/api/v1/conversations", "/api/v1/conversations".into()),
        (
            "/api/v1/conversations/{conversation_id}",
            "/api/v1/conversations/conv_01?records=1".into(),
        ),
        (
            "/api/v1/conversations/{conversation_id}/replay",
            "/api/v1/conversations/conv_01/replay".into(),
        ),
        (
            "/api/v1/transcript",
            "/api/v1/transcript?limit=5&records=1".into(),
        ),
        ("/api/v1/inbox", "/api/v1/inbox".into()),
        (
            "/api/v1/channels/{channel_id}/upstream-clear",
            path(ch, "/upstream-clear"),
        ),
        (
            "/api/v1/channels/{channel_id}/history",
            path(ch, "/history"),
        ),
        ("/api/v1/voice-settings", "/api/v1/voice-settings".into()),
        ("/api/v1/client-settings", "/api/v1/client-settings".into()),
        ("/api/v1/voice-prompt", "/api/v1/voice-prompt".into()),
        (
            "/api/v1/voice-post-prefix",
            "/api/v1/voice-post-prefix".into(),
        ),
        ("/api/v1/channels/{channel_id}/pins", path(ch, "/pins")),
        (
            "/api/v1/channels/{channel_id}/thread-pins",
            path(ch, "/thread-pins"),
        ),
        ("/api/v1/labels", "/api/v1/labels".into()),
        (
            "/api/v1/channels/{channel_id}/short-refs/resolve",
            path(ch, "/short-refs/resolve?kind=message&n=1863"),
        ),
        (
            "/api/v1/channels/{channel_id}/bookmark",
            path(ch, "/bookmark"),
        ),
    ]
}

#[tokio::test]
async fn store_only_reads_begin_no_upstream_call() {
    let d = deployment("state-sync-zero").await;
    d.fill_timeline().await;
    for (template, uri) in zero_cases() {
        let before = d.counting.calls().len();
        let (status, body) = tokio::time::timeout(WAIT, call(&d.state, &uri, WRITE_TOKEN))
            .await
            .unwrap_or_else(|_| panic!("{template} ({uri}) did not answer"));
        settled(&d.state).await;
        assert!(
            status.as_u16() < 500,
            "{template} ({uri}) answered {status}: {body}"
        );
        assert_eq!(
            calls_since(&d, before),
            Vec::<String>::new(),
            "{template} ({uri}) went upstream"
        );
    }
}

#[tokio::test]
async fn a_cold_timeline_answers_dated_empty_at_once() {
    // `#2848 cache-miss-at-once` (S1's cold step): with nothing held the cold read
    // answers dated and empty from state while its provider call is held, and the
    // read behind it lands for the next read — no condition goes provider-first.
    let d = deployment("state-sync-cold").await;
    let mut held = d.counting.hold_next_any();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the cold read answered while the provider was held");
    assert_eq!(status, StatusCode::OK, "cold timeline: {body}");
    assert!(texts(&body).is_empty(), "{body}");
    assert_eq!(
        body["refresh_failed"].as_str(),
        Some("This server holds nothing of this view yet; it is being read."),
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    tokio::time::timeout(WAIT, &mut held.entered)
        .await
        .expect("the read behind the answer reached the provider")
        .expect("the held call's entered side is open");
    held.release.send(()).expect("the read is still out");
    claim_free(&d.state, READ_CHANNEL, TimelineView::Main, 50).await;
    // The next read answers from the copy the behind read filled: at once,
    // while any refresh behind it is still held upstream. Which of the
    // landed answer and the copy answers it is real time's business (the
    // kept answer's window, the schedule's period), not this test's verdict.
    let mut refresh_held = d.counting.hold_next_any();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the landed read answered while the provider was held");
    assert_eq!(status, StatusCode::OK, "cold timeline landed: {body}");
    assert_eq!(texts(&body).len(), 12, "{body}");
    assert_ne!(
        body["refresh_failed"].as_str(),
        Some("This server holds nothing of this view yet; it is being read."),
        "not a miss: {body}"
    );
    // The kept answer is spent and the schedule is aged due: the next poll
    // starts its refresh, holds it upstream, and still answers from the
    // copy at once.
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
            WRITE_TOKEN,
        ),
    )
    .await
    .expect("the second poll answered while its refresh was held");
    assert_eq!(status, StatusCode::OK, "cold timeline landed: {body}");
    assert_eq!(texts(&body).len(), 12, "{body}");
    (&mut refresh_held.entered)
        .await
        .expect("the aged schedule's refresh reached the provider");
    let _ = refresh_held.release.send(());
    settled(&d.state).await;
    d.counting.clear_holds();
}

/// Wait until no upstream read of one view is running, by claiming its refresh slot as
/// `message_cache_serve`'s `refreshed` does: the condition is the claim coming free,
/// polled, with `WAIT` only as a hang backstop.
async fn claim_free(state: &AppState, channel: &str, view: TimelineView, limit: u16) {
    claim_key_free(
        state,
        RefreshKey::timeline(ChannelId(channel.to_owned()), view, None, limit),
    )
    .await;
}

/// As [`claim_free`], for a named claim of the test's own (a recap fill's).
async fn claim_key_free(state: &AppState, named: RefreshKey) {
    let key = || named.clone();
    tokio::time::timeout(WAIT, async {
        while state.message_cache.claim_refresh(key()).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the read behind the answer finished");
    settled(state).await;
}

/// Require `id` to arrive on `subscription` by live event: the retry's publication,
/// with no page read made to collect it.
async fn live_arrival(subscription: &mut Subscription, id: &MessageId) {
    tokio::time::timeout(WAIT, async {
        loop {
            let live = subscription.receiver.recv().await.expect("a live arrival");
            if live.message.id == *id {
                break;
            }
        }
    })
    .await
    .expect("arrived by live event without a page read");
}

#[tokio::test]
async fn a_failed_refresh_behind_a_stand_in_retries_on_the_schedule_not_the_next_read() {
    // `#2280` S2: an ordinary failure (not a budget refusal) of the read behind a
    // cache-first answer used to stand until the next page read. The schedule, aged
    // here instead of slept through, is what retries it.
    let d = deployment("state-sync-behind-retry").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    let read = ChannelId(READ_CHANNEL.to_owned());
    d.fake
        .seed_at(&read, "Ada", "arrived late", T0 + 30 * MINUTE);
    let mut subscription = d.state.live.subscribe(&read, None);
    while subscription.receiver.try_recv().is_ok() {}

    d.counting.fail_next(
        "fetch_timeline",
        None,
        ChatError::Transport("down for one read".to_owned()),
    );
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
        WRITE_TOKEN,
    )
    .await;
    assert_answered_at_once(&body);
    assert!(
        !texts(&body).iter().any(|text| text == "arrived late"),
        "the stand-in is the copy as it stood: {body}"
    );

    // No page read from here: the failed behind read retries when due and publishes.
    // The retry holds the claim while it waits; age the schedule past
    // each back-off it sets until the claim frees.
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if d.state
            .message_cache
            .claim_refresh(RefreshKey::timeline(
                ChannelId(READ_CHANNEL.to_owned()),
                TimelineView::Main,
                None,
                50,
            ))
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the retry never finished"
        );
        d.state.refresh_schedule.age(Duration::from_secs(61));
        tokio::task::yield_now().await;
    }
    settled(&d.state).await;
    // A served refresh publishes corrections, not arrivals: the late
    // message reaches the page on its next read, served from the copy
    // the retry filled (the poller publishes arrivals live in
    // production; no poller runs here).
    d.clock.advance(1);
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert!(
        texts(&body).iter().any(|text| text == "arrived late"),
        "the retry landed it: {body}"
    );
    drop(subscription);
}

#[tokio::test]
async fn a_refresh_that_outruns_its_time_budget_never_becomes_the_next_answer() {
    // `#2433 slack-timeline-budget-drops-reads`: the read behind a cache-first answer ran
    // out of the provider's timeline budget. That expiry used to be a refusal, kept as the
    // view's next answer, so the page's next poll got an HTTP 400 instead of the copy. It is
    // transient: the next poll is answered from the copy again, marked as the server's.
    let d = deployment("state-sync-budget-spent").await;
    d.fill_timeline().await;
    d.clock.advance(2 * HOUR);
    let before = d.counting.count("fetch_timeline");
    d.counting.fail_next(
        "fetch_timeline",
        None,
        ChatError::time_budget_spent("the timeline"),
    );
    let first = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=enter"),
        WRITE_TOKEN,
    )
    .await;
    assert_answered_at_once(&first);
    // The retry holds the claim while it waits; age the schedule past
    // each back-off it sets until the claim frees.
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if d.state
            .message_cache
            .claim_refresh(RefreshKey::timeline(
                ChannelId(READ_CHANNEL.to_owned()),
                TimelineView::Main,
                None,
                50,
            ))
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the retry never finished"
        );
        d.state.refresh_schedule.age(Duration::from_secs(61));
        tokio::task::yield_now().await;
    }
    settled(&d.state).await;
    assert_eq!(
        d.counting.count("fetch_timeline"),
        before + 2,
        "the read that ran out of budget and its retry"
    );

    d.clock.advance(1);
    let (status, next) = call(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=main&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the budget expiry was kept as the next answer: {next}"
    );
    assert_eq!(texts(&next).len(), 12, "the copy answers: {next}");
    assert!(
        next.get("refresh_failed").is_none(),
        "the retry landed, so the copy is fresh: {next}"
    );
}

/// The texts a recap answer carries, group by group as [`texts`] reads one page.
fn recap_texts(body: &Value) -> Vec<String> {
    body["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|group| {
            group["messages"]
                .as_array()
                .expect("group messages")
                .iter()
                .map(|message| {
                    message["content"]
                        .as_str()
                        .expect("content is text")
                        .to_owned()
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The claim under which a recap fill of one window runs (ops' own key, named here so a
/// test can wait for that fill the way [`claim_free`] waits for a refresh).
fn recap_fill_key(since_ms: i64, until_ms: i64) -> RefreshKey {
    RefreshKey {
        channel: ChannelId(READ_CHANNEL.to_owned()),
        read: format!("recap:{since_ms}:{until_ms}"),
    }
}

#[tokio::test]
async fn recap_answers_from_held_copy_and_fills_behind_a_write_request() {
    // `#2280` S3: a recap whose window the cache has not covered answers with what it
    // holds, says it is still filling, and the next ask — no live event in between —
    // is whole once the bounded walk has landed.
    let d = deployment_sized("state-sync-recap-fill", 130, None).await;
    d.fill_timeline().await;
    let (since, until) = (T0, T0 + 130 * MINUTE);
    let uri = path(
        READ_CHANNEL,
        &format!("/recap?since_ms={since}&until_ms={until}"),
    );

    let partial = ok_while_held(&d, &uri).await;
    assert_eq!(partial["pending"], Value::Bool(true), "{partial}");
    assert_eq!(
        partial["checked_ms"],
        Value::from(T0 + 140 * MINUTE),
        "{partial}"
    );
    assert_eq!(recap_texts(&partial).len(), 50, "{partial}");
    assert!(
        !recap_texts(&partial).iter().any(|text| text == "message 0"),
        "the held copy does not reach the window's start yet: {partial}"
    );

    claim_key_free(&d.state, recap_fill_key(since, until)).await;
    let filled = ok(&d.state, &uri, WRITE_TOKEN).await;
    // A filled answer omits `pending` (it serializes only when true).
    assert!(
        matches!(filled.get("pending"), None | Some(Value::Bool(false))),
        "filled recap still pending: {:?}",
        filled.get("pending")
    );
    assert_eq!(recap_texts(&filled).len(), 130, "{filled}");
    assert!(
        recap_texts(&filled).iter().any(|text| text == "message 0"),
        "the filled recap reaches the window's start: {filled}"
    );
}

#[tokio::test]
async fn a_read_token_recap_answers_from_held_copy_and_schedules_the_fill_walk() {
    // Server-owned (`#2846`): a read token gets the held copy and its
    // pending flag, and the bounded fill walk behind it runs under the
    // refresher grant.
    let d = deployment_sized("state-sync-recap-read", 130, None).await;
    d.fill_timeline().await;
    let (since, until) = (T0, T0 + 130 * MINUTE);
    let uri = path(
        READ_CHANNEL,
        &format!("/recap?since_ms={since}&until_ms={until}"),
    );
    let before = d.counting.calls().len();

    let body = ok_while_held_as(&d, &uri, READ_TOKEN).await;
    assert_eq!(body["pending"], Value::Bool(true), "{body}");
    assert_eq!(recap_texts(&body).len(), 50, "{body}");

    d.state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_EVERY);
    claim_key_free(&d.state, recap_fill_key(since, until)).await;
    assert_eq!(
        calls_since(&d, before),
        vec![
            "fetch_timeline".to_owned(),
            "fetch_timeline".to_owned(),
            "fetch_timeline".to_owned()
        ],
        "the bounded walk's three reads, behind the answer"
    );
    let filled = ok(&d.state, &uri, READ_TOKEN).await;
    assert!(
        matches!(filled.get("pending"), None | Some(Value::Bool(false))),
        "filled recap still pending: {:?}",
        filled.get("pending")
    );
    assert_eq!(recap_texts(&filled).len(), 130, "{filled}");
}

#[tokio::test]
async fn digest_answers_from_held_copy_to_a_read_token() {
    // The S3 digest branch: a dated held window at once, pending, and no provider read
    // begun for a read-scope caller (a write caller's refresh behind is the existing
    // tool-read behaviour).
    let d = deployment("state-sync-digest-held").await;
    d.fill_window().await;
    d.clock.advance(5 * SECOND);
    d.fake.seed_at(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Ada",
        "after the digest copy",
        T0 + 30 * MINUTE,
    );
    let before = d.counting.calls().len();

    let body = ok_while_held_as(&d, &path(READ_CHANNEL, "/digest?limit=5"), READ_TOKEN).await;
    // The window is served (a full history's claims prove it), so the
    // answer is not pending; the message seeded after the copy was
    // filled is not in it, and the refresh behind it has begun.
    assert!(
        matches!(body.get("pending"), None | Some(Value::Bool(false))),
        "{body}"
    );
    let summaries: Vec<String> = body["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            entry["summary"]
                .as_str()
                .expect("summary is text")
                .to_owned()
        })
        .collect();
    assert!(
        !summaries
            .iter()
            .any(|summary| summary.contains("after the digest copy")),
        "the digest is the held copy: {body}"
    );
    settled(&d.state).await;
    assert_eq!(
        calls_since(&d, before),
        vec!["fetch_recent_dated".to_owned()],
        "the refresh behind the served answer"
    );
    let body = ok(&d.state, &path(READ_CHANNEL, "/digest?limit=5"), READ_TOKEN).await;
    let summaries: Vec<String> = body["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            entry["summary"]
                .as_str()
                .expect("summary is text")
                .to_owned()
        })
        .collect();
    assert!(
        summaries
            .iter()
            .any(|summary| summary.contains("after the digest copy")),
        "the refresh landed it: {body}"
    );
}

#[tokio::test]
async fn a_failed_recent_refresh_retries_only_for_a_grant_bearing_claim() {
    // `#2280` S3 (the S2-deferred recent retry): one transient failure of a claimed
    // refresh is re-read after its back-off — shortened here by the injected
    // `Timing::retry_backoff`, never by sleeping the schedule out — and only when
    // the claim carries a fill grant (caller-grant-only).
    let timing = vibe_talk::recent::Timing {
        retry_backoff: Duration::from_millis(5),
        ..vibe_talk::recent::Timing::default()
    };
    let channel = ChannelId(READ_CHANNEL.to_owned());

    let d = deployment_sized("state-sync-recent-retry", 12, Some(timing)).await;
    d.counting.fail_next(
        "fetch_recent_dated",
        None,
        ChatError::Transport("down for one read".to_owned()),
    );
    let grant = Some(FillGrant::server(vibe_talk::cache::ServerFill::Refresher));
    let mut done = vibe_talk::recent::refresh_retrying(&d.state, &channel, 50, grant);
    tokio::time::timeout(WAIT, done.wait_for(|over| *over))
        .await
        .expect("the refresh and its retry finished")
        .expect("the refresh watch is open");
    assert!(
        d.state.live.recent().holds(&channel),
        "the retry landed the window"
    );
    assert_eq!(
        d.counting
            .calls()
            .iter()
            .filter(|call| call.method == "fetch_recent_dated")
            .count(),
        2,
        "one failed read and its retry"
    );

    let d = deployment_sized("state-sync-recent-no-grant", 12, Some(timing)).await;
    d.counting.fail_next(
        "fetch_recent_dated",
        None,
        ChatError::Transport("down for one read".to_owned()),
    );
    let mut done = vibe_talk::recent::refresh_retrying(&d.state, &channel, 50, None);
    tokio::time::timeout(WAIT, done.wait_for(|over| *over))
        .await
        .expect("the unretried refresh finished")
        .expect("the refresh watch is open");
    assert!(
        !d.state.live.recent().holds(&channel),
        "no window landed without a retry"
    );
    assert_eq!(
        d.counting
            .calls()
            .iter()
            .filter(|call| call.method == "fetch_recent_dated")
            .count(),
        1,
        "a claim with no grant retries nothing"
    );
}

/// A timeline provider whose next Flat page, once armed, leaves one thread's replies
/// out and records the thread as owed — Slack `flat()` under its budget, at the
/// `ChatClient` seam this file may stub. Later Flat pages are whole.
struct OwedOnce {
    inner: Arc<TimelineChat>,
    owed: std::sync::Mutex<Option<MessageId>>,
}

impl OwedOnce {
    fn arm(&self, root: MessageId) {
        *self
            .owed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(root);
    }
}

#[async_trait::async_trait]
impl ChatClient for OwedOnce {
    fn provider_name(&self) -> &str {
        self.inner.provider_name()
    }

    fn supports_threading(&self) -> bool {
        self.inner.supports_threading()
    }

    async fn identity(&self) -> Result<vibe_talk::chat::ChatIdentity, ChatError> {
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<vibe_talk::model::Message>, ChatError> {
        self.inner.fetch_page(channel, limit, before, after).await
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, ChatError> {
        let mut page = self.inner.fetch_timeline(channel, request).await?;
        if request.view == TimelineView::Flat {
            let armed = self
                .owed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(root) = armed {
                page.messages
                    .retain(|message| message.reply_to.as_ref() != Some(&root));
                page.owed_threads.push(root);
            }
        }
        Ok(page)
    }

    async fn fetch_thread_message(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        message_id: &MessageId,
    ) -> Result<vibe_talk::model::Message, ChatError> {
        self.inner
            .fetch_thread_message(channel, thread_id, message_id)
            .await
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<vibe_talk::model::Message, ChatError> {
        self.inner.post_message(channel, content, reply_to).await
    }
}

/// As [`deployment`], counting over an [`OwedOnce`] timeline provider.
async fn owed_deployment(tag: &str) -> (Deployment, Arc<OwedOnce>) {
    let dir = TempDir::new(tag);
    let (mut state, fake, _voice) = testing::state_from_toml(&testing::config_toml());
    let read = ChannelId(READ_CHANNEL.to_owned());
    let ids = (0..12)
        .map(|n| fake.seed_at(&read, "Ada", &format!("message {n}"), T0 + n * MINUTE))
        .collect();
    let owed = Arc::new(OwedOnce {
        inner: Arc::new(TimelineChat::new(fake.clone())),
        owed: std::sync::Mutex::new(None),
    });
    let provider: Arc<dyn ChatClient> = owed.clone();
    let counting = Arc::new(CountingChat::new(provider));
    state.replace_chat(counting.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    (
        Deployment {
            state,
            fake,
            counting,
            clock,
            ids,
            _dir: dir,
        },
        owed,
    )
}

#[tokio::test]
async fn replies_an_all_read_left_out_as_owed_arrive_without_another_page_read() {
    // `#2278`, through ops: the behind All read records its dropped thread as owed;
    // the scheduled re-read — not the next poll — is what brings its replies in.
    let (d, owed) = owed_deployment("state-sync-owed").await;
    let read = ChannelId(READ_CHANNEL.to_owned());
    let root = d.ids[5].clone();
    // Prime All from the provider, root alone in its thread. Untagged
    // HTTP is decoupled (`#3204`): wait for the read behind the dated
    // miss, and leave neither its landed page nor its schedule slot,
    // or the poll below takes the landed page and reads nothing.
    ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=flat&limit=50"),
        WRITE_TOKEN,
    )
    .await;
    claim_free(&d.state, READ_CHANNEL, TimelineView::Flat, 50).await;
    d.state.landed.age(Duration::from_secs(3600));
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    d.clock.advance(2 * HOUR);

    let late = d.fake.seed_reply(&read, "Ada", "owed reply", &root);
    let mut subscription = d.state.live.subscribe(&read, None);
    while subscription.receiver.try_recv().is_ok() {}
    owed.arm(root.clone());
    let body = ok(
        &d.state,
        &path(READ_CHANNEL, "/timeline?view=flat&limit=50&reason=poll"),
        WRITE_TOKEN,
    )
    .await;
    assert_answered_at_once(&body);
    assert!(
        !texts(&body).iter().any(|text| text == "owed reply"),
        "the stand-in predates the reply: {body}"
    );

    // No page read from here: the owed re-read, aged due, publishes the reply live.
    claim_free(&d.state, READ_CHANNEL, TimelineView::Flat, 50).await;
    d.state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_EVERY);
    live_arrival(&mut subscription, &late).await;
}

/// How one route stands under the principle today. `bound` is the worst wait the audit
/// evidenced in code (never a latency claim about a run); `step` is the audit step that
/// removes the wait, or `JUSTIFY` where it may stay with that bound kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// Asserted above: answers while the provider is held (`answers_while_held`).
    Held,
    /// Asserted above: begins no upstream call at all (`zero_cases`).
    Zero,
    /// No upstream await: this server's store, settings, telemetry, or an enqueue.
    /// Classification-frozen in S0; the step that changes a family asserts it.
    Local,
    /// Awaits a chat-provider or model call before answering, on some condition.
    Awaited {
        /// Worst evidenced wait, in words.
        bound: &'static str,
        /// Audit step (`S1`..`S6`) or `JUSTIFY`.
        step: &'static str,
    },
    /// Awaits an upstream that is not `ChatClient` (documents, voice vendor): this file
    /// cannot hold it, so it is named until its step adds a double at that seam.
    NotChat {
        /// Worst evidenced wait, in words.
        bound: &'static str,
        /// Audit step (`S1`..`S6`) or `JUSTIFY`.
        step: &'static str,
    },
    /// An upstream write (or a join on one) awaited before answering.
    WriteAwaited {
        /// Worst evidenced wait, in words.
        bound: &'static str,
        /// Audit step (`S1`..`S6`) or `JUSTIFY`.
        step: &'static str,
    },
    /// Not a page data read: no state-sync verdict is owed here.
    Excluded {
        /// Why it is out of page scope.
        reason: &'static str,
    },
}

#[derive(Debug)]
struct Entry {
    method: &'static str,
    path: &'static str,
    class: Class,
}

const fn e(method: &'static str, path: &'static str, class: Class) -> Entry {
    Entry {
        method,
        path,
        class,
    }
}

/// Every route the router serves, classified. Order follows `scope_first`'s inventory;
/// `every_router_route_is_classified` checks it against the router source itself, so the
/// order is for readers, not for the test.
fn classification() -> Vec<Entry> {
    vec![
        e(
            "GET",
            "/healthz",
            Class::Excluded {
                reason: "liveness, non-page",
            },
        ),
        e(
            "GET",
            "/readyz",
            Class::Excluded {
                reason: "readiness, non-page",
            },
        ),
        e(
            "GET",
            "/",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/voice",
            Class::Excluded {
                reason: "page shell redirect",
            },
        ),
        e(
            "GET",
            "/voice/",
            Class::Excluded {
                reason: "page shell redirect",
            },
        ),
        e(
            "GET",
            "/voice.js",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/contract.js",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/voice.css",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/style.css",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/manifest.webmanifest",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/icons/{name}",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        e(
            "GET",
            "/assets/{name}",
            Class::Excluded {
                reason: "page shell static",
            },
        ),
        // #2852: both fetch routes start the flight behind the answer
        // (asserted with the fetcher held below); `wait: true` and the
        // tool reason are the named condition in CONDITIONS.
        e("GET", "/api/v1/documents", Class::Zero),
        e("POST", "/api/v1/documents/fetch", Class::Held),
        e("POST", "/api/v1/documents/fetch-recent", Class::Held),
        e("GET", "/api/v1/documents/search", Class::Zero),
        e("DELETE", "/api/v1/documents/cache", Class::Local),
        e("GET", "/api/v1/documents/{key}", Class::Zero),
        e(
            "GET",
            "/api/v1/documents/{key}/freshness",
            Class::NotChat {
                bound: "document upstream 15s",
                step: "S5",
            },
        ),
        e(
            "POST",
            "/api/v1/documents/{key}/speech/prepare",
            Class::Local,
        ),
        e("GET", "/api/v1/channels", Class::Zero),
        e(
            "GET",
            "/api/v1/activity",
            Class::Awaited {
                bound: "heads 1s + watch 2.5s, cold 8s",
                step: "S3",
            },
        ),
        e("GET", "/api/v1/agent-tools", Class::Zero),
        e("GET", "/api/v1/client-config", Class::Zero),
        e(
            "POST",
            "/api/v1/live/events",
            Class::Excluded {
                reason: "adapter ingest credential",
            },
        ),
        e(
            "POST",
            "/api/v1/live/hints",
            Class::Excluded {
                reason: "adapter ingest credential",
            },
        ),
        e(
            "POST",
            "/api/v1/live/short-refs",
            Class::Excluded {
                reason: "adapter ingest credential",
            },
        ),
        e(
            "POST",
            "/api/v1/live/tail",
            Class::Excluded {
                reason: "adapter ingest credential",
            },
        ),
        e(
            "GET",
            "/api/v1/live/tail",
            Class::Excluded {
                reason: "adapter ingest credential",
            },
        ),
        e("POST", "/api/v1/live/tail/restart", Class::Local),
        e(
            "GET",
            "/api/v1/diagnostics",
            Class::Awaited {
                bound: "admin deadline budget; numeric bound to record",
                step: "JUSTIFY",
            },
        ),
        e(
            "GET",
            "/api/v1/signed-url",
            Class::NotChat {
                bound: "vendor mint, no bound in handler",
                step: "S6",
            },
        ),
        e(
            "GET",
            "/api/v1/read-aloud/voices",
            Class::NotChat {
                bound: "vendor list, no bound in handler",
                step: "S6",
            },
        ),
        e("POST", "/api/v1/pair", Class::Local),
        e("POST", "/api/v1/pair/redeem", Class::Local),
        e(
            "GET",
            "/api/v1/voice-session",
            Class::NotChat {
                bound: "live vendor mint",
                step: "JUSTIFY",
            },
        ),
        e(
            "GET",
            "/api/v1/voice-socket",
            Class::Excluded {
                reason: "websocket relay; live vendor dial 10s",
            },
        ),
        e("GET", "/api/v1/voice-relays", Class::Zero),
        e("GET", "/api/v1/voice-agent", Class::Zero),
        e(
            "POST",
            "/api/v1/voice-recap",
            Class::Awaited {
                bound: "own-session poll about 5s, no chat read",
                step: "S6",
            },
        ),
        e("DELETE", "/api/v1/voice-recap", Class::Local),
        e("GET", "/api/v1/voice-recap/{id}", Class::Zero),
        e("DELETE", "/api/v1/voice-recap/{id}", Class::Local),
        e("POST", "/api/v1/voice-timing", Class::Local),
        e("POST", "/api/v1/voice-health", Class::Local),
        e("POST", "/api/v1/voice-end", Class::Local),
        e("POST", "/api/v1/scroll-trace", Class::Local),
        e("POST", "/api/v1/freeze-report", Class::Local),
        e("POST", "/api/v1/voice-heard", Class::Local),
        e("GET", "/api/v1/channels/{channel_id}/messages", Class::Held),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/messages/{message_id}",
            Class::Awaited {
                bound: "provider lookup, unbounded in ops",
                step: "S3",
            },
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/messages/{message_id}/summary",
            Class::Awaited {
                bound: "provider window + model on miss",
                step: "S4",
            },
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/page",
            Class::Awaited {
                bound: "span reads, unbounded in ops",
                step: "S3",
            },
        ),
        e("GET", "/api/v1/channels/{channel_id}/timeline", Class::Held),
        // `#2385`: from the copy alone; its case also requires no call begun at all.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/threads/{thread_id}/layout",
            Class::Held,
        ),
        // `#2426` R5a: from the copy alone, as the thread's; its case requires no call begun.
        e("GET", "/api/v1/channels/{channel_id}/layout", Class::Held),
        // `#2919 thread-picker-pinned-paging`: from the server's records and copy alone.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/pinned-threads",
            Class::Held,
        ),
        e("GET", "/api/v1/channels/{channel_id}/search", Class::Held),
        e("GET", "/api/v1/search", Class::Held),
        // `#1697`: a cache miss fetches upstream once; hits are local.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/files/{file_id}",
            Class::Awaited {
                bound: "one files.info plus one bounded download on a miss",
                step: "JUSTIFY",
            },
        ),
        // `#2870`: from the copy alone; its case requires no call begun.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/mention-people",
            Class::Held,
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/count",
            Class::Awaited {
                bound: "span reads, unbounded in ops",
                step: "S3",
            },
        ),
        e("GET", "/api/v1/transcripts", Class::Zero),
        e(
            "GET",
            "/api/v1/transcripts/{channel_id}/{thread_id}",
            Class::Held,
        ),
        e("GET", "/api/v1/channels/{channel_id}/digest", Class::Held),
        e("GET", "/api/v1/channels/{channel_id}/recap", Class::Held),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/catchup",
            Class::Awaited {
                bound: "model awaited, 60s floor per call",
                step: "S4",
            },
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/catchup/preview",
            Class::Held,
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/catchup/record",
            Class::Zero,
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/catchup/messages",
            Class::Awaited {
                bound: "model follow-up awaited",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/catchup/update",
            Class::Awaited {
                bound: "model update awaited",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/catchup/new-summary",
            Class::Awaited {
                bound: "model summary awaited",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/glossary/lookup",
            Class::Awaited {
                bound: "cache retrieval + model on miss",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/glossary/candidate",
            Class::Awaited {
                bound: "model on long span",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/glossary/extract",
            Class::Awaited {
                bound: "cache search + model",
                step: "S4",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/glossary/delete",
            Class::Local,
        ),
        e("GET", "/api/v1/glossary/terms", Class::Zero),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/glossary/grounding",
            Class::Zero,
        ),
        // `#3457 understanding-metric-report`: the daily page's drill-down reads
        // this server's own understanding records off disk, behind the write
        // scope; it never calls the chat upstream.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/glossary/understanding",
            Class::Zero,
        ),
        e("GET", "/api/v1/channels/{channel_id}/drafts", Class::Zero),
        e("PUT", "/api/v1/channels/{channel_id}/drafts", Class::Local),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/drafts",
            Class::Local,
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/resolve",
            Class::Awaited {
                bound: "recent provider read",
                step: "S3",
            },
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/short-refs/resolve",
            Class::Zero,
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/reply",
            Class::WriteAwaited {
                bound: "sync post + verify by default; accepted arm enqueues",
                step: "S6",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/reply/outcome",
            Class::WriteAwaited {
                bound: "bounded watch 25s",
                step: "JUSTIFY",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/ask",
            Class::Awaited {
                bound: "agent stub awaited",
                step: "S4",
            },
        ),
        e("GET", "/api/v1/post-proposals", Class::Zero),
        e(
            "POST",
            "/api/v1/post-proposals",
            Class::WriteAwaited {
                bound: "may post when approval allows direct send",
                step: "JUSTIFY",
            },
        ),
        e(
            "POST",
            "/api/v1/post-proposals/commit",
            Class::WriteAwaited {
                bound: "owner-confirmed post",
                step: "JUSTIFY",
            },
        ),
        e("POST", "/api/v1/post-proposals/cancel", Class::Local),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/stream",
            Class::Excluded {
                reason: "long-lived stream; sync subscribe",
            },
        ),
        e(
            "GET",
            "/api/v1/live/stream",
            Class::Excluded {
                reason: "long-lived stream; sync subscribe",
            },
        ),
        e("GET", "/api/v1/conversations", Class::Zero),
        e("DELETE", "/api/v1/conversations", Class::Local),
        e(
            "GET",
            "/api/v1/conversations/{conversation_id}",
            Class::Zero,
        ),
        e(
            "DELETE",
            "/api/v1/conversations/{conversation_id}",
            Class::Local,
        ),
        e(
            "POST",
            "/api/v1/conversations/{conversation_id}/turns",
            Class::Local,
        ),
        e(
            "GET",
            "/api/v1/conversations/{conversation_id}/replay",
            Class::Zero,
        ),
        e("GET", "/api/v1/transcript", Class::Zero),
        e("DELETE", "/api/v1/storage", Class::Local),
        e("PUT", "/api/v1/message-cache", Class::Local),
        e("DELETE", "/api/v1/message-cache", Class::Local),
        e("GET", "/api/v1/inbox", Class::Zero),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/messages/{message_id}/speak",
            Class::Awaited {
                bound: "cold provider read unbounded, then vendor",
                step: "S6",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/speech/prepare",
            Class::Awaited {
                bound: "1.5s + 1.5s; window lock across fetch",
                step: "S6",
            },
        ),
        e(
            "GET",
            "/api/v1/speech/{ticket}",
            Class::NotChat {
                bound: "vendor stream; join bounded 25s",
                step: "S6",
            },
        ),
        e("POST", "/api/v1/speech/{ticket}/timing", Class::Local),
        e("POST", "/api/v1/speech/{ticket}/failure", Class::Local),
        e(
            "GET",
            "/api/v1/speech/{ticket}/failure",
            Class::Excluded {
                reason: "ticket-gated local failure read",
            },
        ),
        e(
            "POST",
            "/api/v1/channels",
            Class::Awaited {
                bound: "registration lock across register + probe",
                step: "S6",
            },
        ),
        e("GET", "/api/v1/channel-directory", Class::Held),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}",
            Class::Awaited {
                bound: "registration lock queue",
                step: "S6",
            },
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/hidden",
            Class::Awaited {
                bound: "registration lock queue",
                step: "S6",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/dismiss",
            Class::Awaited {
                bound: "through arm awaits window; plain dismiss local",
                step: "S3",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/restore",
            Class::Local,
        ),
        e("POST", "/api/v1/own-read/apply", Class::Local),
        e("POST", "/api/v1/channels/{channel_id}/read", Class::Local),
        e("DELETE", "/api/v1/channels/{channel_id}/read", Class::Local),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/upstream-read",
            Class::WriteAwaited {
                bound: "cold scope read + mark; floor lock",
                step: "S5",
            },
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/upstream-clear",
            Class::Zero,
        ),
        e(
            "PUT",
            "/api/v1/channels/{channel_id}/upstream-clear",
            Class::Local,
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/upstream-clear/now",
            Class::Awaited {
                bound: "provider read + push wait 45s",
                step: "S5",
            },
        ),
        e("GET", "/api/v1/channels/{channel_id}/history", Class::Zero),
        e("PUT", "/api/v1/channels/{channel_id}/history", Class::Local),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/history/prioritize",
            Class::Local,
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/history/prioritize",
            Class::Local,
        ),
        e("PUT", "/api/v1/channels/{channel_id}/alias", Class::Local),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/alias",
            Class::Local,
        ),
        e("PUT", "/api/v1/noise-rules", Class::Local),
        e("GET", "/api/v1/voice-settings", Class::Zero),
        e("PUT", "/api/v1/voice-settings", Class::Local),
        e("GET", "/api/v1/client-settings", Class::Zero),
        e("PUT", "/api/v1/client-settings", Class::Local),
        e("GET", "/api/v1/voice-prompt", Class::Zero),
        e("PUT", "/api/v1/voice-prompt", Class::Local),
        e("GET", "/api/v1/voice-post-prefix", Class::Zero),
        e("PUT", "/api/v1/voice-post-prefix", Class::Local),
        e("DELETE", "/api/v1/voice-post-prefix", Class::Local),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/not-noise",
            Class::Local,
        ),
        e("GET", "/api/v1/channels/{channel_id}/pins", Class::Zero),
        e(
            "PUT",
            "/api/v1/channels/{channel_id}/pins/{message_id}",
            Class::Local,
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/pins/{message_id}",
            Class::Local,
        ),
        e(
            "GET",
            "/api/v1/channels/{channel_id}/thread-pins",
            Class::Zero,
        ),
        e(
            "PUT",
            "/api/v1/channels/{channel_id}/thread-pins/{thread_id}",
            Class::Local,
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/thread-pins/{thread_id}",
            Class::Local,
        ),
        e("GET", "/api/v1/labels", Class::Zero),
        e("POST", "/api/v1/label-groups", Class::Local),
        e("PUT", "/api/v1/label-groups/{id}", Class::Local),
        e("DELETE", "/api/v1/label-groups/{id}", Class::Local),
        // `#2279 vibe-talk-post-facto-labels`: menu labels, this server's own store and its
        // cached copy of the text; never an upstream read or write.
        e(
            "GET",
            "/api/v1/channels/{channel_id}/message-labels",
            Class::Local,
        ),
        e(
            "PUT",
            "/api/v1/channels/{channel_id}/message-labels/{message_id}",
            Class::Local,
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/message-labels/{message_id}",
            Class::Local,
        ),
        // `#3510 discord-short-links`: held rows redrawn from this server's own copy
        // alone, as an around read is. A row the copy lacks is absent, never fetched,
        // so no page ask can spend the provider.
        e(
            "POST",
            "/api/v1/channels/{channel_id}/rendered-bodies",
            Class::Local,
        ),
        e("GET", "/api/v1/channels/{channel_id}/bookmark", Class::Zero),
        e(
            "PUT",
            "/api/v1/channels/{channel_id}/bookmark",
            Class::Local,
        ),
        e(
            "DELETE",
            "/api/v1/channels/{channel_id}/bookmark",
            Class::Local,
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/fake-seed",
            Class::Excluded {
                reason: "test instances only",
            },
        ),
        e(
            "POST",
            "/api/v1/channels/{channel_id}/thread-hues",
            Class::Local,
        ),
    ]
}

/// Conditions of an asserted route that still go provider-first, each with its bound and
/// the step that removes it. The asserted cases above prime the route out of these
/// conditions; naming them here is what keeps that priming honest.
const CONDITIONS: &[(&str, &str, &str)] = &[
    (
        "recent window refresh failure",
        "next catch-up re-reads; rate-limit backoff 30s",
        "S3",
    ),
    (
        "refused-class provider errors (access, cursor, refusal)",
        "error returned even when rows are held",
        "JUSTIFY",
    ),
    (
        "document fetch and fetch-recent with wait:true or the tool reason",
        "document upstream 15s; fetch-recent serial to 20 x 15s (asserted cases are the page's behind shape)",
        "JUSTIFY",
    ),
    (
        "post-proposals with wait above zero",
        "bounded watch to 25s (asserted case uses wait=0)",
        "JUSTIFY",
    ),
];

/// Route templates the held cases above exercise. Kept in step with `Class::Held` by
/// `every_router_route_is_classified`.
const HELD_TEMPLATES: &[(&str, &str)] = &[
    ("GET", "/api/v1/channels/{channel_id}/timeline"),
    ("GET", "/api/v1/channels/{channel_id}/messages"),
    ("GET", "/api/v1/channels/{channel_id}/search"),
    ("GET", "/api/v1/search"),
    ("GET", "/api/v1/channels/{channel_id}/mention-people"),
    ("GET", "/api/v1/channels/{channel_id}/digest"),
    ("GET", "/api/v1/channels/{channel_id}/recap"),
    (
        "GET",
        "/api/v1/channels/{channel_id}/threads/{thread_id}/layout",
    ),
    ("GET", "/api/v1/channels/{channel_id}/layout"),
    ("GET", "/api/v1/channels/{channel_id}/pinned-threads"),
    ("GET", "/api/v1/channels/{channel_id}/catchup/preview"),
    ("GET", "/api/v1/transcripts/{channel_id}/{thread_id}"),
    ("GET", "/api/v1/channel-directory"),
    ("POST", "/api/v1/documents/fetch"),
    ("POST", "/api/v1/documents/fetch-recent"),
];

/// Every `(METHOD, path)` the router source registers with a literal path. The same
/// deliberately small reading as `scope_first::routes_in_router_source`, failing closed on
/// a registration shape it cannot read: state-sync completeness must not depend on a
/// second hand-kept list staying in step by goodwill.
fn routes_in_router_source() -> BTreeSet<(String, String)> {
    let whole = include_str!("../src/http/mod.rs");
    let (outer, source) = whole
        .split_once("\nfn routes(")
        .expect("src/http/mod.rs has a `fn routes`");
    assert!(
        outer.matches(".fallback_service(").count() == 1
            && outer.contains(".fallback_service(routes(state.clone()))")
            && !outer.contains(".route("),
        "outside `fn routes`, src/http/mod.rs may only wrap `routes` in the outer router"
    );
    for unread in [
        ".route_service(",
        ".nest(",
        ".nest_service(",
        ".merge(",
        ".fallback_service(",
    ] {
        assert!(
            !source.contains(unread) && (unread == ".fallback_service(" || !outer.contains(unread)),
            "src/http/mod.rs registers routes with `{unread}`, which this inventory cannot read"
        );
    }
    let mut found = BTreeSet::new();
    let mut constants = 0;
    let mut rest = source;
    while let Some(at) = rest.find(".route(") {
        rest = &rest[at + ".route(".len()..];
        let mut depth = 1;
        let end = rest
            .char_indices()
            .find_map(|(index, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index);
                        }
                    }
                    _ => {}
                }
                None
            })
            .expect("every .route( call closes");
        let arguments = &rest[..end];
        let Some(literal) = arguments.trim_start().strip_prefix('"') else {
            assert!(
                arguments
                    .trim_start()
                    .starts_with("crate::mcp::transport::MCP_PATH"),
                "a route whose path is neither a literal nor MCP_PATH: {arguments}"
            );
            constants += 1;
            continue;
        };
        let path = &literal[..literal.find('"').expect("a closed literal")];
        for method in [
            "get", "post", "put", "delete", "patch", "head", "options", "trace", "connect", "any",
            "on",
        ] {
            let needle = format!("{method}(");
            let mut from = 0;
            while let Some(offset) = arguments[from..].find(&needle) {
                let index = from + offset;
                let before = arguments[..index].chars().next_back();
                if !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    found.insert((method.to_ascii_uppercase(), path.to_owned()));
                }
                from = index + needle.len();
            }
        }
    }
    assert_eq!(
        constants, 1,
        "exactly one route, /mcp, is registered by constant (excluded: model transport)"
    );
    found
}

fn step_is_named(step: &str) -> bool {
    matches!(step, "S1" | "S2" | "S3" | "S4" | "S5" | "S6" | "JUSTIFY")
}

#[test]
fn every_router_route_is_classified() {
    let listed: BTreeSet<(String, String)> = classification()
        .iter()
        .map(|entry| (entry.method.to_owned(), entry.path.to_owned()))
        .collect();
    assert_eq!(
        classification().len(),
        listed.len(),
        "a route is classified twice"
    );
    let served = routes_in_router_source();
    let unlisted: Vec<_> = served.difference(&listed).collect();
    let stale: Vec<_> = listed.difference(&served).collect();
    assert!(
        unlisted.is_empty() && stale.is_empty(),
        "routes served but not classified: {unlisted:?}; classified but not served: {stale:?}"
    );

    // Asserted classes and the cases that assert them, in step both ways.
    let held: BTreeSet<(String, String)> = classification()
        .iter()
        .filter(|entry| entry.class == Class::Held)
        .map(|entry| (entry.method.to_owned(), entry.path.to_owned()))
        .collect();
    let held_cases: BTreeSet<(String, String)> = HELD_TEMPLATES
        .iter()
        .map(|(method, path)| ((*method).to_owned(), (*path).to_owned()))
        .collect();
    assert_eq!(held, held_cases, "Held routes and held cases differ");
    let zero: BTreeSet<String> = classification()
        .iter()
        .filter(|entry| entry.class == Class::Zero)
        .map(|entry| {
            assert_eq!(entry.method, "GET", "Zero is a read class: {entry:?}");
            entry.path.to_owned()
        })
        .collect();
    let zero_covered: BTreeSet<String> = zero_cases()
        .iter()
        .map(|(template, _)| (*template).to_owned())
        .collect();
    assert_eq!(zero, zero_covered, "Zero routes and zero cases differ");

    // No unnamed debt: every awaited entry carries its bound and its step, every
    // exclusion its reason.
    for entry in classification() {
        let whereabouts = format!("{} {}", entry.method, entry.path);
        match entry.class {
            Class::Awaited { bound, step }
            | Class::NotChat { bound, step }
            | Class::WriteAwaited { bound, step } => {
                assert!(!bound.is_empty(), "{whereabouts}: awaited with no bound");
                assert!(
                    step_is_named(step),
                    "{whereabouts}: step {step:?} is not S1..S6 or JUSTIFY"
                );
            }
            Class::Excluded { reason } => {
                assert!(!reason.is_empty(), "{whereabouts}: excluded with no reason");
            }
            Class::Held | Class::Zero | Class::Local => {}
        }
    }
}

#[test]
fn every_condition_has_a_bound_and_a_step() {
    let mut names = BTreeSet::new();
    for (name, bound, step) in CONDITIONS {
        assert!(names.insert(*name), "condition listed twice: {name}");
        assert!(!bound.is_empty(), "{name}: no bound");
        assert!(
            step_is_named(step),
            "{name}: step {step:?} is not S1..S6 or JUSTIFY"
        );
    }
    assert!(
        !CONDITIONS
            .iter()
            .any(|(name, _, _)| name.starts_with("cold view")),
        "the cold-view condition is fixed, not listed"
    );
    // The timeline conditions (place, threads, forward, older, side and
    // counts, serving-off) were removed by fixing them through `#3204`;
    // the held cases here and in `cache_miss_at_once` are their proof.
    // S2 removed the behind-failure and flat-owed conditions by fixing them; the
    // retry cases above are their proof now, not entries here. S1's cold step
    // (`#2848`) did the same for the cold view: the cold test above is its proof.
}

/// A document fetcher held open until released (`#2852`): the seam this file
/// could not hold while documents stayed `NotChat`.
#[derive(Default)]
struct HeldFetcher {
    released: std::sync::Mutex<bool>,
    entered: std::sync::Mutex<usize>,
    wake: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl vibe_talk::documents::Fetcher for HeldFetcher {
    async fn fetch(
        &self,
        _entry: &vibe_talk::documents::Entry,
    ) -> Result<vibe_talk::documents::FetchedRaw, vibe_talk::documents::FetchError> {
        *self.entered.lock().expect("lock") += 1;
        loop {
            let notified = self.wake.notified();
            tokio::pin!(notified);
            let _ = notified.as_mut().enable();
            if *self.released.lock().expect("lock") {
                break;
            }
            notified.await;
        }
        Ok(vibe_talk::documents::FetchedRaw {
            content: "# Doc\n\nWords.\n".to_owned(),
            version: Some("v1".to_owned()),
            moved_to: None,
        })
    }
    async fn current_version(
        &self,
        _entry: &vibe_talk::documents::Entry,
    ) -> Result<Option<String>, vibe_talk::documents::FetchError> {
        Ok(None)
    }
}

/// `#2852 documents-held-first-paint`: the page's fetch and fetch-recent
/// answer while the document fetcher is held — the flight runs behind the
/// answer, so a route that awaited it could not complete here at any load.
#[tokio::test]
async fn document_fetches_answer_while_the_fetcher_is_held() {
    let (mut state, _discord, _elevenlabs) = testing::state_parts();
    let index = Arc::new(vibe_talk::documents::Index::new(Vec::new()));
    for (name, ms) in [("a", 1_000), ("b", 2_000)] {
        index.apply_message(
            READ_CHANNEL,
            &format!("m-{name}"),
            Some(ms),
            "agent",
            None,
            &format!("https://github.com/octo/widgets/blob/main/docs/{name}.md"),
        );
    }
    let fetcher = Arc::new(HeldFetcher::default());
    state.documents = Arc::new(vibe_talk::documents::Service::new(
        index,
        fetcher.clone(),
        100,
        1 << 20,
    ));
    let app = vibe_talk::http::router(state);
    let post = |uri: &'static str, body: Value| {
        let app = app.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri(uri)
                .header("authorization", format!("Bearer {WRITE_TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request");
            let response = tokio::time::timeout(WAIT, app.oneshot(request))
                .await
                .expect("the route answered while the fetcher was held")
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
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let (status, body) = post(
        "/api/v1/documents/fetch",
        serde_json::json!({ "key": "github:octo/widgets@main:docs/a.md" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetching"], true, "{body}");
    let (status, body) = post(
        "/api/v1/documents/fetch-recent",
        serde_json::json!({ "limit": 20 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["attempts"].is_array(), "{body}");
    // The flights really are out (not skipped): one fetcher call stands held.
    tokio::time::timeout(WAIT, async {
        while *fetcher.entered.lock().expect("lock") == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a flight entered the fetcher");
    *fetcher.released.lock().expect("lock") = true;
    fetcher.wake.notify_waiters();
}
