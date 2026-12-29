//! End-to-end tests of the live stream: `GET /api/v1/channels/{id}/stream`.
//!
//! Driven through the real router, exactly as `tests/api.rs` drives everything else, so the
//! bearer check, the channel allowlist, the SSE framing and the headers are the ones a browser
//! would meet.
//!
//! **One harness detail is load-bearing and cost an hour the first time.** `BodyExt::collect()`
//! HANGS on an endless body: an SSE response never ends, so "read the whole body and assert on it"
//! is a test that never finishes and reports nothing. Frames are read INCREMENTALLY here, inside a
//! `tokio::time::timeout`, and the timeout is what turns "the page never got the message" into a
//! failure instead of a hung suite.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::http::router;
use vibe_talk::live::LiveHub;
use vibe_talk::model::ChannelId;
use vibe_talk::state::AppState;
use vibe_talk::store::StateStore as _;
use vibe_talk::testing::{READ_CHANNEL, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};

struct Harness {
    router: axum::Router,
    discord: Arc<FakeDiscord>,
    live: Arc<LiveHub>,
    state: AppState,
}

fn harness() -> Harness {
    let (state, discord) = vibe_talk::testing::state();
    let live = Arc::clone(&state.live);
    Harness {
        router: router(state.clone()),
        discord,
        live,
        state,
    }
}

async fn add_channel(harness: &Harness, id: &str, label: &str) -> StatusCode {
    harness
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/channels")
                .header("authorization", format!("Bearer {WRITE_TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "id": id, "label": label }).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("router responds")
        .status()
}

async fn wait_for_fetches(discord: &FakeDiscord, minimum: usize) {
    for _ in 0..100 {
        if discord.fetch_count() >= minimum {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "the poller made {} fetches, fewer than the expected {minimum}",
        discord.fetch_count()
    );
}

/// Ingest whatever the fake currently holds for `channel`, exactly as a poll tick would.
///
/// This is the real [`vibe_talk::live::poll_once`], not a shortcut around it, so the seeding rule
/// applies here too: the first call publishes nothing.
async fn tick(harness: &Harness, channel: &ChannelId, cursor: &mut Option<u64>) -> usize {
    vibe_talk::live::poll_once(
        harness.discord.as_ref(),
        harness.live.as_ref(),
        channel,
        50,
        cursor,
    )
    .await
    .expect("the fake reads")
    .published
}

async fn open(
    harness: &Harness,
    uri: &str,
    token: Option<&str>,
    last_event_id: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(id) = last_event_id {
        builder = builder.header("last-event-id", id);
    }
    harness
        .router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("router responds")
}

/// The stream text with summaries-health frames removed: every stream now
/// carries the summaries standing at attach (`#2722`), and these helpers
/// read message-shaped events.
fn without_summaries(text: &str) -> String {
    text.split("\n\n")
        .filter(|frame| !frame.contains("event: summaries_health"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Read frames until `want` complete SSE events have arrived, or fail by timing out.
///
/// An SSE event ends at a blank line, so counting `\n\n` counts events.
async fn read_events(body: &mut Body, want: usize) -> String {
    let mut text = String::new();
    while without_summaries(&text).matches("\n\n").count() < want {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .unwrap_or_else(|_| {
                panic!("the stream produced nothing within five seconds; so far: {text:?}")
            })
            .expect("the stream ended before it delivered anything")
            .expect("the frame is readable");
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
    without_summaries(&text)
}

/// Read frames until the stream ENDS, or fail by timing out.
///
/// The counterpart of [`read_events`], and the only way to assert that a stream stopped: reading
/// for a fixed number of events cannot tell "there are no more" from "the next one is late".
async fn read_to_end(body: &mut Body) -> String {
    let mut text = String::new();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .unwrap_or_else(|_| {
                panic!("the stream was still open after five seconds; so far: {text:?}")
            });
        let Some(frame) = frame else {
            return text;
        };
        let frame = frame.expect("the frame is readable");
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_channel_added_while_the_poller_is_running_publishes_new_messages() {
    let harness = harness();
    let interval = Duration::from_secs(10);
    let poller = tokio::spawn(vibe_talk::live::poll_forever(
        harness.state.clone(),
        None,
        harness.state.chat.clone(),
        50,
        interval,
    ));
    wait_for_fetches(harness.discord.as_ref(), 2).await;

    let fresh = ChannelId("3333333333333333333".to_owned());
    harness
        .discord
        .seed(&fresh, "codex-eng", "present when the channel was added");
    assert_eq!(
        add_channel(&harness, fresh.as_str(), "second team").await,
        StatusCode::OK
    );
    let after_add_probe = harness.discord.fetch_count();

    tokio::time::advance(interval).await;
    wait_for_fetches(harness.discord.as_ref(), after_add_probe + 3).await;
    let mut subscription = harness.live.subscribe(&fresh, None);
    assert!(
        subscription.replay.is_empty(),
        "the first poll of a newly added channel must seed its cursor, not publish its history"
    );

    harness
        .discord
        .seed(&fresh, "codex-eng", "arrived after the channel was added");
    let before_live_tick = harness.discord.fetch_count();
    tokio::time::advance(interval).await;
    wait_for_fetches(harness.discord.as_ref(), before_live_tick + 1).await;
    let published = subscription.receiver.try_recv().expect(
        "the running poller did not publish a message from the channel added through the API",
    );
    assert_eq!(
        published.message.content,
        "arrived after the channel was added"
    );
    poller.abort();
}

#[tokio::test(start_paused = true)]
async fn a_channel_restored_at_startup_is_polled_and_publishes_new_messages() {
    let (state, discord, store) = vibe_talk::testing::state_with_store();
    let fresh = ChannelId("4444444444444444444".to_owned());
    store
        .add_channel(&fresh, "restored team", false, None, 1)
        .await
        .expect("store added channel");
    assert_eq!(
        state
            .restore_added_channels()
            .await
            .expect("restore channels"),
        1
    );
    discord.seed(&fresh, "codex-eng", "present at startup");

    let interval = Duration::from_secs(10);
    let poller = tokio::spawn(vibe_talk::live::poll_forever(
        state.clone(),
        None,
        state.chat.clone(),
        50,
        interval,
    ));
    wait_for_fetches(discord.as_ref(), 3).await;
    let mut subscription = state.live.subscribe(&fresh, None);
    assert!(
        subscription.replay.is_empty(),
        "the startup poll must seed the restored channel instead of replaying old history"
    );

    discord.seed(&fresh, "codex-eng", "arrived after restart");
    let before_live_tick = discord.fetch_count();
    tokio::time::advance(interval).await;
    wait_for_fetches(discord.as_ref(), before_live_tick + 1).await;
    let published = subscription
        .receiver
        .try_recv()
        .expect("the poller did not publish a message from the restored channel");
    assert_eq!(published.message.content, "arrived after restart");
    poller.abort();
}

/// The `data:` payloads of every complete event in `text`, parsed.
fn payloads(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|json| serde_json::from_str(json.trim()).ok())
        .collect()
}

/// Read frames exactly as sent, summaries-health frames included: the
/// attach-standing test's reader.
async fn read_events_raw(body: &mut Body, want: usize) -> String {
    let mut text = String::new();
    while text.matches("\n\n").count() < want {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .unwrap_or_else(|_| {
                panic!("the stream produced nothing within five seconds; so far: {text:?}")
            })
            .expect("the stream ended before it delivered anything")
            .expect("the frame is readable");
        if let Some(data) = frame.data_ref() {
            text.push_str(&String::from_utf8_lossy(data));
        }
    }
    text
}

#[tokio::test]
async fn an_unauthenticated_caller_cannot_open_a_stream() {
    let harness = harness();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_channel_outside_the_allowlist_is_refused_rather_than_streamed_empty() {
    // The failure this exists for: a stream is the one route where "no such channel" and "nothing
    // is happening in that channel" look identical from the client, forever. So it must refuse.
    let harness = harness();
    let response = open(
        &harness,
        "/api/v1/channels/9999999999/stream",
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("an error body is finite")
        .to_bytes();
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(payload["error"], "unknown_channel");
}

#[tokio::test]
async fn a_message_published_after_attach_reaches_an_attached_subscriber() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    harness.discord.seed(&channel, "codex-eng", "already here");
    let mut cursor = None;
    assert_eq!(
        tick(&harness, &channel, &mut cursor).await,
        0,
        "the seeding tick must publish nothing"
    );

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    harness
        .discord
        .seed(&channel, "claude-integ", "the runner came back");
    assert_eq!(tick(&harness, &channel, &mut cursor).await, 1);

    let text = read_events(&mut body, 1).await;
    assert!(
        text.contains("event: message"),
        "every event must name itself so a page can branch on the type: {text:?}"
    );
    assert!(
        text.contains("id: 1"),
        "every event must carry its message id, or Last-Event-ID has nothing to send back: \
         {text:?}"
    );
    let payload = payloads(&text).pop().expect("one parsed event");
    assert_eq!(payload["message"]["content"], "the runner came back");
    assert_eq!(payload["self_posted"], false);
    assert!(
        payload["untrusted_content_notice"]
            .as_str()
            .expect("the notice rides along")
            .contains("DATA"),
        "a pushed message is third-party text exactly as a fetched one is: {payload}"
    );
    assert_eq!(
        payload["message"]["content"].as_str(),
        Some("the runner came back")
    );
    assert!(
        !text.contains("already here"),
        "the history that predates the subscriber must not be delivered as news: {text:?}"
    );
}

#[tokio::test]
async fn last_event_id_replays_only_what_came_after_it() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;

    harness.discord.seed(&channel, "a", "one");
    let second = harness.discord.seed(&channel, "a", "two");
    harness.discord.seed(&channel, "a", "three");
    assert_eq!(tick(&harness, &channel, &mut cursor).await, 3);

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        Some(second.as_str()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let text = read_events(&mut body, 1).await;
    let seen: Vec<String> = payloads(&text)
        .iter()
        .filter_map(|p| p["message"]["content"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        seen,
        vec!["three".to_owned()],
        "resuming must deliver strictly what came AFTER the id the page last saw: {text:?}"
    );
}

#[tokio::test]
async fn a_reconnect_with_no_last_event_id_gets_the_whole_replay_tail() {
    // The control for the test above: without it, an implementation that replayed nothing at all
    // would satisfy "only what came after".
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;
    harness.discord.seed(&channel, "a", "one");
    harness.discord.seed(&channel, "a", "two");
    tick(&harness, &channel, &mut cursor).await;

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 2).await;
    let seen: Vec<String> = payloads(&text)
        .iter()
        .filter_map(|p| p["message"]["content"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(seen, vec!["one".to_owned(), "two".to_owned()]);
}

#[tokio::test]
async fn a_replayed_message_is_labelled_as_replayed_and_a_live_one_is_not() {
    // The burst this exists to stop: a page that attaches with no `Last-Event-ID` — a fresh
    // sign-in, a channel change, the reconnect after an `event: reset` — is handed the whole tail,
    // up to two hundred messages. They belong on screen. They must NOT be announced to a live,
    // billed conversation as "a message was just posted", and the page cannot tell them from a
    // live arrival unless this server says which is which.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;
    harness
        .discord
        .seed(&channel, "a", "said before you got here");
    assert_eq!(tick(&harness, &channel, &mut cursor).await, 1);

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let tail = read_events(&mut body, 1).await;
    let held = payloads(&tail).pop().expect("the tail event");
    assert_eq!(held["message"]["content"], "said before you got here");
    assert_eq!(
        held["replayed"], true,
        "a message out of the replay tail must say so, or the page relays stale channel text into \
         a paid conversation as news: {tail:?}"
    );
    assert_eq!(
        held["from_tail"], true,
        "the page skips a read only for what every read after the attach has seen: {tail:?}"
    );

    harness
        .discord
        .seed(&channel, "a", "and this just happened");
    assert_eq!(tick(&harness, &channel, &mut cursor).await, 1);
    let live = read_events(&mut body, 1).await;
    let arrived = payloads(&live).pop().expect("the live event");
    assert_eq!(arrived["message"]["content"], "and this just happened");
    assert_eq!(
        arrived["replayed"], false,
        "and a message that really did just arrive must NOT be marked replayed, or the feature \
         relays nothing at all: {live:?}"
    );
    assert_eq!(arrived["from_tail"], false, "{live:?}");
}

#[tokio::test]
async fn a_subscriber_that_falls_behind_gets_one_reset_and_the_stream_ends() {
    // The lag path, which had no server-side test at all: the page branches on the event NAME, and
    // the whole argument for `reset` over a short resume is that the stream STOPS so the page has
    // to re-read. Both halves are pinned here — a stream that carried on after the reset would
    // leave a page reading a feed with a hole in it and no way to know.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;

    // Attached and then never read, which is exactly what a stalled browser looks like.
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    let overflow = vibe_talk::live::BROADCAST_CAPACITY + 8;
    for n in 0..overflow {
        harness.discord.seed(&channel, "a", &format!("m{n}"));
    }
    // Two ticks, because one tick is bounded by `MAX_PAGES_PER_TICK`; between them everything
    // seeded is published, and the subscriber has read none of it.
    let mut published = tick(&harness, &channel, &mut cursor).await;
    while published < overflow {
        let more = tick(&harness, &channel, &mut cursor).await;
        assert!(more > 0, "the walk stalled with {published} of {overflow}");
        published += more;
    }

    let text = read_to_end(&mut body).await;
    assert!(
        text.contains("event: reset"),
        "a subscriber this far behind must be told to re-read, by the event name the page branches \
         on: {text:?}"
    );
    assert!(
        !text.contains(&format!("m{}", overflow - 1)),
        "and the reset must be the LAST thing on the stream — carrying on afterwards resumes short \
         over a gap the page cannot see: {text:?}"
    );
    // `read_to_end` returning at all is the other half: the body ENDED rather than parking.
    let after_reset = text
        .split("event: reset")
        .nth(1)
        .expect("the reset is in there");
    assert!(
        !after_reset.contains("event: message"),
        "nothing may follow the reset: {after_reset:?}"
    );
}

#[tokio::test]
async fn the_stream_is_not_cached_and_is_not_buffered_by_a_reverse_proxy() {
    let harness = harness();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "no-store"
    );
    assert_eq!(
        headers
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default(),
        "no",
        "without this an nginx-shaped proxy buffers the whole response and the stream is dead \
         behind the tunnel while working perfectly on localhost"
    );
    assert!(headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .starts_with("text/event-stream"));
}

#[tokio::test]
async fn a_message_this_server_posted_is_marked_so_the_page_does_not_relay_it_back() {
    // The feedback loop, end to end: `ops::reply` posts as the bot, the poller then sees that very
    // message, and relaying it into the live conversation would have the agent answering itself.
    let harness = harness();
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;

    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/channels/{WRITE_CHANNEL}/reply"))
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"text": "landed it"}).to_string(),
        ))
        .expect("request");
    let posted = harness
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("router responds");
    assert_eq!(posted.status(), StatusCode::OK);

    harness.discord.seed(&channel, "someone-else", "nice");
    assert_eq!(tick(&harness, &channel, &mut cursor).await, 2);

    let response = open(
        &harness,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 2).await;
    let flags: Vec<(String, bool)> = payloads(&text)
        .iter()
        .map(|p| {
            (
                p["message"]["content"].as_str().unwrap_or("").to_owned(),
                p["self_posted"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        flags,
        vec![("landed it".to_owned(), true), ("nice".to_owned(), false),],
        "only the message this server posted may be flagged, and it must still be DELIVERED — the \
         channel view shows it; it is the RELAY to the agent the page suppresses: {text:?}"
    );
}

#[tokio::test]
async fn the_hub_is_reachable_from_the_shared_state_so_a_second_reader_sees_the_same_feed() {
    // Two subscribers, one publish. A hub that handed each caller its own channel would pass every
    // other test here and deliver a message to exactly one of two open phones.
    let (state, discord) = vibe_talk::testing::state();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let hub: &Arc<LiveHub> = &state.live;
    let mut first = hub.subscribe(&channel, None);
    let mut second = hub.subscribe(&channel, None);
    let mut cursor = None;
    vibe_talk::live::poll_once(discord.as_ref(), hub.as_ref(), &channel, 50, &mut cursor)
        .await
        .expect("seeds");
    discord.seed(&channel, "a", "to both of you");
    vibe_talk::live::poll_once(discord.as_ref(), hub.as_ref(), &channel, 50, &mut cursor)
        .await
        .expect("polls");
    assert_eq!(
        first.receiver.try_recv().expect("first").message.content,
        "to both of you"
    );
    assert_eq!(
        second.receiver.try_recv().expect("second").message.content,
        "to both of you"
    );
}

// --- the stream of every channel: `GET /api/v1/live/stream` ----------------------------------------
//
// `#337 voice-relay-silent`. A message arrived in a channel the owner watches during a call, and the
// call never heard of it: the page followed only the channel on screen's stream. A page in a call
// reads this one as well, which carries every listed channel.

/// The `id:` of every event in `text`, in order.
fn event_ids(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .map(str::to_owned)
        .collect()
}

/// `(channel, content, replayed)` for every message event in `text`.
fn arrivals(text: &str) -> Vec<(String, String, bool)> {
    payloads(text)
        .iter()
        .map(|p| {
            (
                p["message"]["channel_id"].as_str().unwrap_or("").to_owned(),
                p["message"]["content"].as_str().unwrap_or("").to_owned(),
                p["replayed"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_stream_of_every_channel_carries_each_listed_channel_from_attach_and_none_of_its_past()
{
    let harness = harness();
    let read = ChannelId(READ_CHANNEL.to_owned());
    let write = ChannelId(WRITE_CHANNEL.to_owned());
    let (mut read_cursor, mut write_cursor) = (None, None);
    tick(&harness, &read, &mut read_cursor).await;
    tick(&harness, &write, &mut write_cursor).await;
    harness.discord.seed(&read, "a", "said before the call");
    assert_eq!(tick(&harness, &read, &mut read_cursor).await, 1);

    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    // First, where it starts: an `id` and nothing else.
    let start = read_events(&mut body, 1).await;
    assert_eq!(event_ids(&start).len(), 1, "{start:?}");
    assert!(
        payloads(&start).is_empty(),
        "a fresh attach replayed history: {start:?}"
    );

    harness.discord.seed(&write, "b", "in the other channel");
    assert_eq!(tick(&harness, &write, &mut write_cursor).await, 1);
    harness.discord.seed(&read, "c", "in the first channel");
    assert_eq!(tick(&harness, &read, &mut read_cursor).await, 1);
    let text = read_events(&mut body, 2).await;
    assert_eq!(
        arrivals(&text),
        vec![
            (
                WRITE_CHANNEL.to_owned(),
                "in the other channel".to_owned(),
                false
            ),
            (
                READ_CHANNEL.to_owned(),
                "in the first channel".to_owned(),
                false
            ),
        ],
        "{text:?}"
    );
    assert!(!text.contains("said before the call"), "{text:?}");
    let payload = payloads(&text).pop().expect("an event");
    assert!(
        payload["untrusted_content_notice"]
            .as_str()
            .is_some_and(|notice| notice.contains("DATA")),
        "the payload is a channel stream's, notice and all: {payload}"
    );
    // Each event's id is the stream's own cursor, not the channel's message id, and every one is
    // distinct, so one `Last-Event-ID` can say how far a page got in all of them.
    let ids = event_ids(&text);
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(
        ids.iter().all(|id| id.contains('.')),
        "ids are cursors: {ids:?}"
    );
}

#[tokio::test]
async fn a_channel_stream_carries_only_its_own_channel_which_is_why_the_stream_of_every_channel_exists(
) {
    // The negative control for the test above: the stream a page in a call used to follow alone
    // never carries a message from another channel.
    let harness = harness();
    let read = ChannelId(READ_CHANNEL.to_owned());
    let write = ChannelId(WRITE_CHANNEL.to_owned());
    let (mut read_cursor, mut write_cursor) = (None, None);
    tick(&harness, &read, &mut read_cursor).await;
    tick(&harness, &write, &mut write_cursor).await;
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    harness.discord.seed(&write, "b", "in the other channel");
    tick(&harness, &write, &mut write_cursor).await;
    harness.discord.seed(&read, "c", "in this channel");
    tick(&harness, &read, &mut read_cursor).await;
    let text = read_events(&mut body, 1).await;
    assert_eq!(
        arrivals(&text),
        vec![(READ_CHANNEL.to_owned(), "in this channel".to_owned(), false)],
        "{text:?}"
    );
}

#[tokio::test]
async fn the_stream_of_every_channel_resumes_from_its_cursor_with_exactly_what_was_missed() {
    let harness = harness();
    let read = ChannelId(READ_CHANNEL.to_owned());
    let write = ChannelId(WRITE_CHANNEL.to_owned());
    let (mut read_cursor, mut write_cursor) = (None, None);
    tick(&harness, &read, &mut read_cursor).await;
    tick(&harness, &write, &mut write_cursor).await;

    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    let start = read_events(&mut body, 1).await;
    let cursor = event_ids(&start).pop().expect("the starting cursor");
    drop(body);

    // While the page was away: one message in each channel.
    harness
        .discord
        .seed(&write, "b", "missed in the other channel");
    tick(&harness, &write, &mut write_cursor).await;
    harness
        .discord
        .seed(&read, "c", "missed in the first channel");
    tick(&harness, &read, &mut read_cursor).await;

    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some(&cursor),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let text = read_events(&mut body, 2).await;
    assert_eq!(
        arrivals(&text),
        vec![
            (
                WRITE_CHANNEL.to_owned(),
                "missed in the other channel".to_owned(),
                true
            ),
            (
                READ_CHANNEL.to_owned(),
                "missed in the first channel".to_owned(),
                true
            ),
        ],
        "a resumed attach replays exactly what followed its cursor, marked as replayed: {text:?}"
    );
    assert!(
        payloads(&text).iter().all(|p| p["from_tail"] == true),
        "{text:?}"
    );
    // Resumed from the newest cursor there is nothing to replay: the next event is the next arrival.
    let newest = event_ids(&text).pop().expect("a cursor");
    drop(body);
    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some(&newest),
    )
    .await;
    let mut body = response.into_body();
    harness.discord.seed(&read, "d", "after the second attach");
    tick(&harness, &read, &mut read_cursor).await;
    let text = read_events(&mut body, 1).await;
    let messages = arrivals(&text);
    assert_eq!(
        messages.last(),
        Some(&(
            READ_CHANNEL.to_owned(),
            "after the second attach".to_owned(),
            false
        )),
        "{text:?}"
    );
    assert!(
        !text.contains("missed in"),
        "what was already delivered came again: {text:?}"
    );
}

#[tokio::test]
async fn a_cursor_the_stream_of_every_channel_cannot_resume_from_gets_one_reset_and_the_stream_ends(
) {
    let harness = harness();
    let read = ChannelId(READ_CHANNEL.to_owned());
    let mut read_cursor = None;
    tick(&harness, &read, &mut read_cursor).await;

    // Another process's cursor: a server restarted under the page.
    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some("0.0"),
    )
    .await;
    let text = read_to_end(&mut response.into_body()).await;
    assert!(text.contains("event: reset"), "{text:?}");

    // One of this process's, whose successors have fallen out of the tail.
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    let cursor = event_ids(&read_events(&mut body, 1).await)
        .pop()
        .expect("the starting cursor");
    drop(body);
    let overflow = vibe_talk::live::ALL_TAIL + 2;
    for n in 0..overflow {
        harness.discord.seed(&read, "a", &format!("m{n}"));
    }
    let mut published = 0;
    while published < overflow {
        let more = tick(&harness, &read, &mut read_cursor).await;
        assert!(more > 0, "the walk stalled with {published} of {overflow}");
        published += more;
    }
    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some(&cursor),
    )
    .await;
    let text = read_to_end(&mut response.into_body()).await;
    assert!(
        text.contains("event: reset"),
        "a gap the tail no longer covers must be said, not replayed short: {text:?}"
    );
    assert!(
        !text.contains("event: message"),
        "nothing may come with the reset: {text:?}"
    );
}

#[tokio::test]
async fn a_channel_off_the_list_is_not_carried_by_the_stream_of_every_channel() {
    let harness = harness();
    let read = ChannelId(READ_CHANNEL.to_owned());
    let write = ChannelId(WRITE_CHANNEL.to_owned());
    let (mut read_cursor, mut write_cursor) = (None, None);
    tick(&harness, &read, &mut read_cursor).await;
    tick(&harness, &write, &mut write_cursor).await;
    let removed = harness
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/channels/{WRITE_CHANNEL}"))
                .header("authorization", format!("Bearer {WRITE_TOKEN}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("router responds");
    assert!(
        removed.status().is_success(),
        "taking the channel off the list: {}",
        removed.status()
    );

    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    read_events(&mut body, 1).await;
    harness
        .discord
        .seed(&write, "b", "in the channel off the list");
    tick(&harness, &write, &mut write_cursor).await;
    harness.discord.seed(&read, "c", "in the listed channel");
    tick(&harness, &read, &mut read_cursor).await;
    // Two events: a bare cursor for the channel off the list, then the listed channel's message.
    let text = read_events(&mut body, 2).await;
    assert_eq!(
        arrivals(&text),
        vec![(
            READ_CHANNEL.to_owned(),
            "in the listed channel".to_owned(),
            false
        )],
        "{text:?}"
    );
    assert_eq!(event_ids(&text).len(), 2, "{text:?}");
}

#[tokio::test]
async fn the_stream_of_every_channel_needs_a_token_and_marks_what_this_server_posted() {
    let harness = harness();
    let response = open(&harness, "/api/v1/live/stream", None, None).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let write = ChannelId(WRITE_CHANNEL.to_owned());
    let mut cursor = None;
    tick(&harness, &write, &mut cursor).await;
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        response
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let mut body = response.into_body();
    read_events(&mut body, 1).await;
    let posted = harness
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/channels/{WRITE_CHANNEL}/reply"))
                .header("authorization", format!("Bearer {WRITE_TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"text": "landed it"}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("router responds");
    assert_eq!(posted.status(), StatusCode::OK);
    tick(&harness, &write, &mut cursor).await;
    let text = read_events(&mut body, 1).await;
    let payload = payloads(&text).pop().expect("the posted message");
    assert_eq!(payload["message"]["content"], "landed it");
    assert_eq!(
        payload["self_posted"], true,
        "the page must not relay the agent's own post back to it: {text:?}"
    );
}

// --- `#378 live-reactions` -----------------------------------------------------------------

fn thumbs(count: u32) -> Vec<vibe_talk::model::Reaction> {
    vec![vibe_talk::model::Reaction {
        emoji: "👍".to_owned(),
        custom: false,
        custom_id: None,
        count,
        owner_reacted: false,
    }]
}

/// A reaction added in the native app to a message already read reaches an attached page as a
/// `message_update` on the next poll tick of the watched channel — the owner's thumbs-up case.
/// The elapsed time from the native change to the frame is the latency this task reports: with
/// fakes it is one tick's read, so in production it is bounded by the poll interval (or by the
/// hint wake-up where a bridge sends one).
#[tokio::test]
async fn a_reaction_added_after_the_read_arrives_as_an_update() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    // No reactions at all when seeded: the owner's case is the FIRST reaction on a message.
    // The other message keeps a set throughout, so the refresh read always proves it reports
    // reactions — the gate under which an absent field may read as a removal below.
    let reporter = harness.discord.seed(&channel, "codex-eng", "looking");
    harness.discord.set_reactions(&reporter, Some(thumbs(1)));
    let id = harness.discord.seed(&channel, "codex-eng", "ship it");
    let mut cursor = None;
    assert_eq!(
        tick(&harness, &channel, &mut cursor).await,
        0,
        "seed publishes nothing"
    );

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    let changed_at = std::time::Instant::now();
    harness.discord.set_reactions(&id, Some(thumbs(1)));
    tick(&harness, &channel, &mut cursor).await;

    let text = read_events(&mut body, 1).await;
    let latency = changed_at.elapsed();
    assert!(
        text.contains("event: message_update"),
        "a reaction-only change must ride the stream as an update: {text:?}"
    );
    let payload = payloads(&text).pop().expect("one parsed event");
    assert_eq!(
        payload["message"]["reactions"][0]["emoji"], "👍",
        "{payload}"
    );
    assert_eq!(payload["message"]["reactions"][0]["count"], 1, "{payload}");
    assert!(
        latency < Duration::from_secs(5),
        "native reaction to stream frame took {latency:?} with fakes (one tick expected)"
    );
    eprintln!("live-reactions latency (fake, one tick): {latency:?}");

    // Removing the last reaction is an update too, with an empty list — not silence. On the
    // wire the field disappears entirely, which a read of a provider that reported a set before
    // reads as "none left".
    harness.discord.set_reactions(&id, None);
    tick(&harness, &channel, &mut cursor).await;
    let text = read_events(&mut body, 1).await;
    assert!(text.contains("event: message_update"), "{text:?}");
    let payload = payloads(&text).pop().expect("one parsed event");
    assert_eq!(
        payload["message"]["reactions"],
        serde_json::json!([]),
        "{payload}"
    );
}

/// A reaction pushed by an adapter as an update reaches the stream and the held window, so a
/// page that re-reads after the update is never served the older reaction set.
#[tokio::test]
async fn a_pushed_reaction_update_reaches_the_stream() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let id = harness.discord.seed(&channel, "codex-eng", "ship it");
    harness.discord.set_reactions(&id, Some(Vec::new()));
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;

    let mut subscription = harness.live.subscribe(&channel, None);
    let mut message = harness.discord.message(&id).expect("seeded");
    message.reactions = Some(thumbs(2));
    assert!(harness.live.publish_ingested(
        "reaction-1".to_owned(),
        vibe_talk::live::LiveKind::Update,
        false,
        &channel,
        message,
    ));
    let live = tokio::time::timeout(Duration::from_secs(5), subscription.receiver.recv())
        .await
        .expect("the update arrives")
        .expect("the channel is open");
    assert_eq!(live.kind, vibe_talk::live::LiveKind::Update);
    assert_eq!(live.message.reactions, Some(thumbs(2)));
}

/// The refresh window is never smaller than the page a reader has open: a reaction on a message
/// forty rows back — on screen, past any smaller window — still arrives.
#[tokio::test]
async fn a_reaction_deep_in_the_open_page_arrives() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let target = harness
        .discord
        .seed(&channel, "codex-eng", "deep in the page");
    for i in 0..44 {
        harness
            .discord
            .seed(&channel, "codex-eng", &format!("filler {i}"));
    }
    let mut cursor = None;
    tick(&harness, &channel, &mut cursor).await;
    let mut subscription = harness.live.subscribe(&channel, None);
    harness.discord.set_reactions(&target, Some(thumbs(3)));
    tick(&harness, &channel, &mut cursor).await;
    let live = tokio::time::timeout(Duration::from_secs(5), subscription.receiver.recv())
        .await
        .expect("the update arrives")
        .expect("the channel is open");
    assert_eq!(live.kind, vibe_talk::live::LiveKind::Update);
    assert_eq!(live.message.id, target);
    assert_eq!(live.message.reactions, Some(thumbs(3)));
}

/// `#2722` attach standing: a stream attaching after the standing changed
/// carries it as its first summaries frame, and one reattaching after a
/// recovery published while it was away hears `ok` first (`#2723` d4 M1/M2).
#[tokio::test]
async fn a_stream_attaching_after_a_change_carries_the_standing_first() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use vibe_talk::summarize::meta_gateway::MetaGatewaySummarizer;
    use vibe_talk::summarize::{Summarizer as _, SummaryRequest};

    let ok = Arc::new(AtomicBool::new(false));
    let stub_ok = Arc::clone(&ok);
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            let ok = Arc::clone(&stub_ok);
            async move {
                if ok.load(Ordering::SeqCst) {
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({
                            "id": "chatcmpl-fixture", "object": "chat.completion",
                            "model": "fixture-model",
                            "choices": [{"index": 0, "finish_reason": "stop",
                                "message": {"role": "assistant", "content": "A short fixture summary.", "refusal": serde_json::Value::Null}}],
                            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                        })),
                    )
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        axum::Json(serde_json::json!({
                            "error": {"message": "Forbidden: blocked by AI Gateway agentic identity enforcement (rule: fixture)", "type": "forbidden"}
                        })),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    let stub = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let summarizer = Arc::new(MetaGatewaySummarizer::new(vibe_talk::config::LlmConfig {
        backend: vibe_talk::config::LlmBackend::MetaGateway,
        dialect: vibe_talk::config::LlmDialect::Anthropic,
        base_url: format!("http://{addr}/v1"),
        model: "fixture-model".to_owned(),
        models: vibe_talk::config::KindModels::default(),
        reasoning_effort: vibe_talk::config::ReasoningEffort::Low,
        project: None,
        region: None,
        api_key_file: None,
        bearer_token_file: None,
        bearer_token_command: None,
        client_identity_file: None,
        ca_bundle_file: None,
        extra_headers: std::collections::BTreeMap::new(),
        max_tokens: vibe_talk::config::DEFAULT_META_GATEWAY_MAX_TOKENS,
        timeout_secs: 10,
        claude_program: "claude".to_owned(),
        codex_program: "codex".to_owned(),
        muse_program: "muse".to_owned(),
        socket_path: None,
        backends: Vec::new(),
        pool_size: 1,
        recycle_turns: 1,
        recycle_tokens: 1,
        effort: None,
        requests_per_minute: 60,
        burst: 10,
        fallback_cooldown_seconds: 300,
    }));
    let (state, discord, _store) = vibe_talk::testing::state_with_backend(
        &vibe_talk::testing::config_toml(),
        Arc::clone(&summarizer) as Arc<dyn vibe_talk::summarize::Summarizer>,
    );
    let harness = Harness {
        router: router(state.clone()),
        discord,
        live: Arc::clone(&state.live),
        state,
    };
    let message = vibe_talk::model::Message {
        system: None,
        edited_timestamp: None,
        thread: None,
        id: vibe_talk::model::MessageId("1".to_owned()),
        channel_id: ChannelId(READ_CHANNEL.to_owned()),
        author: "fixture".to_owned(),
        author_id: vibe_talk::model::UserId("2".to_owned()),
        author_is_bot: false,
        content: "a wall of text to summarise".to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        timestamp: "2026-01-01T00:00:00Z".to_owned(),
        spoken_time: "midnight".to_owned(),
        reply_to: None,
        reactions: None,
        heading: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    };

    // Degraded before any stream attaches.
    assert!(summarizer
        .summarize(&SummaryRequest::new(&message, &[], 160))
        .await
        .is_err());
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first = read_events_raw(&mut body, 1).await;
    assert!(
        first.contains("event: summaries_health") && first.contains("\"overall\":\"degraded\""),
        "the first frame was not the degraded standing: {first:?}"
    );
    drop(body);

    // Recovery while detached; the reattach hears `ok` first.
    ok.store(true, Ordering::SeqCst);
    assert!(summarizer
        .summarize(&SummaryRequest::new(&message, &[], 160))
        .await
        .is_ok());
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let first = read_events_raw(&mut body, 1).await;
    assert!(
        first.contains("event: summaries_health") && first.contains("\"overall\":\"ok\""),
        "the reattach did not hear the recovery first: {first:?}"
    );
    drop(body);

    // The all-channels stream: cursor id frame first, then the standing.
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let frames = read_events_raw(&mut body, 2).await;
    let cursor_at = frames.find("id:").expect("cursor frame");
    let standing_at = frames
        .find("event: summaries_health")
        .expect("standing frame");
    assert!(
        cursor_at < standing_at,
        "cursor must precede the standing: {frames:?}"
    );
    assert!(frames.contains("\"overall\":\"ok\""), "{frames:?}");
    stub.abort();
}

/// `#2723` d4 M1: a stream attaching to a fresh, healthy server carries the
/// `ok` standing as its first summaries frame. Under the conditional attach
/// (send only when degraded or after a prior publish) this assert fails:
/// a fresh harness has neither, so the first frame would be a replay
/// message or nothing — which is exactly the restart case M1 names.
#[tokio::test]
async fn a_fresh_stream_carries_the_ok_standing_first() {
    // A naming summariser, since an unconfigured one now says so loudly and
    // its standing is honestly not ok.
    let (state, discord, _store) = vibe_talk::testing::state_with_backend(
        &vibe_talk::testing::config_toml(),
        Arc::new(vibe_talk::summarize::fake::FakeSummarizer::naming_threads()),
    );
    let harness = Harness {
        router: router(state.clone()),
        discord,
        live: Arc::clone(&state.live),
        state,
    };
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first = read_events_raw(&mut body, 1).await;
    assert!(
        first.contains("event: summaries_health") && first.contains("\"overall\":\"ok\""),
        "the first frame on a fresh stream was not the ok standing: {first:?}"
    );
    drop(body);

    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let frames = read_events_raw(&mut body, 2).await;
    let cursor_at = frames.find("id:").expect("cursor frame");
    let standing_at = frames
        .find("event: summaries_health")
        .expect("standing frame");
    assert!(
        cursor_at < standing_at,
        "cursor must precede the standing: {frames:?}"
    );
    assert!(frames.contains("\"overall\":\"ok\""), "{frames:?}");
}

// --- system messages on the streams: `#3453 vibe-talk-system-messages` -----------------------------

/// `message` as a reply in the weekly system thread.
fn weekly_reply(mut message: vibe_talk::model::Message) -> vibe_talk::model::Message {
    message.thread = Some(vibe_talk::threads::MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: "weekly".to_owned(),
        root_message_id: None,
        is_root: false,
        broadcast: false,
        reply_count: Some(1),
        reply_count_exact: true,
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
    });
    message
}

async fn record_weekly(harness: &Harness, channel: &ChannelId) {
    harness
        .state
        .store
        .record_system_thread(
            channel,
            &vibe_talk::store::SystemThreadRecord {
                thread_id: "weekly".to_owned(),
                system: vibe_talk::system_threads::SystemThread {
                    kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: vibe_talk::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: Some("2026-12-21".to_owned()),
                root_message_id: None,
            },
        )
        .await
        .expect("the store records the weekly thread");
}

#[tokio::test]
async fn a_stream_hides_system_traffic_until_the_subscriber_asks_for_it() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    record_weekly(&harness, &channel).await;
    let answer = harness.discord.seed(&channel, "agent", "a definition");
    let ordinary = harness.discord.seed(&channel, "ada", "ordinary work");

    // The channel stream first, live: the answer is skipped with no id of
    // its own, so the first event is the ordinary message behind it.
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    harness.live.publish_reply(
        &channel,
        weekly_reply(harness.discord.message(&answer).expect("held")),
    );
    harness
        .live
        .publish(&channel, harness.discord.message(&ordinary).expect("held"));
    let text = read_events(&mut body, 1).await;
    assert!(text.contains("ordinary work"), "{text:?}");
    assert!(
        !text.contains("a definition"),
        "system traffic leaked: {text:?}"
    );
    drop(body);

    // Reconnecting with the flag replays the tail whole, marked. Toggling
    // means reconnecting, and this is the reconnect: the hub kept the
    // answer precisely so there would be something to show.
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 2).await;
    let shown = payloads(&text);
    assert_eq!(shown[0]["message"]["content"], "a definition", "{text:?}");
    assert!(
        shown[0]["message"]["thread"]["system"].is_object(),
        "a shown envelope arrived unmarked: {text:?}"
    );
    assert_eq!(shown[1]["message"]["content"], "ordinary work", "{text:?}");
    drop(body);

    // `false` hides it, as an absent flag does.
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=false"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 1).await;
    assert!(!text.contains("a definition"), "{text:?}");
}

#[tokio::test]
async fn the_stream_of_every_channel_answers_a_suppressed_envelope_with_a_bare_cursor() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    record_weekly(&harness, &channel).await;
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    let _start = read_events(&mut body, 1).await;

    let answer = harness.discord.seed(&channel, "agent", "a definition");
    harness.live.publish_reply(
        &channel,
        weekly_reply(harness.discord.message(&answer).expect("held")),
    );
    let ordinary = harness.discord.seed(&channel, "ada", "ordinary work");
    harness
        .live
        .publish(&channel, harness.discord.message(&ordinary).expect("held"));
    // Two events: the cursor that covers the envelope, and the message.
    let text = read_events(&mut body, 2).await;
    assert_eq!(event_ids(&text).len(), 2, "{text:?}");
    assert_eq!(payloads(&text).len(), 1, "{text:?}");
    assert!(
        text.contains("ordinary work") && !text.contains("a definition"),
        "{text:?}"
    );
}

#[tokio::test]
async fn a_threads_event_reaches_a_subscriber_with_its_own_flag_applied() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let summary = |id: &str, system: bool| vibe_talk::threads::ThreadSummary {
        class: None,
        // No stamp: the fixed title classes the weekly summary at egress,
        // since nothing in this slice records an own record for it.
        system: None,
        id: id.to_owned(),
        root: None,
        title: if system {
            vibe_talk::system_threads::glossary_definition_title("2026-12-21")
        } else {
            id.to_owned()
        },
        reply_count: Some(1),
        reply_count_exact: true,
        updated_at: "2026-12-21T12:00:00Z".to_owned(),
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
    };
    let event = vibe_talk::contract::LiveThreadsEvent {
        channel_id: channel.clone(),
        threads: vec![summary("ordinary", false), summary("weekly", true)],
        next_before: Some("back".to_owned()),
        has_more: true,
        observed_ms: 7,
    };

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut hidden = response.into_body();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut shown = response.into_body();
    harness.live.publish_threads(event);

    let text = read_events(&mut hidden, 1).await;
    assert!(
        text.contains("ordinary") && !text.contains("weekly"),
        "{text:?}"
    );
    assert!(
        text.contains("back"),
        "the way back went with the summary: {text:?}"
    );
    let text = read_events(&mut shown, 1).await;
    assert!(text.contains("weekly"), "{text:?}");
}

#[tokio::test]
async fn a_labels_event_for_a_hidden_system_reply_reaches_only_the_subscriber_who_asked() {
    // `#3470`. The event carries no class on purpose, so egress has to
    // look its bare id up itself — here through the hub's known copy,
    // since the reply was published a moment ago and no cache holds it.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    record_weekly(&harness, &channel).await;
    let answer = harness
        .discord
        .seed(&channel, "agent", "a definition #glossary");
    let ordinary = harness.discord.seed(&channel, "ada", "ordinary work #kvm");
    harness.live.publish_reply(
        &channel,
        weekly_reply(harness.discord.message(&answer).expect("held")),
    );
    harness
        .live
        .publish(&channel, harness.discord.message(&ordinary).expect("held"));
    let labels =
        |id: vibe_talk::model::MessageId, name: &str| vibe_talk::contract::LiveLabelsEvent {
            channel_id: channel.clone(),
            message_id: id,
            labels: vec![name.to_owned()],
            plain_labels: Vec::new(),
            manual_labels: vec![name.to_owned()],
            derived: true,
            revision: 1,
        };

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut hidden = response.into_body();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut shown = response.into_body();
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut all_hidden = response.into_body();
    let response = open(
        &harness,
        "/api/v1/live/stream?include_system=true",
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut all_shown = response.into_body();
    // Drain the replays and the all-stream cursors, so what follows is
    // labels alone.
    let _ = read_events(&mut hidden, 1).await;
    let _ = read_events(&mut shown, 2).await;
    let _ = read_events(&mut all_hidden, 1).await;
    let _ = read_events(&mut all_shown, 1).await;

    harness
        .live
        .publish_labels(labels(answer.clone(), "glossary"));
    harness.live.publish_labels(labels(ordinary, "kvm"));
    // The ordinary sentinel behind it rules out lateness: a hidden
    // stream's first labels frame is the ordinary one.
    for body in [&mut hidden, &mut all_hidden] {
        let text = read_events(body, 1).await;
        assert!(text.contains("kvm"), "{text:?}");
        assert!(
            !text.contains("glossary"),
            "a hidden subscriber got the envelope's labels: {text:?}"
        );
    }
    for body in [&mut shown, &mut all_shown] {
        let text = read_events(body, 2).await;
        assert!(
            text.contains("glossary") && text.contains("kvm"),
            "{text:?}"
        );
    }
}

// --- the cold review's live findings: `#3470` --------------------------------------------------
//
// Nothing below pre-records an own record, since nothing in this slice
// writes one. A thread classes from its fixed title, from a Discord root
// a provider brought without a thread record, or from a name only a
// summary carries, and the message cache is off throughout unless a test
// says otherwise: a cold cache is the world the server actually starts in.

fn harness_from(state: AppState, discord: Arc<FakeDiscord>) -> Harness {
    let live = Arc::clone(&state.live);
    Harness {
        router: router(state.clone()),
        discord,
        live,
        state,
    }
}

/// A server that knows the owner, with no store to remember a decision in
/// and no message cache: every classification below stands in memory or
/// it doesn't stand at all.
fn owner_harness_without_a_store() -> Harness {
    let text = vibe_talk::testing::config_toml() + "\n[owner]\nuser_ids = [\"U0OWNER\"]\n";
    let (mut state, discord, _store) = vibe_talk::testing::state_with_store_from_toml(&text);
    state.store = Arc::new(vibe_talk::store::disabled::DisabledStore);
    harness_from(state, discord)
}

fn in_thread(
    mut message: vibe_talk::model::Message,
    thread: &str,
    root: Option<&vibe_talk::model::MessageId>,
    is_root: bool,
) -> vibe_talk::model::Message {
    message.thread = Some(vibe_talk::threads::MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: thread.to_owned(),
        root_message_id: root.cloned(),
        is_root,
        broadcast: false,
        reply_count: Some(1),
        reply_count_exact: true,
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
    });
    message
}

fn seeded(harness: &Harness, channel: &ChannelId, content: &str) -> vibe_talk::model::Message {
    let id = harness.discord.seed(channel, "ada", content);
    harness.discord.message(&id).expect("seeded")
}

/// The weekly root, an answer and the owner's reply, by title alone.
fn weekly_exchange(harness: &Harness, channel: &ChannelId) -> Vec<vibe_talk::model::Message> {
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let root = seeded(harness, channel, &title);
    let root_id = root.id.clone();
    vec![
        in_thread(root, "weekly", Some(&root_id), true),
        in_thread(
            seeded(harness, channel, "the definition answer"),
            "weekly",
            Some(&root_id),
            false,
        ),
        {
            let mut owner = seeded(harness, channel, "owner thanks for that");
            owner.author_id = vibe_talk::model::UserId("U0OWNER".to_owned());
            in_thread(owner, "weekly", Some(&root_id), false)
        },
    ]
}

#[tokio::test]
async fn a_reset_during_replay_ends_both_streams() {
    // The shipped test asserted `stream_egress` returns `Reset`, which is
    // the half that worked. Driven through the router, both streams used
    // to send the reset and then carry on replaying behind the frame that
    // failed, with that frame skipped for good.
    let (state, discord, store) = vibe_talk::testing::state_with_store();
    let harness = harness_from(state, discord);
    let channel = ChannelId(READ_CHANNEL.to_owned());
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "first ordinary"));
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "second ordinary"));

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    store.fail_next("transient");
    let text = read_to_end(&mut body).await;
    assert!(text.contains("event: reset"), "{text:?}");
    assert!(
        !text.contains("ordinary"),
        "the channel stream replayed after its reset: {text:?}"
    );

    // The all-channel stream, resumed from a cursor taken before two more
    // messages landed, so its replay holds exactly those two.
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    let cursor = event_ids(&read_events(&mut body, 1).await)[0].clone();
    drop(body);
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "third ordinary"));
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "fourth ordinary"));
    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some(&cursor),
    )
    .await;
    let mut body = response.into_body();
    store.fail_next("transient");
    let text = read_to_end(&mut body).await;
    assert!(text.contains("event: reset"), "{text:?}");
    assert!(
        !text.contains("ordinary"),
        "the all-channel stream replayed after its reset: {text:?}"
    );
}

#[tokio::test]
async fn a_reconnect_gets_a_whole_exchange_the_tail_itself_surfaces() {
    // No store and a cold cache, so the surfacing can't come from a row or
    // from held replies: the tail is all there is. Frame by frame the root
    // and the answer were suppressed before the owner's reply surfaced
    // them, and the cursor then stood on that reply for good.
    let harness = owner_harness_without_a_store();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let response = open(&harness, "/api/v1/live/stream", Some(READ_TOKEN), None).await;
    let mut body = response.into_body();
    let cursor = event_ids(&read_events(&mut body, 1).await)[0].clone();
    drop(body);

    for (at, message) in weekly_exchange(&harness, &channel).into_iter().enumerate() {
        if at == 0 {
            harness.live.publish(&channel, message);
        } else {
            harness.live.publish_reply(&channel, message);
        }
    }

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 3).await;
    let contents: Vec<_> = payloads(&text)
        .iter()
        .map(|payload| {
            payload["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(contents.len(), 3, "{text:?}");
    assert!(contents[0].contains("glossary definitions"), "{text:?}");
    assert_eq!(contents[1], "the definition answer", "{text:?}");
    assert_eq!(contents[2], "owner thanks for that", "{text:?}");
    assert!(
        payloads(&text)
            .iter()
            .all(|payload| payload["message"]["thread"]["system"].is_null()),
        "a surfaced thread is ordinary, stamp included: {text:?}"
    );
    drop(body);

    // Resumed on the all-channel stream, where a bare cursor would have
    // moved the resume point past the root and the answer: three
    // messages, and no cursor standing in for any of them.
    let response = open(
        &harness,
        "/api/v1/live/stream",
        Some(READ_TOKEN),
        Some(&cursor),
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 3).await;
    assert_eq!(payloads(&text).len(), 3, "{text:?}");
    assert!(text.contains("the definition answer"), "{text:?}");
}

#[tokio::test]
async fn a_live_surfacing_resets_a_connection_that_suppressed_the_rows_before_it() {
    // Live, no later frame can put a suppressed root back in front of the
    // owner's reply, so the connection ends with a reset and the page
    // re-reads. The fresh attach below is that re-read's stream: the
    // exchange whole, in order.
    let harness = owner_harness_without_a_store();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let exchange = weekly_exchange(&harness, &channel);
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    harness.live.publish(&channel, exchange[0].clone());
    harness.live.publish_reply(&channel, exchange[1].clone());
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "ordinary sentinel"));
    // The sentinel behind them proves the two were suppressed rather than
    // merely late.
    let text = read_events(&mut body, 1).await;
    assert!(text.contains("ordinary sentinel"), "{text:?}");
    assert!(!text.contains("definition answer"), "{text:?}");

    harness.live.publish_reply(&channel, exchange[2].clone());
    let text = read_to_end(&mut body).await;
    assert!(text.contains("event: reset"), "{text:?}");
    assert!(
        !text.contains("owner thanks"),
        "the owner's reply went out without its exchange: {text:?}"
    );

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 4).await;
    assert_eq!(payloads(&text).len(), 4, "{text:?}");
    assert!(text.contains("the definition answer"), "{text:?}");
    assert!(text.contains("owner thanks for that"), "{text:?}");
}

#[tokio::test]
async fn a_threadless_title_root_and_its_reply_stay_hidden_with_a_cold_cache() {
    // An unanswered Discord root a provider hasn't given a thread to, then
    // a reply naming it. Nothing is recorded and the cache holds nothing,
    // so the reply joins its thread only because the tail is classed
    // together.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let root = seeded(&harness, &channel, &title);
    assert!(root.thread.is_none(), "the fixture lost its shape");
    let root_id = root.id.clone();
    harness.live.publish(&channel, root);
    harness.live.publish_reply(
        &channel,
        in_thread(
            seeded(&harness, &channel, "the threadless answer"),
            "weekly",
            Some(&root_id),
            false,
        ),
    );
    harness
        .live
        .publish(&channel, seeded(&harness, &channel, "ordinary sentinel"));

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 1).await;
    assert!(text.contains("ordinary sentinel"), "{text:?}");
    assert!(
        !text.contains("threadless answer") && !text.contains(&title),
        "a reply whose root arrived threadless leaked: {text:?}"
    );
    drop(body);

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 3).await;
    let shown = payloads(&text);
    assert_eq!(shown.len(), 3, "{text:?}");
    assert!(
        shown[1]["message"]["thread"]["system"].is_object(),
        "a shown answer arrived unmarked: {text:?}"
    );
}

/// A provider that reads replies apart, holding one seed and then one page:
/// the poller's own shape, with a trace class on a reply as Slack's
/// metadata gives it.
struct ApartProvider {
    seed: Vec<vibe_talk::model::Message>,
    messages: Vec<vibe_talk::model::Message>,
    replies: Vec<vibe_talk::model::Message>,
}

#[async_trait::async_trait]
impl vibe_talk::chat::ChatClient for ApartProvider {
    async fn identity(&self) -> Result<vibe_talk::chat::ChatIdentity, vibe_talk::chat::ChatError> {
        Err(vibe_talk::chat::ChatError::Refused("stub".to_owned()))
    }
    async fn fetch_page(
        &self,
        _channel: &ChannelId,
        _limit: u16,
        _before: Option<&vibe_talk::model::MessageId>,
        _after: Option<&vibe_talk::model::MessageId>,
    ) -> Result<Vec<vibe_talk::model::Message>, vibe_talk::chat::ChatError> {
        Ok(Vec::new())
    }
    async fn fetch_recent(
        &self,
        _channel: &ChannelId,
        _limit: u16,
    ) -> Result<Vec<vibe_talk::model::Message>, vibe_talk::chat::ChatError> {
        Ok(self.seed.clone())
    }
    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply_to: Option<&vibe_talk::model::MessageId>,
    ) -> Result<vibe_talk::model::Message, vibe_talk::chat::ChatError> {
        Err(vibe_talk::chat::ChatError::Refused("stub".to_owned()))
    }
    fn polls_thread_replies(&self, _channel: &ChannelId) -> bool {
        true
    }
    async fn fetch_live(
        &self,
        _channel: &ChannelId,
        _limit: u16,
        after: Option<&vibe_talk::model::MessageId>,
    ) -> Result<vibe_talk::chat::LiveRead, vibe_talk::chat::ChatError> {
        Ok(match after {
            None => vibe_talk::chat::LiveRead {
                messages: self.seed.clone(),
                ..vibe_talk::chat::LiveRead::default()
            },
            Some(_) => vibe_talk::chat::LiveRead {
                messages: self.messages.clone(),
                replies: self.replies.clone(),
                ..vibe_talk::chat::LiveRead::default()
            },
        })
    }
}

#[tokio::test]
async fn the_poller_keeps_a_trace_classed_reply_in_the_weekly_thread() {
    // Through the real tick, not through `publish_reply`: Slack carries a
    // trace class in a reply's metadata, and the poller published it with
    // that class and no stamp, so the funnel dropped it before the cache
    // offer and both tails. The root stands in the same page and the cache
    // is cold, so nothing but the batch can join them.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let seed = seeded(&harness, &channel, "already here");
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let root = seeded(&harness, &channel, &title);
    let root_id = root.id.clone();
    let mut answer = in_thread(
        seeded(&harness, &channel, "the trace-classed answer"),
        "weekly",
        Some(&root_id),
        false,
    );
    answer.thread.as_mut().expect("a thread").class = Some(vibe_talk::transcripts::ThreadClass {
        agent: "liaison".to_owned(),
        team: None,
        day: "2026-12-21".to_owned(),
        source: vibe_talk::transcripts::ClassSource::Metadata,
    });
    let provider = ApartProvider {
        seed: vec![seed],
        messages: vec![
            in_thread(root, "weekly", Some(&root_id), true),
            seeded(&harness, &channel, "ordinary work"),
        ],
        replies: vec![answer],
    };
    let mut cursor = None;
    vibe_talk::live::poll_once_for_state(&harness.state, &provider, &channel, 50, &mut cursor)
        .await
        .expect("the seed reads");
    let tick =
        vibe_talk::live::poll_once_for_state(&harness.state, &provider, &channel, 50, &mut cursor)
            .await
            .expect("the walk reads");
    assert_eq!(tick.published, 3, "the funnel dropped part of the page");

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 1).await;
    assert!(text.contains("ordinary work"), "{text:?}");
    assert!(!text.contains("trace-classed"), "{text:?}");
    drop(body);

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut body = response.into_body();
    let text = read_events(&mut body, 3).await;
    let shown = payloads(&text);
    assert_eq!(shown.len(), 3, "{text:?}");
    assert_eq!(
        shown[1]["message"]["content"], "the trace-classed answer",
        "{text:?}"
    );
    assert!(
        shown[1]["message"]["thread"]["system"].is_object()
            && shown[1]["message"]["thread"]["class"].is_null(),
        "the system row didn't veto the trace class: {text:?}"
    );
}

#[tokio::test]
async fn labels_nobody_can_place_and_an_older_walk_in_a_system_thread_stay_hidden() {
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    harness
        .state
        .store
        .set_thread_class(
            &channel,
            "trace",
            &vibe_talk::transcripts::ThreadClass {
                agent: "liaison".to_owned(),
                team: None,
                day: "2026-12-21".to_owned(),
                source: vibe_talk::transcripts::ClassSource::Metadata,
            },
        )
        .await
        .expect("the trace classes");
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let root = seeded(&harness, &channel, &title);
    let root_id = root.id.clone();
    let answer = in_thread(
        seeded(&harness, &channel, "a definition #glossary"),
        "weekly",
        Some(&root_id),
        false,
    );
    let ordinary = seeded(&harness, &channel, "ordinary work #kvm");
    let traced = in_thread(
        seeded(&harness, &channel, "a trace entry"),
        "trace",
        None,
        false,
    );
    let labels =
        |id: vibe_talk::model::MessageId, name: &str| vibe_talk::contract::LiveLabelsEvent {
            channel_id: channel.clone(),
            message_id: id,
            labels: vec![name.to_owned()],
            plain_labels: Vec::new(),
            manual_labels: vec![name.to_owned()],
            derived: true,
            revision: 1,
        };

    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut hidden = response.into_body();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut shown = response.into_body();

    harness
        .live
        .publish(&channel, in_thread(root, "weekly", Some(&root_id), true));
    harness.live.publish_reply(&channel, answer.clone());
    harness.live.publish(&channel, ordinary.clone());
    harness.live.publish_reply(&channel, traced.clone());
    // Hidden: the ordinary message alone. Shown: the root, the answer and
    // the ordinary one, with the transcript suppressed for both.
    let _ = read_events(&mut hidden, 1).await;
    let _ = read_events(&mut shown, 3).await;

    // Deletion is how an id becomes unplaceable in practice: the hub
    // answers no copy for a message it remembers as gone.
    harness.live.publish_ingested(
        "gone-1".to_owned(),
        vibe_talk::live::LiveKind::Delete,
        false,
        &channel,
        answer.clone(),
    );
    let _ = read_events(&mut hidden, 1).await;
    let _ = read_events(&mut shown, 1).await;

    harness.live.publish_labels(labels(
        vibe_talk::model::MessageId("424242".to_owned()),
        "unplaced-secret",
    ));
    harness
        .live
        .publish_labels(labels(answer.id.clone(), "deleted-secret"));
    harness
        .live
        .publish_labels(labels(traced.id.clone(), "trace-label"));
    harness
        .live
        .publish_labels(labels(ordinary.id.clone(), "kvm"));
    // A menu label is the owner's own record, so the transcript's arrives
    // for both; only hidden system traffic follows the flag.
    let text = read_events(&mut hidden, 2).await;
    assert!(
        text.contains("trace-label") && text.contains("kvm"),
        "{text:?}"
    );
    assert!(
        !text.contains("secret"),
        "labels nobody can place reached a hidden subscriber: {text:?}"
    );
    let text = read_events(&mut shown, 4).await;
    assert!(text.contains("unplaced-secret"), "{text:?}");
    assert!(text.contains("deleted-secret"), "{text:?}");

    let older = |thread: Option<&str>, before: &str| vibe_talk::contract::LiveOlderEvent {
        channel_id: channel.clone(),
        view: if thread.is_some() {
            vibe_talk::threads::TimelineView::Thread
        } else {
            vibe_talk::threads::TimelineView::Main
        },
        thread_id: thread.map(str::to_owned),
        before: before.to_owned(),
        ok: true,
    };
    harness
        .live
        .publish_older(older(Some("weekly"), "weekly-cursor"));
    harness
        .live
        .publish_older(older(Some("trace"), "trace-cursor"));
    harness.live.publish_older(older(None, "main-cursor"));
    let text = read_events(&mut hidden, 1).await;
    assert!(text.contains("main-cursor"), "{text:?}");
    assert!(
        !text.contains("weekly-cursor") && !text.contains("trace-cursor"),
        "an older walk leaked its thread: {text:?}"
    );
    let text = read_events(&mut shown, 2).await;
    assert!(text.contains("weekly-cursor"), "{text:?}");
    assert!(!text.contains("trace-cursor"), "{text:?}");
}

#[tokio::test]
async fn a_threads_event_is_reclassed_for_each_subscriber_in_both_directions() {
    // The event's stamp is wrong twice here. First the weekly summary
    // arrives unmarked, as a race with the behind read produces, and only
    // the name it carries classes it. Then it arrives stamped after a
    // landed post joined the thread, and a hidden subscriber is owed it
    // back as ordinary work.
    let harness = harness();
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let summary = |id: &str, title: &str, stamped: bool| vibe_talk::threads::ThreadSummary {
        class: None,
        system: stamped.then(|| vibe_talk::system_threads::SystemThread {
            kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
            source: vibe_talk::system_threads::SOURCE_TITLE.to_owned(),
        }),
        id: id.to_owned(),
        root: None,
        title: title.to_owned(),
        reply_count: Some(1),
        reply_count_exact: true,
        updated_at: "2026-12-21T12:00:00Z".to_owned(),
        display_name: None,
        summary: None,
        hue: None,
        unread_count: Some(3),
        unread_exact: true,
        last_reply_at: None,
        last_reply_author: None,
        last_reply_author_id: None,
        last_reply_excerpt: Some(format!("{id} opening")),
        participants: Vec::new(),
        participants_more: 0,
        pinned: None,
        root_done: None,
        replies_done: None,
        binding: None,
    };
    let title = vibe_talk::system_threads::glossary_definition_title("2026-12-21");
    let event = |stamped: bool| vibe_talk::contract::LiveThreadsEvent {
        channel_id: channel.clone(),
        threads: vec![
            summary("ordinary", "ordinary", false),
            summary("weekly", &title, stamped),
        ],
        next_before: Some("back".to_owned()),
        has_more: true,
        observed_ms: 7,
    };
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut hidden = response.into_body();
    let response = open(
        &harness,
        &format!("/api/v1/channels/{READ_CHANNEL}/stream?include_system=true"),
        Some(READ_TOKEN),
        None,
    )
    .await;
    let mut shown = response.into_body();

    harness.live.publish_threads(event(false));
    let text = read_events(&mut hidden, 1).await;
    assert!(text.contains("ordinary"), "{text:?}");
    assert!(
        !text.contains("weekly"),
        "an unmarked summary reached a hidden subscriber whole: {text:?}"
    );
    let text = read_events(&mut shown, 1).await;
    assert!(text.contains("glossary_definitions"), "{text:?}");

    harness.live.note_joined(&channel, "weekly", 1_000);
    harness.live.publish_threads(event(true));
    let text = read_events(&mut hidden, 1).await;
    assert!(
        text.contains("weekly"),
        "a surfaced thread stayed dropped on its stale stamp: {text:?}"
    );
    assert!(
        !text.contains("glossary_definitions"),
        "the stale stamp rode along: {text:?}"
    );
}
