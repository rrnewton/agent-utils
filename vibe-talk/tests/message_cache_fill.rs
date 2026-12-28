//! `#208 persistent-cache`, milestone `cache-fill`: what reaches the message cache, and what is
//! swept out of it.
//!
//! Every test opens a real cache file in its own directory, behind the server's sink, with a
//! hand-set clock placed near its fixture's times: the cache refuses rows older than its age limit
//! by its own clock, and judges which of two reads is newer by the times it was given.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::cache::{ChanKey, Incoming, MessageCache, Observation, Scope as CacheScope};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::providers::{ChatRouter, ProviderEntry};
use vibe_talk::state::AppState;
use vibe_talk::store::fake::FakeStore;
use vibe_talk::store::{StateStore as _, SummaryKey};
use vibe_talk::testing::{self, ManualClock, TempDir, READ_CHANNEL, WRITE_CHANNEL, WRITE_TOKEN};

/// 2026-08-18T12:00:00Z: where the fixtures' messages are written.
const T0: i64 = 1_787_054_400_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const WAIT: Duration = Duration::from_secs(20);

/// The provider key a single-provider test deployment names its provider by.
const LEGACY: &str = vibe_talk::config::LEGACY_DISCORD_PROVIDER_KEY;

/// The credential an adapter pushes live changes with.
const INGEST_TOKEN: &str = "test-ingest-token-0000000000";

fn id(channel: &str) -> ChannelId {
    ChannelId(channel.to_owned())
}

/// A message in `channel` really written at `at_ms`, its id and timestamp agreeing.
fn message(channel: &str, at_ms: i64, text: &str) -> Message {
    Message {
        system: None,
        edited_timestamp: None,
        mentions: Vec::new(),
        upstream_url: None,
        upstream_app_url: None,
        op_key: None,
        observed_ms: None,
        thread: None,
        id: MessageId::at_time_ms(at_ms),
        channel_id: id(channel),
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
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        reactions: None,
        heading: None,
        sent_refs: Vec::new(),
        sent_vestigial: false,
    }
}

/// Offer `count` rows of `channel`, a minute apart, straight to the cache, as a read of it would,
/// and wait until they are applied.
fn offer_rows(cache: &MessageCache, provider: &str, channel: &str, count: i64, now_ms: i64) {
    let chan = ChanKey::new(provider, channel);
    let rows = (0..count)
        .map(|n| {
            Incoming::new(
                message(channel, T0 + n * MINUTE, &format!("row {n}")),
                CacheScope::Main,
            )
        })
        .collect();
    cache.offer(
        chan.clone(),
        cache.stamp(&chan),
        Observation::Rows {
            rows,
            scope: None,
            observed_ms: now_ms,
        },
    );
    assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
}

/// Every message the file holds, once the writer has finished what it was asked.
fn held(cache: &MessageCache) -> u64 {
    assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    cache.counts().served().expect("counts").messages
}

/// Close the cache behind `state`, so the next server can open the same file.
fn close(state: &AppState, cache: Arc<MessageCache>) {
    assert!(cache.quiesce_blocking(WAIT));
    drop(cache);
    drop(state.message_cache.uninstall());
}

async fn call(state: &AppState, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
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

/// The test configuration with the writable channel taken out of it.
fn config_without_the_write_channel() -> String {
    let text = testing::config_toml();
    let block =
        format!("[[channels]]\nid = \"{WRITE_CHANNEL}\"\nlabel = \"lead team\"\nwritable = true\n");
    assert!(text.contains(&block), "the fixture still names the channel");
    text.replace(&block, "")
}

/// A deployment of one Discord-protocol provider under `key`, routed through a router that really
/// names it so, and the fake behind it.
fn keyed_deployment(key: &str) -> (AppState, Arc<vibe_talk::discord::fake::FakeDiscord>) {
    let (state, fake, _store) = keyed_deployment_of(key, true);
    (state, fake)
}

/// [`keyed_deployment`], with the writable channel on its list only when `write_channel`, and its
/// store.
fn keyed_deployment_of(
    key: &str,
    write_channel: bool,
) -> (
    AppState,
    Arc<vibe_talk::discord::fake::FakeDiscord>,
    Arc<FakeStore>,
) {
    let write = if write_channel {
        format!(
            "[[channels]]\nid = \"{WRITE_CHANNEL}\"\nlabel = \"lead team\"\nwritable = true\n\
             provider = \"{key}\"\n"
        )
    } else {
        String::new()
    };
    let text = format!(
        r#"
[auth]
read_token = "{read}"
write_token = "{WRITE_TOKEN}"

[[providers]]
key = "{key}"
kind = "discord"
token = "test-bot-token"

[[channels]]
id = "{READ_CHANNEL}"
label = "build noise"
provider = "{key}"

{write}"#,
        read = testing::READ_TOKEN,
    );
    let (mut state, fake, store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::new(
        vec![ProviderEntry {
            key: key.to_owned(),
            namespace: state.config.providers[0].namespace(),
            client: fake.clone(),
            live_poll_seconds: 0,
        }],
        None,
    );
    state.replace_providers(Arc::new(router));
    (state, fake, store)
}

// ---- the store's summaries ----------------------------------------------------------------------

/// The key of a summary of `text`, said by `message` in `channel`, under `state`'s policy.
fn summary(state: &AppState, channel: &str, message: &str, text: &str) -> SummaryKey {
    SummaryKey {
        channel: id(channel),
        message: MessageId(message.to_owned()),
        content_hash: vibe_talk::summarize::content_hash(text),
        version: state.summary_version.to_string(),
    }
}

/// The key of a thread's display name in `channel`: kept whatever happens to the channel's
/// summaries.
fn thread_name(channel: &str) -> SummaryKey {
    SummaryKey {
        channel: id(channel),
        message: MessageId("thread-name:1000".to_owned()),
        content_hash: 0,
        version: vibe_talk::store::KEPT_VERSION.to_owned(),
    }
}

async fn file_summaries(store: &FakeStore, keys: &[&SummaryKey]) {
    for key in keys {
        store
            .cache_summary(key, "a summary", None)
            .await
            .expect("filed");
    }
}

async fn kept(store: &FakeStore, key: &SummaryKey) -> bool {
    store.cached_summary(key).await.expect("read").is_some()
}

/// Wait for the cache behind `state`, if any, and then for the task that keeps the store's
/// summaries in step with it.
async fn settled(state: &AppState) {
    if let Some(cache) = state.message_cache.cache() {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
    assert!(
        state.message_cache.orphans_settled(WAIT).await,
        "the summaries task caught up"
    );
}

#[tokio::test]
async fn a_channel_the_owner_hides_is_swept_out_of_the_cache() {
    let dir = TempDir::new("cache-sweep-hidden");
    let clock = ManualClock::at(T0 + HOUR);
    let (state, _fake, store) = testing::state_with_store();
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    offer_rows(&cache, LEGACY, READ_CHANNEL, 3, clock.now());
    offer_rows(&cache, LEGACY, WRITE_CHANNEL, 4, clock.now());
    assert_eq!(held(&cache), 7);
    let listed = summary(&state, READ_CHANNEL, "1000000000000000001", "row 1");
    let hidden = summary(&state, WRITE_CHANNEL, "1000000000000000002", "row 2");
    let name = thread_name(WRITE_CHANNEL);
    file_summaries(&store, &[&listed, &hidden, &name]).await;

    let (status, body) = call(
        &state,
        "DELETE",
        &format!("/api/v1/channels/{WRITE_CHANNEL}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        held(&cache),
        3,
        "only the channel still on the list is held"
    );
    settled(&state).await;
    assert!(!kept(&store, &hidden).await, "its summaries go with it");
    assert!(kept(&store, &name).await, "its thread names stay");
    assert!(kept(&store, &listed).await);
}

#[tokio::test]
async fn a_channel_taken_out_of_the_configuration_is_swept_at_the_next_start() {
    let dir = TempDir::new("cache-sweep-config");
    let clock = ManualClock::at(T0 + HOUR);
    {
        let (state, _fake) = testing::state();
        let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
        let cache = state.message_cache.cache().expect("installed");
        offer_rows(&cache, LEGACY, READ_CHANNEL, 3, clock.now());
        offer_rows(&cache, LEGACY, WRITE_CHANNEL, 4, clock.now());
        assert_eq!(held(&cache), 7);
        close(&state, cache);
    }
    let (state, _fake, store) =
        testing::state_with_store_from_toml(&config_without_the_write_channel());
    let listed = summary(&state, READ_CHANNEL, "1000000000000000001", "row 1");
    let removed = summary(&state, WRITE_CHANNEL, "1000000000000000002", "row 2");
    let name = thread_name(WRITE_CHANNEL);
    file_summaries(&store, &[&listed, &removed, &name]).await;
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(
        held(&cache),
        3,
        "the channel the file no longer names is gone"
    );
    settled(&state).await;
    assert!(!kept(&store, &removed).await, "and so are its summaries");
    assert!(kept(&store, &name).await, "but not its thread names");
    assert!(kept(&store, &listed).await);
}

#[tokio::test]
async fn a_renamed_provider_key_keeps_the_old_ones_rows_until_it_is_named_again() {
    // `#1070 cache-account-mismatch-guard`: a snapshot that does not name a provider key the
    // file holds an account record for — a renamed key is the common shape — must not sweep
    // that provider's rows away. They stay, unserved, and return when the key does.
    let dir = TempDir::new("cache-sweep-rename");
    let clock = ManualClock::at(T0 + HOUR);
    {
        let (state, _fake) = keyed_deployment("first");
        let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
        let cache = state.message_cache.cache().expect("installed");
        offer_rows(&cache, "first", READ_CHANNEL, 3, clock.now());
        offer_rows(&cache, "first", WRITE_CHANNEL, 4, clock.now());
        assert_eq!(held(&cache), 7);
        close(&state, cache);
    }
    let (state, _fake, store) = keyed_deployment_of("second", true);
    let read = summary(&state, READ_CHANNEL, "1000000000000000001", "row 1");
    let write = summary(&state, WRITE_CHANNEL, "1000000000000000002", "row 2");
    file_summaries(&store, &[&read, &write]).await;
    let capture = testing::LogCapture::start();
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(
        held(&cache),
        7,
        "the same channels under a provider key the configuration no longer has are kept"
    );
    assert!(
        matches!(
            cache.newest(&ChanKey::new("first", READ_CHANNEL), &CacheScope::Main, 10),
            vibe_talk::cache::Read::Blocked
        ),
        "and not served while their key is unnamed"
    );
    let logged = capture.text();
    assert!(
        logged.contains("does not name a provider") && logged.contains("provider=\"first\""),
        "a loud line names the kept provider and why: {logged}"
    );
    drop(capture);
    settled(&state).await;
    assert!(
        kept(&store, &read).await && kept(&store, &write).await,
        "the store keys summaries by channel alone, and both channels are still listed"
    );
    close(&state, cache);

    // The key named again (the rename reverted): the kept rows return to service.
    let (state, _fake) = keyed_deployment("first");
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(held(&cache), 7, "nothing was lost to the rename");
    assert_eq!(
        cache
            .newest(&ChanKey::new("first", READ_CHANNEL), &CacheScope::Main, 10)
            .served()
            .expect("served again")
            .len(),
        3
    );
}

#[tokio::test]
async fn nothing_is_swept_or_filled_when_the_store_did_not_give_back_the_added_channels() {
    let dir = TempDir::new("cache-sweep-guard");
    let clock = ManualClock::at(T0 + HOUR);
    let store = Arc::new(FakeStore::new());
    let added = id("5555555555");
    store
        .add_channel(&added, "added in the app", false, None, 1)
        .await
        .expect("stored");
    let added_summary = {
        let (state, fake) = testing::state_with(store.clone());
        fake.register_channel(&added);
        let added_summary = summary(&state, added.as_str(), "1000000000000000001", "row 1");
        file_summaries(&store, &[&added_summary]).await;
        let cache = testing::install_message_cache(&state, dir.path(), clock.clone());
        let (from_store, hidden) = state.restore_channel_lists().await;
        assert_eq!(from_store.expect("added channels"), 1);
        assert_eq!(hidden.expect("hidden channels"), 0);
        assert!(state.message_cache.is_armed());
        offer_rows(&cache, LEGACY, added.as_str(), 5, clock.now());
        offer_rows(&cache, LEGACY, READ_CHANNEL, 3, clock.now());
        assert_eq!(held(&cache), 8);
        close(&state, cache);
        added_summary
    };

    // The next start, at which the store fails to answer for the channels added in the app.
    let (state, _fake) = testing::state_with(store.clone());
    let cache = testing::install_message_cache(&state, dir.path(), clock.clone());
    store.fail_next("the store is briefly unreadable");
    let (from_store, hidden) = state.restore_channel_lists().await;
    assert!(from_store.is_err());
    assert!(hidden.is_ok());
    assert!(!state.message_cache.is_armed());
    assert!(
        state.channel(added.as_str()).is_none(),
        "this start's list is short of the added channel"
    );
    // A later change of routes sweeps nothing either: the sink stays unarmed.
    state.refresh_routes();
    assert_eq!(held(&cache), 8, "nothing was swept");
    assert_eq!(cache.applied_seq(), 0, "nothing was asked of the writer");
    settled(&state).await;
    assert!(
        kept(&store, &added_summary).await,
        "nor were the added channel's summaries"
    );
    assert!(
        state
            .message_cache
            .begin_foreground(vibe_talk::auth::Scope::Write, &id(READ_CHANNEL))
            .is_none_or(|fill| !fill.writes_rows()),
        "and nothing is filled but deletions"
    );
}

// ---- write-through at the read sites -----------------------------------------------------------

use crate::slack_fake;

use vibe_talk::cache::coverage::{Interval, Source, SETTLE_MS};
use vibe_talk::cache::Read;
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::testing::TimelineChat;

/// A deployment reading its provider's timelines through [`TimelineChat`], as Discord's own API,
/// or as a bridge when `bridge`, with `count` messages in the read-only channel a minute apart
/// from [`T0`], and a cache behind its sink read by `clock`.
struct Deployment {
    state: AppState,
    fake: Arc<FakeDiscord>,
    chat: Arc<TimelineChat>,
    store: Arc<FakeStore>,
    cache: Arc<MessageCache>,
    ids: Vec<MessageId>,
    _dir: TempDir,
}

/// What a [`Deployment`] reads, before any cache is put behind it.
struct Upstream {
    state: AppState,
    fake: Arc<FakeDiscord>,
    chat: Arc<TimelineChat>,
    store: Arc<FakeStore>,
    ids: Vec<MessageId>,
}

fn upstream(bridge: bool, count: i64) -> Upstream {
    let text = if bridge {
        testing::config_toml().replace(
            "[discord]",
            "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"",
        )
    } else {
        testing::config_toml()
    };
    // An adapter may push changes for the channels, as the bridge's does.
    let text = format!("{text}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n");
    let (mut state, fake, store) = testing::state_with_store_from_toml(&text);
    let ids = (0..count)
        .map(|n| {
            fake.seed_at(
                &id(READ_CHANNEL),
                "Ada",
                &format!("message {n}"),
                T0 + n * MINUTE,
            )
        })
        .collect();
    let chat = Arc::new(TimelineChat::new(fake.clone()));
    state.replace_chat(chat.clone());
    Upstream {
        state,
        fake,
        chat,
        store,
        ids,
    }
}

async fn deployment(bridge: bool, count: i64, clock: &Arc<ManualClock>) -> Deployment {
    let dir = TempDir::new("cache-fill");
    let Upstream {
        state,
        fake,
        chat,
        store,
        ids,
    } = upstream(bridge, count);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(WAIT), "the first sweep landed");
    Deployment {
        state,
        fake,
        chat,
        store,
        cache,
        ids,
        _dir: dir,
    }
}

fn read_chan() -> ChanKey {
    ChanKey::new(LEGACY, READ_CHANNEL)
}

fn coverage(cache: &MessageCache, chan: &ChanKey, scope: &CacheScope) -> Vec<Interval> {
    assert!(cache.quiesce_blocking(WAIT));
    cache.coverage(chan, scope).served().expect("coverage")
}

fn holds(cache: &MessageCache, chan: &ChanKey, message: &MessageId) -> bool {
    assert!(cache.quiesce_blocking(WAIT));
    cache
        .message(chan, message)
        .served()
        .expect("a read")
        .is_some()
}

fn tombstoned(cache: &MessageCache, chan: &ChanKey, message: &MessageId) -> bool {
    assert!(cache.quiesce_blocking(WAIT));
    cache.tombstoned(chan, message).served().expect("a read")
}

/// One HTTP read. An untagged timeline read answers the copy or
/// pending at once and fills behind it (`#3204`), so its behind
/// reads are waited for ([`filled`]) before the dated body is handed
/// back; a reason-tagged read is left exactly as it answered, for
/// the tests that hold its provider read. A test measuring the
/// provider page itself reads in band ([`in_band`]) instead.
async fn get(state: &AppState, uri: &str) -> Value {
    let (status, body) = call(state, "GET", uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    if uri.contains("/timeline?") && !uri.contains("reason=") {
        filled(state).await;
    }
    body
}

/// Behind reads ended and the writer caught up.
async fn behind_done(state: &AppState) {
    tokio::time::timeout(WAIT, async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
    settled(state).await;
}

/// A decoupled fill finished (`#3204`): [`behind_done`], and neither
/// a landed page nor a spent refresh schedule is left, as an
/// in-band fill left neither.
async fn filled(state: &AppState) {
    behind_done(state).await;
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));
}

use vibe_talk::threads::{TimelineRequest, TimelineView};

/// A plain newest ask, for [`in_band`].
fn ask(view: TimelineView, limit: u16) -> TimelineRequest {
    TimelineRequest {
        view,
        limit,
        ..Default::default()
    }
}

/// An internal untagged timeline read, straight through `ops`: the
/// in-band path recap and the tools keep (`#3204` decoupled only the
/// HTTP handler, which assigns `page-untagged`). Fill-semantics
/// tests use it where the provider page itself, a step back's rows
/// only, a delta, or a read of a doubted copy is what is measured —
/// none of which a dated HTTP answer proves. Any refresh behind a
/// served page is waited for, but nothing is aged: an owed page's
/// retry schedule is part of what the read left. The page as JSON,
/// in the timeline's own field names.
async fn in_band(
    state: &AppState,
    caller: vibe_talk::auth::Scope,
    channel: &str,
    request: TimelineRequest,
) -> Value {
    let (_, page) = vibe_talk::ops::timeline(state, caller, channel, &request)
        .await
        .expect("the internal read answered");
    behind_done(state).await;
    serde_json::to_value(page).expect("a timeline page is JSON")
}

/// [`in_band`] with write scope, a newest page.
async fn timeline(state: &AppState, channel: &str, view: TimelineView, limit: u16) -> Value {
    in_band(
        state,
        vibe_talk::auth::Scope::Write,
        channel,
        ask(view, limit),
    )
    .await
}

#[tokio::test]
async fn a_write_token_timeline_of_discord_main_fills_rows_and_coverage() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 10, &clock).await;
    get(
        &d.state,
        &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50"),
    )
    .await;
    assert_eq!(held(&d.cache), 10);
    let newest = T0 + 9 * MINUTE;
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [Interval {
            // The page said there is nothing older: a full history
            // claims from the beginning (`#2846`).
            t0_ms: 0,
            // The newest two minutes are not settled yet.
            t1_ms: newest - SETTLE_MS,
            listed_ms: clock.now(),
            full_ms: Some(clock.now()),
            complete: true,
            source: Source::Read,
        }]
    );
    let head = d
        .cache
        .head(&read_chan(), &CacheScope::Main)
        .served()
        .flatten()
        .expect("a head");
    assert_eq!(head.head_ms, newest);
    assert_eq!(head.head_listed_ms, clock.now());
}

#[tokio::test]
async fn a_write_token_timeline_of_a_bridge_flat_page_is_listed_as_of_when_the_bridge_says() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 10, &clock).await;
    let as_of = clock.now() - 10 * MINUTE;
    d.chat.set_as_of(Some(vibe_talk::clock::iso_from_ms(as_of)));
    get(
        &d.state,
        &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=flat&limit=50"),
    )
    .await;
    assert_eq!(held(&d.cache), 10);
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Flat),
        [Interval {
            // A bridge's `has_more` is no proof of the channel's start: from its oldest row.
            t0_ms: T0,
            t1_ms: T0 + 9 * MINUTE - SETTLE_MS,
            // The earlier of the read's start and the bridge's `as_of`.
            listed_ms: as_of,
            full_ms: Some(as_of),
            complete: true,
            source: Source::Read,
        }]
    );
    assert_eq!(
        d.cache.memberships(&read_chan(), &d.ids[0]),
        Read::Served(vec![CacheScope::Flat]),
        "every bridge row is home in flat"
    );
    assert!(coverage(&d.cache, &read_chan(), &CacheScope::Main).is_empty());
}

const SLACK_CH: &str = "C0000MAIN1";
const SLACK: &str = "slack";

fn slack_ms(seconds: i64) -> i64 {
    (slack_fake::BASE_SECS + seconds) * 1_000
}

fn slack_id(ts: &str) -> MessageId {
    vibe_talk::slack::message_id_from_ts(ts).expect("an encodable ts")
}

fn slack_chan() -> ChanKey {
    ChanKey::new(SLACK, SLACK_CH)
}

/// A Slack deployment against `fake`, with a cache in `dir` read by `clock`.
async fn slack_deployment(
    fake: &slack_fake::Fake,
    dir: &TempDir,
    clock: &Arc<ManualClock>,
) -> AppState {
    slack_deployment_of(fake, dir, clock, SLACK_CH).await
}

/// [`slack_deployment`], answering for `channel` alone.
async fn slack_deployment_of(
    fake: &slack_fake::Fake,
    dir: &TempDir,
    clock: &Arc<ManualClock>,
    channel: &str,
) -> AppState {
    slack_deployment_with(fake, dir, clock, channel, "").await
}

/// [`slack_deployment_of`], with `tables` (TOML) added to its configuration.
async fn slack_deployment_with(
    fake: &slack_fake::Fake,
    dir: &TempDir,
    clock: &Arc<ManualClock>,
    channel: &str,
    tables: &str,
) -> AppState {
    let text = format!(
        r#"
[auth]
read_token = "{read}"
write_token = "{WRITE_TOKEN}"

{tables}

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
        read = testing::READ_TOKEN,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    assert!(state
        .message_cache
        .cache()
        .expect("installed")
        .quiesce_blocking(WAIT));
    state
}

#[tokio::test]
async fn a_write_token_timeline_of_slack_main_that_reached_the_start_claims_it_but_never_complete()
{
    let mut fixture = slack_fake::FakeState::default();
    let list = (0..6)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 4).await;
    let dir = TempDir::new("cache-fill-slack");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    get(
        &state,
        &format!("/api/v1/channels/{SLACK_CH}/timeline?view=main&limit=50"),
    )
    .await;
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(held(&cache), 6);
    assert_eq!(
        coverage(&cache, &slack_chan(), &CacheScope::Main),
        [Interval {
            t0_ms: 0,
            t1_ms: slack_ms(300) - SETTLE_MS,
            listed_ms: clock.now(),
            full_ms: Some(clock.now()),
            // The client omits a message that has no author, so no Slack listing is complete.
            complete: false,
            source: Source::Read,
        }]
    );
}

#[tokio::test]
async fn a_newest_slack_window_with_an_authorless_row_never_claims_the_channels_start() {
    let mut fixture = slack_fake::FakeState::default();
    let authorless = serde_json::json!({
        "type": "message", "ts": slack_fake::ts(0, 0), "text": "nobody wrote this",
    });
    fixture.history.insert(
        SLACK_CH.to_owned(),
        vec![
            authorless,
            slack_fake::profiled(&slack_fake::ts(200, 0), "UADA00001", "Ada", "first"),
            slack_fake::profiled(&slack_fake::ts(400, 0), "UADA00001", "Ada", "second"),
        ],
    );
    let fake = slack_fake::Fake::start(fixture, 10).await;
    let dir = TempDir::new("cache-fill-slack-window");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    // Twenty asked, two returned: shorter than asked is still no proof of the channel's start.
    let window =
        vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
            .await
            .expect("a window");
    assert_eq!(window.messages.len(), 2);
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(held(&cache), 2, "the authorless row is not a message");
    assert_eq!(
        coverage(&cache, &slack_chan(), &CacheScope::Main),
        [Interval {
            t0_ms: slack_ms(200),
            t1_ms: slack_ms(400) - SETTLE_MS,
            listed_ms: clock.now(),
            full_ms: Some(clock.now()),
            complete: false,
            source: Source::Read,
        }]
    );
}

/// Six messages a minute apart from the Slack fake's base time; the second roots a thread with
/// one reply ten seconds after it. Returns the fixture and the root's `ts`.
fn slack_conversation_with_a_thread() -> (slack_fake::FakeState, String) {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..6)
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
        &mut list[1],
        &[(slack_fake::ts(70, 0), "an earlier reply".to_owned())],
    );
    fixture.history.insert(SLACK_CH.to_owned(), list);
    (fixture, root)
}

/// `#307 slack-reply-live`: a Slack conversation's newest messages carry the replies Flat holds for
/// the threads active among them, and nothing in a reply says whether it was also sent to the
/// channel. A write-scope window holding one keeps every row, the reply in its thread alone, and
/// claims nothing: taken as Main's listing, it would have put the reply in Main.
#[tokio::test]
async fn a_slack_window_holding_a_thread_reply_keeps_its_rows_and_claims_nothing() {
    let (fixture, root) = slack_conversation_with_a_thread();
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-reply-window");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let window =
        vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
            .await
            .expect("a window");
    let reply = slack_id(&slack_fake::ts(70, 0));
    assert!(
        window.messages.iter().any(|message| message.id == reply),
        "the window holds the thread's reply"
    );
    let cache = state.message_cache.cache().expect("installed");
    assert_eq!(held(&cache), 7, "every row is kept, the reply included");
    assert_eq!(
        cache
            .memberships(&slack_chan(), &reply)
            .served()
            .expect("a read"),
        [CacheScope::Thread(root.clone())],
        "the reply is in its thread, not in Main"
    );
    assert!(
        coverage(&cache, &slack_chan(), &CacheScope::Main).is_empty(),
        "a window holding a reply is no listing of Main"
    );
    assert!(coverage(&cache, &slack_chan(), &CacheScope::Thread(root)).is_empty());
}

/// `#307 slack-reply-live`: the live poller reads a Slack conversation through `fetch_live`. Its
/// seed, the conversation's own newest messages, is a recent window as before; a reply it reads
/// apart is kept, in its thread alone, and claims nothing of Main or of the thread. `#708
/// vt-live-push`: the thread's earlier reply, which no read brought before the seed, is read with
/// the new one rather than skipped.
#[tokio::test]
async fn the_slack_pollers_replies_read_apart_are_kept_as_rows_and_claim_nothing() {
    let (fixture, root) = slack_conversation_with_a_thread();
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-poller");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");
    let channel = id(SLACK_CH);
    let mut cursor = None;

    let seeded_at = clock.now();
    vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
        .await
        .expect("seeded");
    let seed = Interval {
        t0_ms: slack_ms(0),
        t1_ms: slack_ms(300) - SETTLE_MS,
        listed_ms: seeded_at,
        full_ms: Some(seeded_at),
        complete: false,
        source: Source::Read,
    };
    assert_eq!(held(&cache), 6, "the seed reads no thread");
    assert_eq!(coverage(&cache, &slack_chan(), &CacheScope::Main), [seed]);

    fake.with(|state| {
        slack_fake::add_reply(
            state,
            SLACK_CH,
            &root,
            &slack_fake::ts(400, 0),
            "a new reply",
        );
    });
    clock.advance(MINUTE);
    let tick =
        vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
            .await
            .expect("polled");
    assert_eq!(
        tick.published, 2,
        "the new reply, and the earlier one the cache did not hold, read apart"
    );
    let reply = slack_id(&slack_fake::ts(400, 0));
    assert_eq!(held(&cache), 8);
    assert_eq!(
        cache
            .memberships(&slack_chan(), &reply)
            .served()
            .expect("a read"),
        [CacheScope::Thread(root.clone())],
        "the reply is in its thread, not in Main"
    );
    assert_eq!(
        coverage(&cache, &slack_chan(), &CacheScope::Main),
        [seed],
        "the reply claims nothing of Main"
    );
    assert!(
        coverage(&cache, &slack_chan(), &CacheScope::Thread(root)).is_empty(),
        "nor of its thread"
    );
}

/// The replies of `root` the cache holds, oldest first.
fn thread_rows(cache: &MessageCache, root: &str) -> Vec<MessageId> {
    cache
        .newest(&slack_chan(), &CacheScope::Thread(root.to_owned()), 50)
        .served()
        .expect("a read")
        .into_iter()
        .filter(|row| {
            row.message
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_root)
        })
        .map(|row| row.message.id)
        .collect()
}

/// `#708 vt-live-push`, the owner's partial thread: three replies were posted while every read of
/// the conversation was refused, and then the server restarted. The poller's seed took the
/// thread as read to its root's latest reply, so the next tick read only the reply posted after
/// the seed, which reached the page alone while the three before it stayed missing. Now the seed
/// sees the root count three replies the cache does not hold, and the next tick reads the thread
/// from its root: all four reach the cache, in order, and go out.
#[tokio::test]
async fn replies_no_read_brought_before_the_pollers_seed_are_read_on_its_next_tick() {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..3)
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
    let before: Vec<(String, String)> = (1..=3)
        .map(|n| (slack_fake::ts(60 + n * 10, 0), format!("reply {n}")))
        .collect();
    slack_fake::thread(&mut fixture, SLACK_CH, &mut list[1], &before);
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-seed-gap");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");
    let channel = id(SLACK_CH);
    let mut cursor = None;
    let mut live = state.live.subscribe(&channel, None).receiver;

    vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
        .await
        .expect("seeded");
    assert!(
        thread_rows(&cache, &root).is_empty(),
        "the seed reads no thread"
    );

    fake.with(|state| {
        slack_fake::add_reply(state, SLACK_CH, &root, &slack_fake::ts(400, 0), "reply 4");
    });
    clock.advance(MINUTE);
    let tick =
        vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
            .await
            .expect("polled");
    assert!(cache.quiesce_blocking(WAIT));
    let every: Vec<MessageId> = [70, 80, 90, 400]
        .iter()
        .map(|at| slack_id(&slack_fake::ts(*at, 0)))
        .collect();
    assert_eq!(
        tick.published, 4,
        "the three missing replies and the new one"
    );
    assert_eq!(
        thread_rows(&cache, &root),
        every,
        "the whole thread, in order"
    );
    let mut sent = Vec::new();
    while let Ok(event) = live.try_recv() {
        sent.push(event.message.id.clone());
    }
    assert_eq!(sent, every, "each went out once, oldest first");
}

/// `#708 vt-live-push`: a seed asks for no thread the cache already holds whole, so a restart
/// costs no extra read of it; and of a thread missing a reply between two it holds, the missing one
/// goes out as new while the held ones are not announced again.
#[tokio::test]
async fn the_seed_rereads_only_threads_the_cache_is_short_of_and_announces_only_what_was_missing() {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..4)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    let whole = slack_fake::ts(60, 0);
    let gapped = slack_fake::ts(120, 0);
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut list[1],
        &[(slack_fake::ts(70, 0), "whole 1".to_owned())],
    );
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut list[2],
        &[
            (slack_fake::ts(130, 0), "gapped 1".to_owned()),
            (slack_fake::ts(150, 0), "gapped 3".to_owned()),
        ],
    );
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-seed-held");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");
    for root in [&whole, &gapped] {
        get(
            &state,
            &format!("/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={root}&limit=50"),
        )
        .await;
    }
    assert!(cache.quiesce_blocking(WAIT));
    assert_eq!(thread_rows(&cache, &whole).len(), 1);
    assert_eq!(thread_rows(&cache, &gapped).len(), 2);
    // A reply the cache never saw, between the two it holds: its root now counts three.
    fake.with(|state| {
        slack_fake::add_reply(
            state,
            SLACK_CH,
            &gapped,
            &slack_fake::ts(140, 0),
            "gapped 2",
        );
        let replies = state
            .replies
            .get_mut(&(SLACK_CH.to_owned(), gapped.clone()))
            .expect("the thread");
        replies.sort_by_key(|reply| reply["ts"].as_str().expect("ts").to_owned());
        let root = state
            .history
            .get_mut(SLACK_CH)
            .and_then(|history| history.iter_mut().find(|m| m["ts"] == gapped.as_str()))
            .expect("the root");
        root["latest_reply"] = serde_json::json!(slack_fake::ts(150, 0));
    });
    let channel = id(SLACK_CH);
    let mut cursor = None;
    vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
        .await
        .expect("seeded");
    let mut live = state.live.subscribe(&channel, None).receiver;
    let replies_before = fake.calls("conversations.replies");
    clock.advance(MINUTE);
    let tick =
        vibe_talk::live::poll_once(state.chat.as_ref(), &state.live, &channel, 50, &mut cursor)
            .await
            .expect("polled");
    assert!(cache.quiesce_blocking(WAIT));
    assert_eq!(
        fake.calls("conversations.replies") - replies_before,
        1,
        "only the thread the cache was short of is read"
    );
    assert_eq!(tick.published, 1, "only the missing reply is news");
    let missing = slack_id(&slack_fake::ts(140, 0));
    let mut sent = Vec::new();
    while let Ok(event) = live.try_recv() {
        if event.kind == vibe_talk::live::LiveKind::Create {
            sent.push(event.message.id.clone());
        }
    }
    assert_eq!(sent, [missing], "the held replies are not announced again");
    assert_eq!(
        thread_rows(&cache, &gapped),
        [130, 140, 150]
            .iter()
            .map(|at| slack_id(&slack_fake::ts(*at, 0)))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_long_slack_thread_whose_read_narrows_never_claims_its_start_nor_erases_its_older_replies(
) {
    // The thread read as a view of its channel, and as a channel narrowed to that one thread.
    for narrowed in [false, true] {
        let mut fixture = slack_fake::FakeState::default();
        let root_ts = slack_fake::ts(0, 0);
        let mut root = slack_fake::profiled(&root_ts, "UADA00001", "Ada", "topic");
        let reply = |j: i64| (slack_fake::ts(100 + j * 10, 0), format!("reply {j}"));
        let replies: Vec<(String, String)> = (0..30).map(reply).collect();
        slack_fake::thread(&mut fixture, SLACK_CH, &mut root, &replies);
        fixture.history.insert(SLACK_CH.to_owned(), vec![root]);
        // Four rows a page: the client reads a thread through a window of ten pages.
        let fake = slack_fake::Fake::start(fixture, 4).await;
        let dir = TempDir::new("cache-fill-slack-long-thread");
        let clock = ManualClock::at(slack_ms(3_600));
        let (channel, request, scope) = if narrowed {
            (
                format!("{SLACK_CH}~{root_ts}"),
                ask(TimelineView::Main, 50),
                CacheScope::Main,
            )
        } else {
            (
                SLACK_CH.to_owned(),
                TimelineRequest {
                    thread_id: Some(root_ts.clone()),
                    ..ask(TimelineView::Thread, 50)
                },
                CacheScope::Thread(root_ts.clone()),
            )
        };
        let state = slack_deployment_of(&fake, &dir, &clock, &channel).await;
        let cache = state.message_cache.cache().expect("installed");
        let chan = ChanKey::new(SLACK, &channel);
        // In band: the provider page the client narrowed is measured.
        let read = || {
            in_band(
                &state,
                vibe_talk::auth::Scope::Write,
                &channel,
                request.clone(),
            )
        };

        // Read whole, inside the window: the root and its thirty replies.
        let first = read().await;
        assert_eq!(first["messages"].as_array().expect("messages").len(), 31);
        assert_eq!(held(&cache), 31);

        // The thread grows past the window, and is read again.
        fake.with(|state| {
            let list = state
                .replies
                .get_mut(&(SLACK_CH.to_owned(), root_ts.clone()))
                .expect("the thread");
            for j in 30..60 {
                let (ts, text) = reply(j);
                list.push(serde_json::json!({"type": "message", "ts": ts, "thread_ts": root_ts,
                    "user": "UREPLIER1", "text": text, "user_profile": {"display_name": "Replier"}}));
            }
        });
        clock.advance(15 * MINUTE);
        let second = read().await;
        let returned = second["messages"].as_array().expect("messages").len();
        // What the client does with a thread longer than its window: one page, gap-free from the
        // newest end, shorter than asked, saying there is no more.
        assert!(
            returned < 50 && second["has_more"] == false,
            "narrowed {narrowed}: {returned} rows, has_more {}",
            second["has_more"]
        );

        for (ts, _) in &replies {
            let id = slack_id(ts);
            assert!(
                !tombstoned(&cache, &chan, &id),
                "narrowed {narrowed}: {ts} is still upstream"
            );
            assert!(holds(&cache, &chan, &id), "narrowed {narrowed}: {ts}");
        }
        assert!(holds(&cache, &chan, &slack_id(&root_ts)), "the root");
        assert_eq!(held(&cache), 31 + u64::try_from(returned).expect("small"));
        let claimed = coverage(&cache, &chan, &scope);
        assert!(
            !claimed.is_empty(),
            "narrowed {narrowed}: the reads claimed their spans"
        );
        assert!(
            claimed.iter().all(|interval| interval.t0_ms >= slack_ms(0)),
            "narrowed {narrowed}: nothing claims the thread from before its root: {claimed:?}"
        );
    }
}

#[tokio::test]
async fn a_bounded_slack_flat_page_never_tombstones_a_reply_nor_claims_a_thread() {
    // Eleven threads. The busiest has sixty replies, written last, so Flat expands it and carries
    // only its newest fifty; Flat says it was bounded.
    let mut fixture = slack_fake::FakeState::default();
    let mut history = Vec::new();
    let mut threads = Vec::new();
    for k in 0..11_i64 {
        let root_ts = slack_fake::ts(k * 100, 0);
        let mut root = slack_fake::profiled(&root_ts, "UADA00001", "Ada", &format!("topic {k}"));
        let replies: Vec<(String, String)> = if k == 0 {
            (0..60)
                .map(|j| (slack_fake::ts(2_000 + j, 0), format!("busy reply {j}")))
                .collect()
        } else {
            vec![(slack_fake::ts(k * 100 + 1, 0), format!("reply to {k}"))]
        };
        slack_fake::thread(&mut fixture, SLACK_CH, &mut root, &replies);
        history.push(root);
        threads.push((root_ts, replies));
    }
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-flat");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");

    // The busy thread read whole: its sixty replies, and a claim over the thread.
    let (busy, busy_replies) = &threads[0];
    get(
        &state,
        &format!("/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={busy}&limit=100"),
    )
    .await;
    let busy_scope = CacheScope::Thread(busy.clone());
    let claimed = coverage(&cache, &slack_chan(), &busy_scope);
    assert_eq!(claimed.len(), 1, "the thread read claims the thread");
    for (reply, _) in busy_replies {
        assert!(holds(&cache, &slack_chan(), &slack_id(reply)));
    }

    // Later, the bounded Flat page, in band: its own notice is measured.
    clock.advance(15 * MINUTE);
    let flat = timeline(&state, SLACK_CH, TimelineView::Flat, 50).await;
    assert!(
        flat["notice"].is_string(),
        "Flat said it was bounded: {flat}"
    );
    for (reply, _) in busy_replies {
        let reply = slack_id(reply);
        assert!(holds(&cache, &slack_chan(), &reply), "{reply:?} was erased");
        assert!(!tombstoned(&cache, &slack_chan(), &reply));
    }
    assert_eq!(
        coverage(&cache, &slack_chan(), &busy_scope),
        claimed,
        "a Flat page claims nothing about a thread"
    );
    for (root, _) in &threads[1..] {
        assert!(
            coverage(&cache, &slack_chan(), &CacheScope::Thread(root.clone())).is_empty(),
            "no claim over thread {root}"
        );
    }
    assert!(
        coverage(&cache, &slack_chan(), &CacheScope::Main).is_empty(),
        "a Flat page with threads on it is not taken as Main"
    );
}

/// `#603 server-side-search`: All brings the replies of every thread rooted on the page, and takes
/// a thread the cache holds whole from there, for a write-scope caller with serving on, at no
/// call. The page never offers what it took back to the cache as seen: those rows keep the
/// observation the thread read gave them. `#611 timeline-read-failures`: at most ten threads that
/// cost a call are read upstream per All read, so the eleventh comes with the next.
#[tokio::test]
async fn all_takes_a_thread_the_cache_holds_whole_from_there_and_never_offers_it_back() {
    let mut fixture = slack_fake::FakeState::default();
    let mut history = Vec::new();
    let mut threads = Vec::new();
    // Twelve threads: more than All once read replies for.
    for k in 0..12_i64 {
        let root_ts = slack_fake::ts(k * 100, 0);
        let mut root = slack_fake::profiled(&root_ts, "UADA00001", "Ada", &format!("topic {k}"));
        let replies: Vec<(String, String)> = (1..=3)
            .map(|j| (slack_fake::ts(k * 100 + j, 0), format!("reply {j} to {k}")))
            .collect();
        slack_fake::thread(&mut fixture, SLACK_CH, &mut root, &replies);
        history.push(root);
        threads.push((root_ts, replies));
    }
    fixture.history.insert(SLACK_CH.to_owned(), history);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-slack-held");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");

    // Thread 4 read whole: the cache now holds it, under a claim reaching its first reply.
    let (held_root, held_replies) = &threads[4];
    get(
        &state,
        &format!(
            "/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={held_root}&limit=100"
        ),
    )
    .await;
    assert!(cache.quiesce_blocking(WAIT));
    let first_reply = slack_id(&held_replies[0].0);
    let observed = |cache: &MessageCache| {
        cache
            .message(&slack_chan(), &first_reply)
            .served()
            .expect("a read")
            .expect("held")
            .observed_ms
    };
    let seen_by_thread_read = observed(&cache);

    clock.advance(5 * MINUTE);
    // In band: which threads an All read itself reads, and its page.
    let all = || timeline(&state, SLACK_CH, TimelineView::Flat, 50);
    let asked_since = |before: usize| -> Vec<String> {
        fake.requests("conversations.replies")[before..]
            .iter()
            .filter_map(|params| params.get("ts").cloned())
            .collect()
    };
    let before = fake.requests("conversations.replies").len();
    let first = all().await;
    let asked = asked_since(before);
    assert!(
        !asked.contains(held_root),
        "the thread the cache holds whole was read upstream: {asked:?}"
    );
    assert_eq!(asked.len(), 10, "ten threads that cost a call: {asked:?}");
    assert!(
        first["notice"]
            .as_str()
            .is_some_and(|notice| notice.contains("1 thread here was not read just now")),
        "{first}"
    );
    // The next All read reads the eleventh: the ten cost nothing now, and the held one never did.
    let before = fake.requests("conversations.replies").len();
    let flat = all().await;
    let asked = asked_since(before);
    assert_eq!(asked.len(), 1, "the one left: {asked:?}");
    assert!(!asked.contains(held_root), "{asked:?}");
    let ids: Vec<String> = flat["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["id"].as_str().expect("id").to_owned())
        .collect();
    assert_eq!(ids.len(), 12 * 4, "every root and every reply: {flat}");
    for (_, replies) in &threads {
        for (reply, _) in replies {
            assert!(ids.contains(&slack_id(reply).0), "{reply} missing");
        }
    }
    assert!(flat["notice"].is_null(), "nothing was left out: {flat}");
    let mut sorted = ids.clone();
    sorted.sort_by_key(|id| vibe_talk::slack::ts_from_message_id(&MessageId(id.clone())));
    assert_eq!(
        ids, sorted,
        "oldest first, the held replies in their places"
    );
    assert!(cache.quiesce_blocking(WAIT));
    assert_eq!(
        observed(&cache),
        seen_by_thread_read,
        "a reply the page took from the cache was offered back as seen"
    );
    let copy = flat["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["id"] == serde_json::json!(first_reply.0))
        .expect("the held reply");
    assert_eq!(
        copy["observed_ms"],
        serde_json::json!(seen_by_thread_read),
        "a held copy is as new as the read that put it there, not this one"
    );
    assert!(
        flat["observed_ms"].as_i64().expect("the page's version") <= seen_by_thread_read,
        "the page claims every copy is newer than it is"
    );

    // A read-scope caller is answered from the cache too (`#2846`):
    // every thread is held whole by now, so none is read upstream.
    let before = fake.requests("conversations.replies").len();
    in_band(
        &state,
        vibe_talk::auth::Scope::Read,
        SLACK_CH,
        ask(TimelineView::Flat, 50),
    )
    .await;
    let asked: Vec<String> = fake.requests("conversations.replies")[before..]
        .iter()
        .filter_map(|params| params.get("ts").cloned())
        .collect();
    assert!(
        asked.is_empty(),
        "a held thread was read upstream: {asked:?}"
    );

    // Whether the next Flat read took the reply from the cache: a copy that carries the cache's
    // observation of it, where one this read fetched (upstream, or the provider's own memory of
    // the thread) carries the page's.
    let took = |state: &AppState| {
        let state = state.clone();
        let cache = Arc::clone(&cache);
        let first_reply = first_reply.clone();
        async move {
            assert!(cache.quiesce_blocking(WAIT));
            let before = observed(&cache);
            let page = timeline(&state, SLACK_CH, TimelineView::Flat, 50).await;
            let copy = page["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .find(|m| m["id"] == serde_json::json!(first_reply.0))
                .expect("the reply")["observed_ms"]
                .as_i64();
            copy == Some(before)
        }
    };
    // Fifteen minutes on from the thread read, the copy is no longer trusted: as long as Flat's
    // own memory of a thread is.
    clock.advance(11 * MINUTE);
    assert!(
        !took(&state).await,
        "a copy listed sixteen minutes ago was trusted"
    );
    // Read again, the thread is trusted again...
    get(
        &state,
        &format!(
            "/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={held_root}&limit=100"
        ),
    )
    .await;
    clock.advance(MINUTE);
    assert!(
        took(&state).await,
        "the thread read again was not taken from the cache"
    );
    // ...until an offer for the channel is dropped, which may have been an edit.
    cache.mark_suspect(&slack_chan());
    assert!(
        !took(&state).await,
        "a suspect channel's thread was taken from the cache"
    );
}

#[tokio::test]
async fn an_empty_page_claims_nothing_and_a_walk_from_since_claims_its_span() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 0, &clock).await;
    for n in 10..=20 {
        d.fake.seed_at(
            &id(READ_CHANNEL),
            "Ada",
            &format!("message {n}"),
            T0 + n * MINUTE,
        );
    }
    let iso = vibe_talk::clock::iso_from_ms;
    let applied = d.cache.applied_seq();
    let empty = get(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/page?since={}&until={}",
            iso(T0),
            iso(T0 + 5 * MINUTE)
        ),
    )
    .await;
    assert_eq!(empty["messages"], serde_json::json!([]), "{empty}");
    assert_eq!(d.cache.applied_seq(), applied, "nothing was offered");
    assert!(coverage(&d.cache, &read_chan(), &CacheScope::Main).is_empty());

    let since = T0 + 9 * MINUTE;
    let walked = get(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/page?since={}&until={}",
            iso(since),
            iso(T0 + HOUR)
        ),
    )
    .await;
    assert_eq!(walked["has_more"], false, "{walked}");
    assert_eq!(held(&d.cache), 11);
    let newest = T0 + 20 * MINUTE;
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [Interval {
            t0_ms: since,
            // The walk proved [since, min(until, newest + 1)); the writer keeps its claim out of
            // the newest two minutes, which no read of the newest end has settled yet.
            t1_ms: (newest + 1).min(newest - SETTLE_MS),
            listed_ms: clock.now(),
            full_ms: Some(clock.now()),
            complete: true,
            source: Source::Read,
        }]
    );
}

#[tokio::test]
async fn a_before_page_gives_rows_only_and_a_delta_never_claims_but_a_complete_one_deletes() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    // In band: an HTTP step back answers pending and its walk
    // re-lists (`#3204`), and an HTTP catch-up answers the copy
    // dated; rows-only and delta fill are the internal read's.
    let flat = |request: TimelineRequest| {
        in_band(
            &d.state,
            vibe_talk::auth::Scope::Write,
            READ_CHANNEL,
            request,
        )
    };

    let before = flat(TimelineRequest {
        before: Some(d.ids[3].as_str().to_owned()),
        ..ask(TimelineView::Flat, 50)
    })
    .await;
    assert_eq!(before["messages"].as_array().expect("messages").len(), 3);
    assert_eq!(held(&d.cache), 3, "the rows of a step back are kept");
    assert!(
        coverage(&d.cache, &read_chan(), &CacheScope::Flat).is_empty(),
        "and claim nothing"
    );

    clock.advance(MINUTE);
    let newest = flat(ask(TimelineView::Flat, 50)).await;
    let cursor = newest["next_after"]
        .as_str()
        .expect("a forward cursor")
        .to_owned();
    let claimed = coverage(&d.cache, &read_chan(), &CacheScope::Flat);
    assert_eq!(claimed.len(), 1);

    // Upstream, one message is deleted and one written; the bridge's delta says both.
    let gone = d.ids[1].clone();
    d.fake.delete(&gone);
    let written = d
        .fake
        .seed_at(&id(READ_CHANNEL), "Ada", "written since", T0 + 5 * MINUTE);
    d.chat.set_delta(vibe_talk::threads::TimelineDelta {
        more: false,
        complete: true,
        deleted: vec![gone.clone()],
        removed_threads: Vec::new(),
    });
    clock.advance(MINUTE);
    let delta = flat(TimelineRequest {
        after: Some(cursor),
        ..ask(TimelineView::Flat, 50)
    })
    .await;
    assert!(delta["delta"].is_object(), "{delta}");
    assert!(holds(&d.cache, &read_chan(), &written));
    assert!(
        tombstoned(&d.cache, &read_chan(), &gone),
        "the delta's deletion is applied"
    );
    assert!(!holds(&d.cache, &read_chan(), &gone));
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Flat),
        claimed,
        "a delta claims nothing"
    );
}

/// A fresh deployment with a thread in the read-only channel: a root and two replies to it, after
/// eight plain messages.
async fn deployment_with_a_thread(
    clock: &Arc<ManualClock>,
) -> (Deployment, MessageId, Vec<MessageId>) {
    let d = deployment(false, 8, clock).await;
    let root = d.ids[2].clone();
    let replies = (0..2)
        .map(|n| {
            let reply = d.fake.seed_at(
                &id(READ_CHANNEL),
                "Ada",
                &format!("reply {n}"),
                T0 + (10 + n) * MINUTE,
            );
            d.fake.set_reply_to(&reply, &root);
            reply
        })
        .collect();
    (d, root, replies)
}

#[tokio::test]
async fn every_read_site_fills_under_a_write_grant() {
    use vibe_talk::auth::Scope;
    let clock = ManualClock::at(T0 + HOUR);

    // `/count`: the walk's own pages, newest first.
    let d = deployment(false, 10, &clock).await;
    get(&d.state, &format!("/api/v1/channels/{READ_CHANNEL}/count")).await;
    assert_eq!(held(&d.cache), 10);
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main)[0].source,
        Source::Walk
    );

    // `/resolve`: the window it searched.
    let d = deployment(false, 10, &clock).await;
    vibe_talk::ops::resolve(
        &d.state,
        Scope::Write,
        READ_CHANNEL,
        "message 3",
        None,
        None,
        false,
    )
    .await
    .expect("resolved");
    assert_eq!(held(&d.cache), 10);

    // `/page`, the newest page: the newest stretch. The page answers
    // dated at once and its read fills behind it (`#2851`), so the
    // fill lands when the behind read does.
    let d = deployment(false, 10, &clock).await;
    get(
        &d.state,
        &format!("/api/v1/channels/{READ_CHANNEL}/page?limit=5"),
    )
    .await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while held(&d.cache) != 6 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the page read behind the answer never filled"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(held(&d.cache), 6, "the page and the one more it asked for");

    // A message read by id from a thread: that row, listed in its thread.
    let (d, root, replies) = deployment_with_a_thread(&clock).await;
    let uri = format!(
        "/api/v1/channels/{READ_CHANNEL}/messages/{}?thread_id={}",
        replies[1].as_str(),
        root.as_str()
    );
    get(&d.state, &uri).await;
    assert_eq!(held(&d.cache), 1);
    assert_eq!(
        d.cache.memberships(&read_chan(), &replies[1]),
        Read::Served(vec![CacheScope::Thread(root.as_str().to_owned())])
    );

    // A catch-up's refresh of a channel's window: the grant of the caller that claimed it.
    let d = deployment(false, 10, &clock).await;
    vibe_talk::ops::activity(
        &d.state,
        Scope::Write,
        vibe_talk::ops::ActivityRequest::default(),
    )
    .await
    .expect("activity");
    assert_eq!(held(&d.cache), 10);

    // `/messages` itself.
    let d = deployment(false, 10, &clock).await;
    get(
        &d.state,
        &format!("/api/v1/channels/{READ_CHANNEL}/messages"),
    )
    .await;
    assert_eq!(held(&d.cache), 10);
}

#[tokio::test]
async fn an_unarmed_cache_is_filled_by_nothing() {
    let clock = ManualClock::at(T0 + HOUR);
    let dir = TempDir::new("cache-fill-unarmed");
    let (mut state, fake, _store) = testing::state_with_store();
    for n in 0..5 {
        fake.seed_at(&id(READ_CHANNEL), "Ada", &format!("m {n}"), T0 + n * MINUTE);
    }
    state.replace_chat(Arc::new(TimelineChat::new(fake.clone())));
    let cache = testing::install_message_cache(&state, dir.path(), clock.clone());
    state.refresh_routes();
    for uri in [
        format!("/api/v1/channels/{READ_CHANNEL}/messages"),
        format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main"),
        format!("/api/v1/channels/{READ_CHANNEL}/page"),
        format!("/api/v1/channels/{READ_CHANNEL}/count"),
    ] {
        get(&state, &uri).await;
    }
    // The page's behind read too, or nothing below is judged on it.
    filled(&state).await;
    assert!(cache.quiesce_blocking(WAIT));
    // Each read was left out, and nothing reached the writer at all (`#1533
    // vibe-talk-record-completeness`): before arming this is the startup window, whose
    // reads the arming verification and relist re-read, so no drop is recorded — recording
    // one marked every channel read at startup, on every restart.
    assert!(
        cache.last_drop_ms(&read_chan()).is_none(),
        "the startup window recorded a drop"
    );
    let counts = cache.counts().served().expect("counts");
    assert_eq!(
        (counts.messages, counts.channels, counts.intervals),
        (0, 0, 0),
        "nothing was written"
    );
    assert_eq!(cache.stats().rows_written, 0);
    assert_eq!(held(&cache), 0);
}

#[tokio::test]
async fn a_deletion_pushed_while_the_sink_is_unarmed_still_takes_the_message_out_of_the_file() {
    let clock = ManualClock::at(T0 + HOUR);
    let dir = TempDir::new("cache-fill-unarmed-deletion");
    let ids = {
        let u = upstream(true, 5);
        let state = testing::with_message_cache(u.state, dir.path(), clock.clone()).await;
        get(&state, &flat_page()).await;
        let cache = state.message_cache.cache().expect("installed");
        assert_eq!(held(&cache), 5);
        close(&state, cache);
        u.ids
    };

    // A start whose channel list could not be put together: the sink is never armed.
    let u = upstream(true, 5);
    let cache = testing::install_message_cache(&u.state, dir.path(), clock.clone());
    u.state.refresh_routes();
    assert!(!u.state.message_cache.is_armed());
    clock.advance(MINUTE);
    let publish = |kind, message: Message| {
        assert!(u.state.live.publish_ingested(
            format!("e-{}", message.id.as_str()),
            kind,
            false,
            &id(READ_CHANNEL),
            message,
        ));
    };
    // A deletion of a message the file holds takes it out; one of a message it never held writes
    // nothing; an edit is not written.
    let gone = u.fake.message(&ids[1]).expect("seeded");
    publish(vibe_talk::live::LiveKind::Delete, gone);
    publish(
        vibe_talk::live::LiveKind::Delete,
        message(READ_CHANNEL, T0 + 30 * MINUTE, "never held"),
    );
    publish(
        vibe_talk::live::LiveKind::Update,
        said(&u.fake, &ids[3], "edited upstream"),
    );
    assert!(cache.quiesce_blocking(WAIT));
    let counts = cache.counts().served().expect("counts");
    assert_eq!((counts.messages, counts.tombstones), (4, 1));
    close(&u.state, cache);

    // The next start is armed: the deleted message is not there to serve, and the edit was left
    // for a read to bring.
    let u = upstream(true, 5);
    let state = testing::with_message_cache(u.state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert!(tombstoned(&cache, &read_chan(), &ids[1]));
    assert!(!holds(&cache, &read_chan(), &ids[1]));
    assert_eq!(
        cached(&cache, &read_chan(), &ids[3]).message.content,
        "message 3"
    );
}

// ---- changes from the live feed, and posts ------------------------------------------------------

use vibe_talk::testing::HeldRead;

fn flat_page() -> String {
    format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=flat&limit=50")
}

/// Push one change through the adapter route, as a bridge's adapter does.
async fn ingest(state: &AppState, event: Value) -> StatusCode {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/live/events")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {INGEST_TOKEN}"))
        .body(Body::from(event.to_string()))
        .expect("request");
    vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers")
        .status()
}

fn pushed(event_id: &str, kind: &str, message: &Message) -> Value {
    serde_json::json!({
        "event_id": event_id,
        "historical": false,
        "kind": kind,
        "message": message,
    })
}

fn pushed_deletion(event_id: &str, message: &MessageId) -> Value {
    serde_json::json!({
        "event_id": event_id,
        "historical": false,
        "kind": "delete",
        "channel_id": READ_CHANNEL,
        "message_id": message,
    })
}

/// `message` as the fake holds it, with `content` instead of its own.
fn saying(d: &Deployment, message: &MessageId, content: &str) -> Message {
    said(&d.fake, message, content)
}

fn said(fake: &FakeDiscord, message: &MessageId, content: &str) -> Message {
    Message {
        content: content.to_owned(),
        ..fake.message(message).expect("the fake holds it")
    }
}

fn cached(
    cache: &MessageCache,
    chan: &ChanKey,
    message: &MessageId,
) -> vibe_talk::cache::CachedMessage {
    assert!(cache.quiesce_blocking(WAIT));
    cache
        .message(chan, message)
        .served()
        .flatten()
        .expect("the cache holds it")
}

#[tokio::test]
async fn a_pushed_edit_and_a_pushed_deletion_reach_the_cache() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    get(&d.state, &flat_page()).await;
    assert_eq!(held(&d.cache), 5);

    clock.advance(MINUTE);
    let (edited, gone) = (d.ids[3].clone(), d.ids[1].clone());
    let edit = saying(&d, &edited, "message 3, edited upstream");
    assert_eq!(
        ingest(&d.state, pushed("e1", "update", &edit)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ingest(&d.state, pushed_deletion("e2", &gone)).await,
        StatusCode::ACCEPTED
    );
    let now = cached(&d.cache, &read_chan(), &edited);
    assert_eq!(now.message.content, "message 3, edited upstream");
    assert_eq!(now.observed_ms, clock.now(), "observed when it was pushed");
    assert!(tombstoned(&d.cache, &read_chan(), &gone));
    assert!(!holds(&d.cache, &read_chan(), &gone));
    assert_eq!(held(&d.cache), 4);
    // Neither claimed anything: the coverage is the read's.
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Flat)[0].listed_ms,
        T0 + HOUR
    );
}

#[tokio::test]
async fn a_deletion_pushed_while_a_read_is_in_flight_is_not_undone_by_that_read() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    get(&d.state, &flat_page()).await;
    let gone = d.ids[2].clone();
    assert!(holds(&d.cache, &read_chan(), &gone));

    // A read begins, and takes the channel as it stands, the message still in it...
    // In band: untagged HTTP would answer the copy at once and read
    // behind it, so the page that carried the message is this read's.
    clock.advance(MINUTE);
    let HeldRead { entered, release } = d.chat.hold_next_timeline();
    let reader = d.state.clone();
    let read =
        tokio::spawn(async move { timeline(&reader, READ_CHANNEL, TimelineView::Flat, 50).await });
    entered.await.expect("the read reached the provider");
    // ...and while it is on its way back, the deletion is pushed.
    clock.advance(MINUTE);
    assert_eq!(
        ingest(&d.state, pushed_deletion("e1", &gone)).await,
        StatusCode::ACCEPTED
    );
    assert!(tombstoned(&d.cache, &read_chan(), &gone));
    // Time passes before the read hands its answer back, as it does on a real server: a fill that
    // took its time when the read returned, rather than when it began, would now be later than
    // the deletion, and bring the message back.
    clock.advance(MINUTE);
    drop(release);
    let page = read.await.expect("the read finished");
    assert!(
        page["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .any(|m| m["id"] == gone.as_str()),
        "the read's answer still carried the message: {page}"
    );
    assert!(
        tombstoned(&d.cache, &read_chan(), &gone),
        "a read that began before the deletion does not bring the message back"
    );
    assert!(!holds(&d.cache, &read_chan(), &gone));
}

#[tokio::test]
async fn a_stale_bridge_snapshot_does_not_revert_a_later_push() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    get(&d.state, &flat_page()).await;

    clock.advance(10 * MINUTE);
    let (edited, gone) = (d.ids[3].clone(), d.ids[1].clone());
    let pushed_at = clock.now();
    let edit = saying(&d, &edited, "message 3, edited upstream");
    assert_eq!(
        ingest(&d.state, pushed("e1", "update", &edit)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ingest(&d.state, pushed_deletion("e2", &gone)).await,
        StatusCode::ACCEPTED
    );

    // A read that starts after both pushes, answered from a copy the bridge took before them.
    clock.advance(MINUTE);
    d.chat
        .set_as_of(Some(vibe_talk::clock::iso_from_ms(pushed_at - 5 * MINUTE)));
    let page = timeline(&d.state, READ_CHANNEL, TimelineView::Flat, 50).await;
    assert_eq!(page["messages"].as_array().expect("messages").len(), 5);
    assert_eq!(
        cached(&d.cache, &read_chan(), &edited).message.content,
        "message 3, edited upstream",
        "the older copy's text does not come back"
    );
    assert!(
        tombstoned(&d.cache, &read_chan(), &gone),
        "nor does the deleted message"
    );
    assert!(!holds(&d.cache, &read_chan(), &gone));
}

/// A bridge configured with `recent_view = "flat"`, as the real client is: its recent read answers
/// from the copy of the channel the bridge keeps, dated by `as_of`, and `fetch_recent` is that same
/// read with the date dropped. A test can freeze the copy as it stood.
struct CopyKeepingBridge {
    inner: Arc<TimelineChat>,
    copy: std::sync::Mutex<Option<(Vec<Message>, String)>>,
}

#[async_trait::async_trait]
impl vibe_talk::chat::ChatClient for CopyKeepingBridge {
    fn provider_name(&self) -> &str {
        self.inner.provider_name()
    }

    fn supports_threading(&self) -> bool {
        true
    }

    async fn identity(&self) -> Result<vibe_talk::chat::ChatIdentity, vibe_talk::chat::ChatError> {
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, vibe_talk::chat::ChatError> {
        self.inner.fetch_page(channel, limit, before, after).await
    }

    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, vibe_talk::chat::ChatError> {
        Ok(self.fetch_recent_dated(channel, limit).await?.messages)
    }

    async fn fetch_recent_dated(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<vibe_talk::chat::RecentRead, vibe_talk::chat::ChatError> {
        let copy = self.copy.lock().expect("copy").clone();
        match copy {
            Some((messages, as_of)) => Ok(vibe_talk::chat::RecentRead {
                messages,
                as_of: Some(as_of),
                exhausted: false,
                notice: None,
            }),
            None => self.inner.fetch_recent_dated(channel, limit).await,
        }
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, vibe_talk::chat::ChatError> {
        self.inner.fetch_timeline(channel, request).await
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, vibe_talk::chat::ChatError> {
        self.inner.post_message(channel, content, reply_to).await
    }
}

#[tokio::test]
async fn a_recent_read_from_a_stale_bridge_copy_does_not_revert_a_later_push() {
    // Through `find_message` (`ops::resolve`), and through the live poller's first read.
    for via_poller in [false, true] {
        let clock = ManualClock::at(T0 + HOUR);
        let text = testing::config_toml().replace(
            "[discord]",
            "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"\n\
             recent_view = \"flat\"",
        );
        let text = format!("{text}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n");
        let (mut state, fake, _store) = testing::state_with_store_from_toml(&text);
        let ids: Vec<MessageId> = (0..5)
            .map(|n| {
                fake.seed_at(
                    &id(READ_CHANNEL),
                    "Ada",
                    &format!("message {n}"),
                    T0 + n * MINUTE,
                )
            })
            .collect();
        let bridge = Arc::new(CopyKeepingBridge {
            inner: Arc::new(TimelineChat::new(fake.clone())),
            copy: std::sync::Mutex::new(None),
        });
        state.replace_chat(bridge.clone());
        let dir = TempDir::new("cache-fill-stale-copy");
        let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
        let cache = state.message_cache.cache().expect("installed");
        get(&state, &flat_page()).await;
        assert_eq!(held(&cache), 5);

        // The bridge takes its copy now; then an edit and a deletion are pushed.
        let copy = vibe_talk::chat::ChatClient::fetch_recent(fake.as_ref(), &id(READ_CHANNEL), 50)
            .await
            .expect("read");
        let copied_at = clock.now();
        clock.advance(10 * MINUTE);
        let (edited, gone) = (ids[3].clone(), ids[1].clone());
        let edit = said(&fake, &edited, "message 3, edited upstream");
        assert_eq!(
            ingest(&state, pushed("e1", "update", &edit)).await,
            StatusCode::ACCEPTED
        );
        assert_eq!(
            ingest(&state, pushed_deletion("e2", &gone)).await,
            StatusCode::ACCEPTED
        );

        // A write-scope read that starts after both pushes, answered from the older copy.
        clock.advance(MINUTE);
        *bridge.copy.lock().expect("copy") = Some((copy, vibe_talk::clock::iso_from_ms(copied_at)));
        if via_poller {
            let mut cursor = None;
            poll_once(
                state.chat.as_ref(),
                &state.live,
                &id(READ_CHANNEL),
                50,
                &mut cursor,
            )
            .await
            .expect("seeded");
        } else {
            vibe_talk::ops::resolve(
                &state,
                vibe_talk::auth::Scope::Write,
                READ_CHANNEL,
                "message",
                None,
                None,
                false,
            )
            .await
            .expect("resolved");
        }
        assert_eq!(
            cached(&cache, &read_chan(), &edited).message.content,
            "message 3, edited upstream",
            "via the poller {via_poller}: the older copy's text does not come back"
        );
        assert!(
            tombstoned(&cache, &read_chan(), &gone),
            "via the poller {via_poller}: nor does the deleted message"
        );
        assert!(!holds(&cache, &read_chan(), &gone));
    }
}

#[tokio::test]
async fn a_pushed_creation_is_a_possible_snippet_until_a_read_and_a_pushed_snippet_never_overwrites_one(
) {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;

    // Written upstream with a long body; the live event carries only the start of it.
    let full = "a long body that the live event cut short";
    let created = d
        .fake
        .seed_at(&id(READ_CHANNEL), "Ada", full, T0 + 5 * MINUTE);
    let snippet = saying(&d, &created, "a long body…");
    assert_eq!(
        ingest(&d.state, pushed("e1", "create", &snippet)).await,
        StatusCode::ACCEPTED
    );
    let first = cached(&d.cache, &read_chan(), &created);
    assert_eq!(first.message.content, "a long body…");
    assert!(first.content_partial, "a pushed creation may be a snippet");

    // A read that started no later lists it: that changes nothing, since it may be of a version
    // before an edit the push brought.
    get(&d.state, &flat_page()).await;
    let tied = cached(&d.cache, &read_chan(), &created);
    assert_eq!(tied.message.content, "a long body…");
    assert!(tied.content_partial);

    // A read begun after the push lists it: its text replaces the snippet.
    clock.advance(1);
    get(&d.state, &flat_page()).await;
    let listed = cached(&d.cache, &read_chan(), &created);
    assert_eq!(listed.message.content, full);
    assert!(!listed.content_partial);

    // A pushed edit that is only the start of the text a read brought changes nothing.
    clock.advance(MINUTE);
    let cut = saying(&d, &d.ids[2], "message…");
    assert_eq!(
        ingest(&d.state, pushed("e2", "update", &cut)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        cached(&d.cache, &read_chan(), &d.ids[2]).message.content,
        "message 2"
    );
}

#[tokio::test]
async fn a_message_this_server_posts_is_written_to_the_cache() {
    // The fake mints the first message posted to it the id below, from 2022: the cache's clock is
    // put an hour after it, so the post is inside the cache's age limit.
    let posted_at = MessageId("1000000000000000001".to_owned())
        .created_at_ms()
        .expect("a snowflake");
    let clock = ManualClock::at(posted_at + HOUR);
    let d = deployment(false, 0, &clock).await;
    let (_channel, first, parts) =
        vibe_talk::ops::reply(&d.state, WRITE_CHANNEL, "posted by this server", None)
            .await
            .expect("posted");
    assert_eq!(parts.len(), 1);
    assert_eq!(first.id.as_str(), "1000000000000000001");
    let chan = ChanKey::new(LEGACY, WRITE_CHANNEL);
    let post = cached(&d.cache, &chan, &first.id);
    assert_eq!(post.message.content, "posted by this server");
    assert!(
        !post.content_partial,
        "what a provider answers a post with is the whole message"
    );
    assert_eq!(
        d.cache.memberships(&chan, &first.id),
        Read::Served(vec![CacheScope::Main])
    );
    // A post proves nothing about the rest of the channel.
    assert!(coverage(&d.cache, &chan, &CacheScope::Main).is_empty());
}

#[tokio::test]
async fn a_pushed_change_landing_after_a_pushed_deletion_never_brings_the_message_back() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    get(&d.state, &flat_page()).await;
    let gone = d.ids[2].clone();
    let stale = d.fake.message(&gone).expect("held");
    clock.advance(MINUTE);
    d.fake.delete(&gone);
    assert_eq!(
        ingest(&d.state, pushed_deletion("e1", &gone)).await,
        StatusCode::ACCEPTED
    );
    assert!(tombstoned(&d.cache, &read_chan(), &gone));

    // Later: an adapter's retry of an earlier edit, and a creation that raced the deletion.
    clock.advance(1_000);
    for (event, kind) in [("e0-retried", "update"), ("e0-raced", "create")] {
        assert_eq!(
            ingest(&d.state, pushed(event, kind, &stale)).await,
            StatusCode::ACCEPTED
        );
        assert!(
            tombstoned(&d.cache, &read_chan(), &gone),
            "a pushed {kind} does not bring a deleted message back"
        );
        assert!(!holds(&d.cache, &read_chan(), &gone));
    }
}

// ---- the live poller ----------------------------------------------------------------------------

use vibe_talk::live::{poll_once, Tick};

/// The provider as the live poller reads it: the next walk forward (a read `after` a cursor) takes
/// its answer from the channel as it stands, then waits until the test lets it go.
struct HeldWalk {
    fake: Arc<FakeDiscord>,
    gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

impl HeldWalk {
    fn holding(fake: &Arc<FakeDiscord>) -> (Arc<Self>, HeldRead) {
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let walk = Arc::new(Self {
            fake: fake.clone(),
            gate: std::sync::Mutex::new(Some((entered_tx, release_rx))),
        });
        (walk, HeldRead { entered, release })
    }
}

#[async_trait::async_trait]
impl vibe_talk::chat::ChatClient for HeldWalk {
    fn provider_name(&self) -> &str {
        vibe_talk::chat::ChatClient::provider_name(self.fake.as_ref())
    }

    async fn identity(&self) -> Result<vibe_talk::chat::ChatIdentity, vibe_talk::chat::ChatError> {
        vibe_talk::chat::ChatClient::identity(self.fake.as_ref()).await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, vibe_talk::chat::ChatError> {
        let answer = vibe_talk::chat::ChatClient::fetch_page(
            self.fake.as_ref(),
            channel,
            limit,
            before,
            after,
        )
        .await;
        let gate = if after.is_some() {
            self.gate.lock().expect("gate").take()
        } else {
            None
        };
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.await;
        }
        answer
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, vibe_talk::chat::ChatError> {
        vibe_talk::chat::ChatClient::post_message(self.fake.as_ref(), channel, content, reply_to)
            .await
    }
}

#[tokio::test]
async fn a_pollers_publish_never_undoes_an_edit_or_a_deletion_learned_while_its_read_was_out() {
    // An edit a later read saw, on Discord's own API; a deletion pushed, on a bridge.
    for bridge in [false, true] {
        let clock = ManualClock::at(T0 + HOUR);
        let d = deployment(bridge, 5, &clock).await;
        let fresh = d
            .fake
            .seed_at(&id(READ_CHANNEL), "Ada", "tpyo", T0 + 30 * MINUTE);
        let (walk, HeldRead { entered, release }) = HeldWalk::holding(&d.fake);
        let mut cursor = Some(d.ids[4].numeric().expect("a snowflake"));
        let hub = Arc::clone(&d.state.live);
        let poll = tokio::spawn(async move {
            poll_once(walk.as_ref(), &hub, &id(READ_CHANNEL), 50, &mut cursor)
                .await
                .map(|tick| tick.published)
        });
        entered.await.expect("the walk reached the provider");

        // While the walk's page is on its way back, the cache learns the message changed.
        clock.advance(MINUTE);
        if bridge {
            d.fake.delete(&fresh);
            assert_eq!(
                ingest(&d.state, pushed_deletion("e1", &fresh)).await,
                StatusCode::ACCEPTED
            );
            assert!(tombstoned(&d.cache, &read_chan(), &fresh));
        } else {
            d.fake.edit(&fresh, "typo fixed");
            // In band: a decoupled HTTP read's behind page publishes
            // what it brought by live event, and the hub would then
            // not count the walk's publish below as news at all.
            timeline(&d.state, READ_CHANNEL, TimelineView::Main, 50).await;
            assert_eq!(
                cached(&d.cache, &read_chan(), &fresh).message.content,
                "typo fixed"
            );
        }

        // The walk comes back later still, and publishes the message as it read it — unless the
        // live feed has published its deletion meanwhile, which the hub remembers: a deleted
        // message is not news again (`#452 slack-live-ingest`).
        clock.advance(MINUTE);
        drop(release);
        assert_eq!(
            poll.await.expect("joined").expect("polled"),
            usize::from(!bridge)
        );
        if bridge {
            assert!(
                tombstoned(&d.cache, &read_chan(), &fresh),
                "the deletion stands"
            );
            assert!(!holds(&d.cache, &read_chan(), &fresh));
        } else {
            assert_eq!(
                cached(&d.cache, &read_chan(), &fresh).message.content,
                "typo fixed",
                "the edit stands"
            );
        }
    }
}

#[tokio::test]
async fn the_poller_claims_what_it_walked_only_when_its_page_bound_did_not_stop_it() {
    let clock = ManualClock::at(T0 + HOUR);
    // Discord's own API, ten messages a minute apart from T0.
    let d = deployment(false, 10, &clock).await;
    let channel = id(READ_CHANNEL);
    let mut cursor = None;

    // The seeding read: fifty asked, ten returned, and still no word on where the channel starts.
    let seeded = poll_once(d.fake.as_ref(), &d.state.live, &channel, 50, &mut cursor)
        .await
        .expect("seeded");
    assert_eq!(seeded, Tick::default(), "the seed publishes nothing");
    assert_eq!(held(&d.cache), 10);
    let seed = Interval {
        t0_ms: T0,
        t1_ms: T0 + 9 * MINUTE - SETTLE_MS,
        listed_ms: clock.now(),
        full_ms: Some(clock.now()),
        complete: true,
        source: Source::Read,
    };
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [seed],
        "from its oldest row, never from the channel's start"
    );

    // Three written since; one page, shorter than asked: the walk ran out of messages.
    for n in 10..13 {
        d.fake
            .seed_at(&channel, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    clock.advance(MINUTE);
    let walked_at = clock.now();
    let tick = poll_once(d.fake.as_ref(), &d.state.live, &channel, 5, &mut cursor)
        .await
        .expect("polled");
    assert_eq!(
        tick,
        Tick {
            published: 3,
            backlog: false,
            replies_behind: false,
            changed: 0,
        }
    );
    assert_eq!(held(&d.cache), 13);
    let walk = Interval {
        // After the cursor, which was the newest message the seed saw.
        t0_ms: T0 + 9 * MINUTE + 1,
        t1_ms: T0 + 12 * MINUTE - SETTLE_MS,
        listed_ms: walked_at,
        full_ms: Some(walked_at),
        complete: true,
        source: Source::Poll,
    };
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [seed, walk]
    );
    let head = d
        .cache
        .head(&read_chan(), &CacheScope::Main)
        .served()
        .flatten()
        .expect("a head");
    assert_eq!(
        head.head_ms,
        T0 + 12 * MINUTE,
        "the walk reached the newest end"
    );
    // What the walk published reached the cache as pushes too; the walk's listing confirmed them.
    assert!(
        !cached(
            &d.cache,
            &read_chan(),
            &MessageId::at_time_ms(T0 + 11 * MINUTE)
        )
        .content_partial
    );

    // Twenty more, and pages of two: the page bound stops the walk after eight.
    for n in 13..33 {
        d.fake
            .seed_at(&channel, "Ada", &format!("message {n}"), T0 + n * MINUTE);
    }
    clock.advance(MINUTE);
    let tick = poll_once(d.fake.as_ref(), &d.state.live, &channel, 2, &mut cursor)
        .await
        .expect("polled");
    assert_eq!(
        tick,
        Tick {
            published: 8,
            backlog: true,
            replies_behind: false,
            changed: 0,
        }
    );
    assert_eq!(held(&d.cache), 21, "what it read is kept");
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [seed, walk],
        "a walk its page bound stopped claims nothing"
    );

    // The next tick runs out of messages again, and claims what it walked.
    clock.advance(MINUTE);
    let caught_up_at = clock.now();
    let tick = poll_once(d.fake.as_ref(), &d.state.live, &channel, 50, &mut cursor)
        .await
        .expect("polled");
    assert_eq!(
        tick,
        Tick {
            published: 12,
            backlog: false,
            replies_behind: false,
            changed: 0,
        }
    );
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [
            seed,
            walk,
            Interval {
                t0_ms: T0 + 20 * MINUTE + 1,
                t1_ms: T0 + 32 * MINUTE - SETTLE_MS,
                listed_ms: caught_up_at,
                full_ms: Some(caught_up_at),
                complete: true,
                source: Source::Poll,
            }
        ]
    );
}

// ---- the store's summaries follow what the cache learns -----------------------------------------

/// The summaries of a test of edits and deletions, all of messages in the read-only channel.
struct Filed {
    /// The edited message's summary of its old text, of its new text, and of its old text under
    /// an older policy.
    edited_old: SummaryKey,
    edited_new: SummaryKey,
    edited_older_policy: SummaryKey,
    /// The thread sentence of the edited message's thread: filed under a key of its own.
    sentence: SummaryKey,
    /// Two summaries of the message deleted by a push, and one of the message whose absence from
    /// a later read deletes it.
    deleted: [SummaryKey; 2],
    absent: SummaryKey,
    /// A message nothing happens to.
    untouched: SummaryKey,
}

async fn file_for(state: &AppState, store: &FakeStore, ids: &[MessageId]) -> Filed {
    let key = |n: usize, text: &str| summary(state, READ_CHANNEL, ids[n].as_str(), text);
    let filed = Filed {
        edited_old: key(3, "message 3"),
        edited_new: key(3, "message 3, edited upstream"),
        edited_older_policy: SummaryKey {
            version: "v2-an-older-policy".to_owned(),
            ..key(3, "message 3")
        },
        sentence: SummaryKey {
            message: MessageId(format!("thread-sentence:{}", ids[3].as_str())),
            content_hash: 0,
            ..key(3, "")
        },
        deleted: [key(1, "message 1"), key(1, "message 1, as it was once")],
        absent: key(4, "message 4"),
        untouched: key(5, "message 5"),
    };
    file_summaries(
        store,
        &[
            &filed.edited_old,
            &filed.edited_new,
            &filed.edited_older_policy,
            &filed.sentence,
            &filed.deleted[0],
            &filed.deleted[1],
            &filed.absent,
            &filed.untouched,
        ],
    )
    .await;
    filed
}

/// Upstream, message 3 is edited, message 1 deleted (and the adapter pushes both), and message 4
/// deleted silently; then the channel is read again, late enough to settle what it lacks.
async fn edit_and_delete(
    state: &AppState,
    fake: &FakeDiscord,
    ids: &[MessageId],
    clock: &ManualClock,
) {
    clock.advance(MINUTE);
    fake.edit(&ids[3], "message 3, edited upstream");
    let edit = said(fake, &ids[3], "message 3, edited upstream");
    assert_eq!(
        ingest(state, pushed("e1", "update", &edit)).await,
        StatusCode::ACCEPTED
    );
    fake.delete(&ids[1]);
    assert_eq!(
        ingest(state, pushed_deletion("e2", &ids[1])).await,
        StatusCode::ACCEPTED
    );
    fake.delete(&ids[4]);
    clock.advance(15 * MINUTE);
    get(state, &flat_page()).await;
}

#[tokio::test]
async fn an_edit_or_a_deletion_forgets_only_that_messages_summaries_of_other_text() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 10, &clock).await;
    get(&d.state, &flat_page()).await;
    let filed = file_for(&d.state, &d.store, &d.ids).await;

    edit_and_delete(&d.state, &d.fake, &d.ids, &clock).await;
    assert!(
        tombstoned(&d.cache, &read_chan(), &d.ids[4]),
        "the read saw it gone"
    );
    settled(&d.state).await;

    assert!(
        !kept(&d.store, &filed.edited_old).await,
        "a summary of words it no longer says"
    );
    assert!(
        kept(&d.store, &filed.edited_new).await,
        "a summary of what it says now"
    );
    assert!(
        kept(&d.store, &filed.edited_older_policy).await,
        "another policy's entries are the startup sweep's"
    );
    assert!(
        kept(&d.store, &filed.sentence).await,
        "a thread sentence is not the message's"
    );
    for key in &filed.deleted {
        assert!(
            !kept(&d.store, key).await,
            "every summary of a deleted message"
        );
    }
    assert!(
        !kept(&d.store, &filed.absent).await,
        "deleted, as a read found"
    );
    assert!(kept(&d.store, &filed.untouched).await);
}

#[tokio::test]
async fn with_the_cache_off_no_summary_is_deleted() {
    let clock = ManualClock::at(T0 + HOUR);
    let up = upstream(true, 10);
    assert!(
        up.state.message_cache.cache().is_none(),
        "no cache, as a server ships"
    );
    get(&up.state, &flat_page()).await;
    let filed = file_for(&up.state, &up.store, &up.ids).await;

    edit_and_delete(&up.state, &up.fake, &up.ids, &clock).await;
    settled(&up.state).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    for key in [
        &filed.edited_old,
        &filed.edited_new,
        &filed.edited_older_policy,
        &filed.sentence,
        &filed.deleted[0],
        &filed.deleted[1],
        &filed.absent,
        &filed.untouched,
    ] {
        assert!(kept(&up.store, key).await, "{key:?}");
    }
}

#[tokio::test]
async fn the_sweep_forgets_nothing_of_a_channel_whose_provider_key_vanished_with_it() {
    let clock = ManualClock::at(T0 + HOUR);
    for cache_on in [true, false] {
        let dir = TempDir::new("cache-sweep-summaries");
        {
            let (state, _fake) = keyed_deployment("first");
            let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
            let cache = state.message_cache.cache().expect("installed");
            offer_rows(&cache, "first", READ_CHANNEL, 3, clock.now());
            offer_rows(&cache, "first", WRITE_CHANNEL, 4, clock.now());
            close(&state, cache);
        }
        // The next start: the provider key renamed, and the writable channel gone from the file.
        let (state, _fake, store) = keyed_deployment_of("second", false);
        let renamed = summary(&state, READ_CHANNEL, "1000000000000000001", "row 1");
        let removed = summary(&state, WRITE_CHANNEL, "1000000000000000002", "row 2");
        let name = thread_name(WRITE_CHANNEL);
        file_summaries(&store, &[&renamed, &removed, &name]).await;
        let state = if cache_on {
            testing::with_message_cache(state, dir.path(), clock.clone()).await
        } else {
            // A server with the cache off starts as `main` does, and opens none.
            let (added, hidden) = state.restore_channel_lists().await;
            assert!(added.is_ok() && hidden.is_ok());
            state.refresh_routes();
            state
        };
        settled(&state).await;
        assert!(
            kept(&store, &renamed).await,
            "cache {cache_on}: the same channel, still listed under the new key"
        );
        // The removed channel's rows sit under the vanished key, not the new one: the guard
        // (`#1070 cache-account-mismatch-guard`) keeps them, so the sweep erases nothing and
        // the summaries task forgets nothing either. A channel removed while its own key
        // stays named is still swept and forgotten, as
        // `a_channel_taken_out_of_the_configuration_is_swept_at_the_next_start` holds.
        assert!(
            kept(&store, &removed).await,
            "cache {cache_on}: a channel whose provider key vanished with it is kept whole"
        );
        assert!(
            kept(&store, &name).await,
            "cache {cache_on}: thread names stay"
        );
        if let Some(cache) = state.message_cache.cache() {
            assert_eq!(held(&cache), 7);
        }
    }
}

// ---- a read that began before a deletion, landing after a read that began after it -------------

/// A request with `token`, for the reads a test makes only to see what the shadow counts.
async fn call_as(state: &AppState, uri: &str, token: &str) -> StatusCode {
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("the router answers")
        .status()
}

/// What the shadow has counted for one consumer, once every evaluation is counted.
async fn shadow_of(state: &AppState, consumer: &str) -> vibe_talk::cache::shadow::ConsumerCounts {
    assert!(state.message_cache.shadow_settled(WAIT).await);
    state
        .message_cache
        .shadow_counts()
        .into_iter()
        .find(|counts| counts.consumer == consumer)
        .expect("a consumer the shadow counts")
}

/// Whether some complete claim of the read channel's `main` holds the instant `at_ms`.
fn proven(cache: &MessageCache, at_ms: i64) -> bool {
    coverage(cache, &read_chan(), &CacheScope::Main)
        .iter()
        .any(|claim| claim.complete && claim.t0_ms <= at_ms && at_ms < claim.t1_ms)
}

/// On a cache that never held the message (a fresh one, as after an erase), a `/messages` read that
/// began before an older message was deleted lands after a `/timeline` read that began after the
/// deletion and proved that stretch of the channel without it. The earlier read must not put the
/// message back: its absence from the later listing is a deletion, whether or not the file held it.
#[tokio::test]
async fn a_read_that_began_before_a_deletion_never_puts_back_a_message_a_later_listing_proved_gone()
{
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 20, &clock).await;
    let HeldRead { entered, release } = d.chat.hold_next_recent();
    let slow = {
        let state = d.state.clone();
        tokio::spawn(async move {
            call(
                &state,
                "GET",
                &format!("/api/v1/channels/{READ_CHANNEL}/messages?limit=50"),
            )
            .await
            .0
        })
    };
    entered.await.expect("the slow read took its answer");

    clock.advance(MINUTE);
    let gone = d.ids[5].clone();
    d.fake.delete(&gone);
    get(
        &d.state,
        &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50"),
    )
    .await;
    assert!(!holds(&d.cache, &read_chan(), &gone));
    assert!(
        proven(&d.cache, T0 + 5 * MINUTE),
        "the later read proved the stretch"
    );

    clock.advance(MINUTE);
    drop(release);
    assert_eq!(slow.await.expect("joined"), StatusCode::OK);
    assert!(
        !holds(&d.cache, &read_chan(), &gone),
        "a message deleted before the later read began is in the file again"
    );
    assert!(
        tombstoned(&d.cache, &read_chan(), &gone),
        "its absence is a deletion"
    );
    assert!(
        holds(&d.cache, &read_chan(), &d.ids[6]),
        "the rest of the slow read landed"
    );
}

/// The same race through the live poller: its walk forward takes a burst that includes a message,
/// the message is deleted and a write-scope read lists the channel without it, and only then does
/// the walk publish what it read. The cache must not hold the deleted message, nor count it as one
/// it would serve by id.
#[tokio::test]
async fn a_pollers_publish_never_inserts_a_message_a_later_listing_proved_gone() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 5, &clock).await;
    let mut cursor = None;
    poll_once(
        d.state.chat.as_ref(),
        &d.state.live,
        &id(READ_CHANNEL),
        50,
        &mut cursor,
    )
    .await
    .expect("the first read seeds the cursor");

    // A burst: one message that will be deleted, then more, past the unsettled band.
    let doomed = d
        .fake
        .seed_at(&id(READ_CHANNEL), "Ada", "doomed words", T0 + 5 * MINUTE);
    for n in 6..20 {
        d.fake.seed_at(
            &id(READ_CHANNEL),
            "Ada",
            &format!("message {n}"),
            T0 + n * MINUTE,
        );
    }
    clock.advance(MINUTE);
    let (walk, HeldRead { entered, release }) = HeldWalk::holding(&d.fake);
    let hub = Arc::clone(&d.state.live);
    let poll = tokio::spawn(async move {
        poll_once(walk.as_ref(), &hub, &id(READ_CHANNEL), 50, &mut cursor)
            .await
            .map(|tick| tick.published)
    });
    entered.await.expect("the walk took its page");

    // While the walk's page is on its way back, the message is deleted and a read lists without it.
    // In band: a decoupled HTTP read's behind page publishes what it
    // brought, and the walk's publish below would no longer be news.
    clock.advance(MINUTE);
    d.fake.delete(&doomed);
    timeline(&d.state, READ_CHANNEL, TimelineView::Main, 50).await;
    assert!(!holds(&d.cache, &read_chan(), &doomed));
    assert!(
        proven(&d.cache, T0 + 5 * MINUTE),
        "the read proved the stretch"
    );

    clock.advance(MINUTE);
    drop(release);
    assert_eq!(poll.await.expect("joined").expect("polled"), 15);
    assert!(
        !holds(&d.cache, &read_chan(), &doomed),
        "the poller's publish put a message a later listing proved gone into the file"
    );

    // Upstream no longer has it, and the cache must not count it as one it would serve.
    clock.advance(5_000);
    let status = call_as(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            doomed.as_str()
        ),
        testing::READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let counted = shadow_of(&d.state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows),
        (0, 0),
        "{counted:?}"
    );
}

/// The newest page of the read channel's `main`, and what the shadow counts of it, at read scope.
/// In band: untagged HTTP answers the copy dated (`#3204`), so the
/// shadow's comparison with upstream is the internal read's.
async fn fallback_of(state: &AppState) -> vibe_talk::cache::shadow::ConsumerCounts {
    in_band(
        state,
        vibe_talk::auth::Scope::Read,
        READ_CHANNEL,
        ask(TimelineView::Main, 10),
    )
    .await;
    shadow_of(state, "timeline_fallback").await
}

fn head_of(cache: &MessageCache) -> vibe_talk::cache::coverage::Head {
    assert!(cache.quiesce_blocking(WAIT));
    cache
        .head(&read_chan(), &CacheScope::Main)
        .served()
        .expect("a read")
        .expect("a head")
}

/// The most ordinary deletion there is: a message deleted moments after it was posted, so that it
/// lies in the unsettled band of the read that began after the deletion (or above that read's
/// newest message), where a listing proves nothing. A read that saw it began before the deletion,
/// and lands after that listing. The message may be held again, but the head stays where the later
/// read left it, the message is never one the cache would serve, and the listing that settles its
/// stretch takes it out.
#[tokio::test]
async fn a_message_deleted_moments_after_it_was_posted_is_never_served_when_an_earlier_read_lands_late(
) {
    for (label, at) in [
        ("in the band", T0 + 18 * MINUTE + 30_000),
        ("above the head", T0 + 19 * MINUTE + 30_000),
    ] {
        let clock = ManualClock::at(T0 + HOUR);
        let d = deployment(false, 20, &clock).await;
        let oops = d
            .fake
            .seed_at(&id(READ_CHANNEL), "Ada", "oops, wrong channel", at);
        let HeldRead { entered, release } = d.chat.hold_next_recent();
        let slow = {
            let state = d.state.clone();
            tokio::spawn(async move {
                call(
                    &state,
                    "GET",
                    &format!("/api/v1/channels/{READ_CHANNEL}/messages?limit=50"),
                )
                .await
                .0
            })
        };
        entered.await.expect("the slow read took its answer");

        clock.advance(MINUTE);
        d.fake.delete(&oops);
        get(
            &d.state,
            &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50"),
        )
        .await;
        assert!(!holds(&d.cache, &read_chan(), &oops), "{label}");
        let head = head_of(&d.cache);

        clock.advance(1_000);
        drop(release);
        assert_eq!(slow.await.expect("joined"), StatusCode::OK);
        assert_eq!(
            head_of(&d.cache),
            head,
            "{label}: the earlier read moved the head to a message the later one did not list"
        );

        clock.advance(1_000);
        let before = shadow_of(&d.state, "timeline_fallback").await;
        let fallback = fallback_of(&d.state).await;
        assert_eq!(
            (
                fallback.would_serve - before.would_serve,
                fallback.extra_rows - before.extra_rows
            ),
            (0, 0),
            "{label}: {fallback:?}"
        );
    }
}

/// The same with no race at all: a write-scope listing holds a just-posted message; it is deleted;
/// a listing that began after the deletion lacks it, and its absence inside the band proves
/// nothing yet. The message stays in the file until that stretch is settled, and is never one the
/// cache would serve; a listing ten minutes on settles the band and takes it out.
#[tokio::test]
async fn a_message_deleted_moments_after_it_was_posted_is_never_served_from_the_band() {
    for (label, at) in [
        ("in the band", T0 + 18 * MINUTE + 30_000),
        ("above the head", T0 + 19 * MINUTE + 30_000),
    ] {
        let clock = ManualClock::at(T0 + HOUR);
        let d = deployment(false, 20, &clock).await;
        let oops = d
            .fake
            .seed_at(&id(READ_CHANNEL), "Ada", "oops, wrong channel", at);
        let main = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
        get(&d.state, &main).await;
        assert!(holds(&d.cache, &read_chan(), &oops), "{label}");
        clock.advance(MINUTE);
        d.fake.delete(&oops);
        get(&d.state, &main).await;
        assert!(
            holds(&d.cache, &read_chan(), &oops),
            "{label}: inside the band an absence proves nothing yet"
        );
        clock.advance(1_000);
        let before = shadow_of(&d.state, "timeline_fallback").await;
        let fallback = fallback_of(&d.state).await;
        assert_eq!(
            (
                fallback.would_serve - before.would_serve,
                fallback.extra_rows - before.extra_rows,
                fallback.gaps.unlisted - before.gaps.unlisted
            ),
            (0, 0, 1),
            "{label}: the fallback ask served the band row: {fallback:?}"
        );
        // Ten minutes on, the band settles, and the listing that settles it takes the message out.
        clock.advance(10 * MINUTE);
        get(&d.state, &main).await;
        assert!(
            tombstoned(&d.cache, &read_chan(), &oops),
            "{label}: the listing that settled its stretch took it out"
        );
        clock.advance(1_000);
        let before = shadow_of(&d.state, "timeline_fallback").await;
        let fallback = fallback_of(&d.state).await;
        assert_eq!(
            (
                fallback.would_serve - before.would_serve,
                fallback.extra_rows - before.extra_rows
            ),
            (1, 0),
            "{label}: what the settled listing holds is served, and the message is not: {fallback:?}"
        );
    }
}

// ---- a change left out while the account is checked again ---------------------------------------

/// A bridge whose identity answer the test can hold, to stand for a provider slow to say which
/// account it is.
struct SlowIdentity {
    inner: Arc<TimelineChat>,
    open: tokio::sync::watch::Sender<bool>,
}

#[async_trait::async_trait]
impl vibe_talk::chat::ChatClient for SlowIdentity {
    fn provider_name(&self) -> &str {
        self.inner.provider_name()
    }

    fn supports_threading(&self) -> bool {
        true
    }

    async fn identity(&self) -> Result<vibe_talk::chat::ChatIdentity, vibe_talk::chat::ChatError> {
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, vibe_talk::chat::ChatError> {
        self.inner.fetch_page(channel, limit, before, after).await
    }

    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, vibe_talk::chat::ChatError> {
        self.inner.fetch_recent(channel, limit).await
    }

    async fn fetch_recent_dated(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<vibe_talk::chat::RecentRead, vibe_talk::chat::ChatError> {
        self.inner.fetch_recent_dated(channel, limit).await
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, vibe_talk::chat::ChatError> {
        self.inner.fetch_timeline(channel, request).await
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, vibe_talk::chat::ChatError> {
        self.inner.post_message(channel, content, reply_to).await
    }
}

/// A live-fed bridge: the account is checked again and its answer is slow, so an adapter's edit of
/// an older message is left out. Once the account answers, the page's first look, a two-row Flat
/// page, re-reads only the newest messages: the cache must still not vouch for the older one, whose
/// text in the file is the text from before the edit.
#[tokio::test]
async fn a_short_flat_page_never_vouches_for_an_older_message_whose_pushed_edit_was_left_out() {
    let clock = ManualClock::at(T0 + HOUR);
    let Upstream {
        mut state,
        fake,
        ids,
        ..
    } = upstream(true, 8);
    let slow = Arc::new(SlowIdentity {
        inner: Arc::new(TimelineChat::new(fake.clone())),
        open: tokio::sync::watch::Sender::new(true),
    });
    state.replace_chat(slow.clone());
    let dir = TempDir::new("cache-left-out-edit");
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    get(&state, &flat_page()).await;
    assert_eq!(held(&cache), 8);

    slow.open.send_replace(false);
    state.message_cache.reverify();
    clock.advance(MINUTE);
    let edit = said(&fake, &ids[1], "message 1, edited upstream");
    fake.edit(&ids[1], "message 1, edited upstream");
    assert_eq!(
        ingest(&state, pushed("left-out", "update", &edit)).await,
        StatusCode::ACCEPTED
    );
    assert!(cache.quiesce_blocking(WAIT));
    assert!(cache.is_suspect(&read_chan()), "the edit was left out");
    slow.open.send_replace(true);
    assert!(state.message_cache.identities_verified(WAIT).await);

    clock.advance(MINUTE);
    get(
        &state,
        &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=flat&limit=2"),
    )
    .await;
    assert_eq!(
        cached(&cache, &read_chan(), &ids[1]).message.content,
        "message 1",
        "the short page did not reach it"
    );
    assert!(
        cache.is_suspect(&read_chan()),
        "nothing re-read the older message"
    );
    // At read scope, as every other lookup this file counts: a write-scope lookup's own write
    // could reach the file before a busy host ran the evaluation beside it, which is then counted
    // `late`, with no verdict. `#364 message-cache-test-flakes`.
    let status = call_as(
        &state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            ids[1].as_str()
        ),
        testing::READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.misses.suspect),
        (0, 1),
        "{counted:?}"
    );

    // A read of the whole channel that began after the edit was left out takes it in.
    clock.advance(MINUTE);
    get(&state, &flat_page()).await;
    assert_eq!(
        cached(&cache, &read_chan(), &ids[1]).message.content,
        "message 1, edited upstream"
    );
    assert!(!cache.is_suspect(&read_chan()));
}

// ---- the live feed vouches only for what it has carried -----------------------------------------

/// A live-fed bridge, filled, then stopped. While no server runs, a message is deleted upstream:
/// no push reaches anything, and nothing records a drop. The next start, past the bridge's
/// twenty-four hours, asks for the message by id: the live feed that carries deletions has carried
/// none of that downtime's, so it vouches for nothing seen before this start.
#[tokio::test]
async fn a_deletion_made_while_the_server_was_down_is_never_vouched_for() {
    let clock = ManualClock::at(T0 + HOUR);
    let dir = TempDir::new("cache-fill-downtime");
    {
        let Upstream { state, .. } = upstream(true, 8);
        let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
        get(&state, &flat_page()).await;
        let cache = state.message_cache.cache().expect("installed");
        assert_eq!(held(&cache), 8);
        close(&state, cache);
    }
    clock.advance(25 * HOUR);
    let Upstream {
        state, fake, ids, ..
    } = upstream(true, 8);
    fake.delete(&ids[2]);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    // Each ask below is judged on what the writer has applied, and its evaluation waits only
    // briefly for the writer (`shadow::BARRIER`): what the sweep, the whole-channel read and
    // the push offer is written before the ask that rests on it, so a loaded host counts the
    // verdict and never the wait. `#1068 message-cache-deletion-flake`.
    assert!(cache.quiesce_blocking(WAIT), "the first sweep landed");
    clock.advance(MINUTE);
    let by_id =
        |id: &MessageId| format!("/api/v1/channels/{READ_CHANNEL}/messages/{}", id.as_str());
    let status = call_as(&state, &by_id(&ids[2]), testing::READ_TOKEN).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows),
        (0, 0),
        "a message deleted while the server was down is vouched for: {counted:?}"
    );
    assert_eq!(counted.misses.stale_head, 1, "{counted:?}");

    // A read of the whole channel since this start revalidates what it lists, and from then on
    // the feed carries every deletion: a message it lists is vouched for, past the read's own
    // twenty-four hours too — once an adapter is actually pushing for the provider. Merely
    // having `[ingest]` on vouches for nothing any more (`#384 cache-serve`, on `#297
    // cache-coverage-races` (g)): an adapter that never connects delivers no deletion, so
    // twenty-five silent hours leave the message stale, exactly as the downtime did.
    get(&state, &flat_page()).await;
    assert!(cache.quiesce_blocking(WAIT));
    clock.advance(25 * HOUR);
    let status = call_as(&state, &by_id(&ids[3]), testing::READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.misses.stale_head),
        (0, 2),
        "no adapter has pushed since this start, so the feed vouches for nothing: {counted:?}"
    );

    // An adapter pushes again: from its latest push, the feed's word stands.
    let alive_id = fake.seed_at(
        &id(READ_CHANNEL),
        "Ada",
        "adapter still here",
        T0 + 51 * HOUR + MINUTE,
    );
    let alive = said(&fake, &alive_id, "adapter still here");
    assert_eq!(
        ingest(&state, pushed("still-here", "create", &alive)).await,
        StatusCode::ACCEPTED
    );
    assert!(cache.quiesce_blocking(WAIT));
    let status = call_as(&state, &by_id(&ids[3]), testing::READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.agreed),
        (1, 1),
        "seen since this start, on a live feed that carries deletions: {counted:?}"
    );
}

// ---- a write that fails ------------------------------------------------------------------------

/// A live-fed bridge. An adapter's edit of an older message is queued, but its write fails: here
/// another connection holds the file's write lock past the writer's busy timeout, as a full disk,
/// an I/O error or an operator's own session would make any write fail. The edit is then left out
/// of the file exactly as a full queue's drop would leave it, so the channel is suspect at once and
/// the cache never vouches for the old text; a read that began afterwards takes the edit in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pushed_edit_whose_write_failed_is_never_vouched_for() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 8, &clock).await;
    get(&d.state, &flat_page()).await;
    assert_eq!(held(&d.cache), 8);
    assert!(!d.cache.is_suspect(&read_chan()));

    let path = d.cache.path().to_owned();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let locker = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(&path).expect("open");
        connection.execute_batch("BEGIN IMMEDIATE").expect("lock");
        locked_tx.send(()).expect("tell");
        let _ = release_rx.recv();
        connection.execute_batch("ROLLBACK").expect("unlock");
    });
    locked_rx.recv().expect("locked");
    clock.advance(MINUTE);
    let edit = said(&d.fake, &d.ids[1], "message 1, edited upstream");
    d.fake.edit(&d.ids[1], "message 1, edited upstream");
    assert_eq!(
        ingest(&d.state, pushed("write-fails", "update", &edit)).await,
        StatusCode::ACCEPTED
    );
    // The batch, and the edit's write alone, each wait out the busy timeout, and fail.
    let failing = std::time::Instant::now();
    while d.cache.stats().ops_failed == 0 {
        assert!(failing.elapsed() < WAIT, "the write never failed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        d.cache.last_drop_ms(&read_chan()).is_some(),
        "the failed write is a drop, in memory at once"
    );
    release_tx.send(()).expect("release");
    locker.join().expect("locker");
    assert!(d.cache.quiesce_blocking(WAIT));
    assert_eq!(
        cached(&d.cache, &read_chan(), &d.ids[1]).message.content,
        "message 1",
        "the edit never reached the file"
    );
    assert!(d.cache.is_suspect(&read_chan()));

    clock.advance(1_000);
    let status = call_as(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            d.ids[1].as_str()
        ),
        testing::READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let counted = shadow_of(&d.state, "message_by_id").await;
    assert_eq!(
        (
            counted.would_serve,
            counted.content_differs,
            counted.misses.suspect
        ),
        (0, 0, 1),
        "the old text vouched for after its edit's write failed: {counted:?}"
    );

    // A read of the whole channel that began afterwards takes the edit in, and lifts the doubt.
    clock.advance(MINUTE);
    get(&d.state, &flat_page()).await;
    assert_eq!(
        cached(&d.cache, &read_chan(), &d.ids[1]).message.content,
        "message 1, edited upstream"
    );
    assert!(!d.cache.is_suspect(&read_chan()));
}

/// A live-fed bridge filled whole, then stopped. While it is down message 2 is deleted upstream.
/// Thirty hours on it starts again, and a write-token Flat read of only the newest three
/// revalidates what it lists, not message 2. A read-token ask for message 2 by id is not vouched
/// for by the live feed, which never carried that deletion.
#[tokio::test]
async fn a_restart_and_a_short_read_never_vouch_for_a_message_deleted_while_down() {
    let clock = ManualClock::at(T0 + HOUR);
    let dir = TempDir::new("cache-fill-downtime-short");
    {
        let Upstream { state, .. } = upstream(true, 8);
        let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
        get(&state, &flat_page()).await;
        let cache = state.message_cache.cache().expect("installed");
        assert_eq!(held(&cache), 8);
        close(&state, cache);
    }
    clock.advance(30 * HOUR);
    let Upstream {
        state, fake, ids, ..
    } = upstream(true, 8);
    fake.delete(&ids[2]);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    clock.advance(MINUTE);
    get(
        &state,
        &format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=flat&limit=3"),
    )
    .await;
    clock.advance(MINUTE);
    let status = call_as(
        &state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            ids[2].as_str()
        ),
        testing::READ_TOKEN,
    )
    .await;
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows),
        (0, 0),
        "upstream answered {status}; {counted:?}"
    );
}

/// A pushed DELETION whose write fails (another connection holds the write lock past the busy
/// timeout). The row stays in the file; the channel is in doubt at once, and, once the file takes
/// writes, across a restart too: the file holds the record of the drop.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pushed_deletion_whose_write_failed_is_never_vouched_for_before_or_after_a_restart() {
    let clock = ManualClock::at(T0 + HOUR);
    let dir = TempDir::new("cache-fill-failed-deletion");
    let Upstream {
        state, fake, ids, ..
    } = upstream(true, 8);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(WAIT));
    get(&state, &flat_page()).await;
    assert_eq!(held(&cache), 8);

    let path = cache.path().to_owned();
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let locker = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(&path).expect("open");
        connection.execute_batch("BEGIN IMMEDIATE").expect("lock");
        locked_tx.send(()).expect("tell");
        let _ = release_rx.recv();
        connection.execute_batch("ROLLBACK").expect("unlock");
    });
    locked_rx.recv().expect("locked");
    clock.advance(MINUTE);
    fake.delete(&ids[3]);
    assert_eq!(
        ingest(&state, pushed_deletion("failed-deletion", &ids[3])).await,
        StatusCode::ACCEPTED
    );
    let failing = std::time::Instant::now();
    while cache.stats().ops_failed == 0 {
        assert!(failing.elapsed() < WAIT, "the write never failed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    release_tx.send(()).expect("release");
    locker.join().expect("locker");
    assert!(cache.quiesce_blocking(WAIT));
    assert!(
        holds(&cache, &read_chan(), &ids[3]),
        "the deletion never reached the file"
    );
    clock.advance(1_000);
    let by_id = format!(
        "/api/v1/channels/{READ_CHANNEL}/messages/{}",
        ids[3].as_str()
    );
    let status = call_as(&state, &by_id, testing::READ_TOKEN).await;
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows),
        (0, 0),
        "upstream answered {status}; {counted:?}"
    );
    // The file took the drop once it took writes: a restart still doubts the row.
    clock.advance(1_000);
    close(&state, cache);
    let Upstream { state, fake, .. } = upstream(true, 8);
    fake.delete(&ids[3]);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    clock.advance(1_000);
    let status = call_as(&state, &by_id, testing::READ_TOKEN).await;
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows),
        (0, 0),
        "after a restart, upstream answered {status}; {counted:?}"
    );
}

/// The band settled by time, so the settled top is just past the head. A read that began before a
/// deletion, and saw the deleted message above the head, lands after the read that began after it:
/// the message is held again above the head, and nothing vouches for it. An open-ended page reads
/// on past the head, and a count to the newest end; neither serves it, as the newest page does not.
#[tokio::test]
async fn an_open_page_or_a_count_never_serves_an_unvouched_row_above_a_settled_head() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 20, &clock).await;
    let main = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
    get(&d.state, &main).await;
    // The first read's fill must have landed (head established) before
    // the choreography: a later read's shadow evaluation only waits a
    // bounded barrier for the writer, and under load that wait can end
    // with the copy still headless.
    settled(&d.state).await;
    clock.advance(11 * MINUTE);
    let oops = d.fake.seed_at(
        &id(READ_CHANNEL),
        "Ada",
        "oops, wrong channel",
        T0 + 19 * MINUTE + 30_000,
    );
    let HeldRead { entered, release } = d.chat.hold_next_recent();
    let slow = {
        let state = d.state.clone();
        tokio::spawn(async move {
            call(
                &state,
                "GET",
                &format!("/api/v1/channels/{READ_CHANNEL}/messages?limit=50"),
            )
            .await
            .0
        })
    };
    entered.await.expect("the slow read took its answer");
    clock.advance(MINUTE);
    d.fake.delete(&oops);
    get(&d.state, &main).await;
    settled(&d.state).await;
    clock.advance(1_000);
    drop(release);
    assert_eq!(slow.await.expect("joined"), StatusCode::OK);
    assert!(
        holds(&d.cache, &read_chan(), &oops),
        "the late read put it back above the head"
    );
    let head = d
        .cache
        .head(&read_chan(), &CacheScope::Main)
        .served()
        .expect("a read")
        .expect("a head");
    assert!(
        head.head_ms < T0 + 19 * MINUTE + 30_000 && head.settled_top() > head.head_ms,
        "the head stayed below it, its band settled: {head:?}"
    );
    clock.advance(1_000);
    let since = vibe_talk::clock::iso_from_ms(T0 + 15 * MINUTE);
    assert_eq!(
        call_as(
            &d.state,
            &format!("/api/v1/channels/{READ_CHANNEL}/page?since={since}"),
            testing::READ_TOKEN,
        )
        .await,
        StatusCode::OK
    );
    let page = shadow_of(&d.state, "page").await;
    assert_eq!(
        call_as(
            &d.state,
            &format!("/api/v1/channels/{READ_CHANNEL}/count?since={since}"),
            testing::READ_TOKEN,
        )
        .await,
        StatusCode::OK
    );
    let count = shadow_of(&d.state, "count").await;
    // The fills behind the page and count answers land before the
    // newest page is judged, for the same barrier reason as above.
    settled(&d.state).await;
    clock.advance(1);
    let fallback = fallback_of(&d.state).await;
    for (consumer, counted) in [("page", page), ("count", count)] {
        assert_eq!(
            (counted.would_serve, counted.extra_rows),
            (0, 0),
            "{consumer}: {counted:?}"
        );
    }
    // The newest page serves its vouched rows only: the row above the
    // head is not among them, so nothing extra is served.
    assert_eq!(
        (fallback.would_serve, fallback.extra_rows, fallback.agreed),
        (1, 0, 1),
        "fallback: {fallback:?}"
    );
}

/// A message deleted moments after it was posted stays in the file inside the band: the latest
/// read of the newest end did not list it, and inside the band an absence proves nothing yet. A
/// read-token count is not one the cache would serve.
#[tokio::test]
async fn a_count_never_counts_a_message_deleted_moments_after_it_was_posted() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 20, &clock).await;
    let oops = d.fake.seed_at(
        &id(READ_CHANNEL),
        "Ada",
        "oops, wrong channel",
        T0 + 18 * MINUTE + 30_000,
    );
    let main = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
    get(&d.state, &main).await;
    assert!(holds(&d.cache, &read_chan(), &oops));
    clock.advance(5_000);
    d.fake.delete(&oops);
    get(&d.state, &main).await;
    assert!(
        holds(&d.cache, &read_chan(), &oops),
        "inside the band an absence proves nothing yet"
    );
    clock.advance(1_000);
    let status = call_as(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/count?since={}",
            vibe_talk::clock::iso_from_ms(T0)
        ),
        testing::READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let counted = shadow_of(&d.state, "count").await;
    assert_eq!(
        (counted.would_serve, counted.extra_rows, counted.misses.gap),
        (0, 0, 1),
        "a count the cache would serve, counting a deleted message: {counted:?}"
    );
}

// ---- range reads, lookups by id, reads of several channels at once (`#287 bulk-reads`) -------

use vibe_talk::chat::{
    ChatError, Lookup, RangeOrder, RangeRead, ReadCaps, ReadScope, RecentAnswers, RecentAsk,
    Support, TimeRange,
};

/// A provider that answers the bulk reads itself, over the [`TimelineChat`] it wraps: a range read
/// of a channel's own messages, a lookup by id, a read of several channels at once, each only when
/// switched on, and everything else as the wrapped provider does.
///
/// A range read answers the messages of the window from the end its order names, a page at a
/// time on a cursor of its own, and says it reached the end only while `prove` is set: otherwise
/// it stops there and proves nothing, as a provider that cannot tell may. A lookup finds what the
/// channel holds and proves every other id absent.
struct BulkReads {
    inner: Arc<TimelineChat>,
    range: bool,
    by_ids: bool,
    many: bool,
    prove: std::sync::atomic::AtomicBool,
}

impl BulkReads {
    fn new(inner: Arc<TimelineChat>, range: bool, by_ids: bool, many: bool) -> Self {
        Self {
            inner,
            range,
            by_ids,
            many,
            prove: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn prove(&self, prove: bool) {
        self.prove.store(prove, std::sync::atomic::Ordering::SeqCst);
    }
}

fn support(native: bool) -> Support {
    if native {
        Support::Native
    } else {
        Support::Emulated
    }
}

#[async_trait::async_trait]
impl vibe_talk::chat::ChatClient for BulkReads {
    fn provider_name(&self) -> &str {
        self.inner.provider_name()
    }

    fn supports_threading(&self) -> bool {
        true
    }

    fn read_caps(&self, _channel: &ChannelId) -> ReadCaps {
        ReadCaps {
            range: support(self.range),
            by_ids: support(self.by_ids),
            many_channels: support(self.many),
            ..ReadCaps::default()
        }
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
    ) -> Result<Vec<Message>, ChatError> {
        self.inner.fetch_page(channel, limit, before, after).await
    }

    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        self.inner.fetch_recent(channel, limit).await
    }

    async fn fetch_recent_dated(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<vibe_talk::chat::RecentRead, ChatError> {
        self.inner.fetch_recent_dated(channel, limit).await
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, ChatError> {
        self.inner.fetch_timeline(channel, request).await
    }

    async fn fetch_range(
        &self,
        channel: &ChannelId,
        scope: &ReadScope,
        range: TimeRange,
        order: RangeOrder,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<RangeRead, ChatError> {
        assert!(self.range, "a range read of a provider that has none");
        assert_eq!(*scope, ReadScope::Main, "only a channel's own messages");
        let inside: Vec<Message> = self
            .inner
            .fetch_recent(channel, 100)
            .await?
            .into_iter()
            .filter(|m| m.created_ms().is_some_and(|ms| range.contains(ms)))
            .collect();
        let skip: usize = cursor.map_or(0, |raw| raw.parse().expect("this fake's cursor"));
        let take = usize::from(limit);
        let step: Vec<Message> = match order {
            RangeOrder::OldestFirst => inside.iter().skip(skip).take(take).cloned().collect(),
            RangeOrder::NewestFirst => {
                let end = inside.len().saturating_sub(skip);
                inside[end.saturating_sub(take)..end].to_vec()
            }
        };
        let reached = skip + step.len() >= inside.len();
        Ok(RangeRead {
            next: (!reached).then(|| (skip + step.len()).to_string()),
            exhausted: reached && self.prove.load(std::sync::atomic::Ordering::SeqCst),
            messages: step,
            as_of: None,
            emulated: false,
        })
    }

    async fn fetch_messages(
        &self,
        channel: &ChannelId,
        _thread: Option<&str>,
        ids: &[MessageId],
    ) -> Result<Vec<Lookup>, ChatError> {
        assert!(self.by_ids, "a lookup of a provider that has none");
        let held = self.inner.fetch_recent(channel, 100).await?;
        Ok(ids
            .iter()
            .map(|id| match held.iter().find(|m| m.id == *id) {
                Some(message) => Lookup::Found(Box::new(message.clone())),
                None => Lookup::Absent,
            })
            .collect())
    }

    async fn fetch_recent_many(&self, asks: &[(ChannelId, RecentAsk)]) -> RecentAnswers {
        assert!(
            self.many,
            "a read of several channels of a provider that has none"
        );
        let mut answers = Vec::with_capacity(asks.len());
        for (channel, ask) in asks {
            let read = self.inner.fetch_recent_dated(channel, ask.limit).await;
            answers.push((channel.clone(), read));
        }
        answers
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.inner.post_message(channel, content, reply_to).await
    }
}

/// A deployment over `configuration` whose provider is [`BulkReads`], with `count` messages in the
/// read-only channel a minute apart from [`T0`], and a cache read by `clock`.
async fn bulk_deployment(
    configuration: &str,
    count: i64,
    clock: &Arc<ManualClock>,
    reads: impl FnOnce(Arc<TimelineChat>) -> BulkReads,
) -> (Deployment, Arc<BulkReads>) {
    let dir = TempDir::new("cache-fill-bulk");
    let (mut state, fake, store) = testing::state_with_store_from_toml(configuration);
    let ids = (0..count)
        .map(|n| {
            fake.seed_at(
                &id(READ_CHANNEL),
                "Ada",
                &format!("message {n}"),
                T0 + n * MINUTE,
            )
        })
        .collect();
    let chat = Arc::new(TimelineChat::new(fake.clone()));
    let bulk = Arc::new(reads(chat.clone()));
    state.replace_chat(bulk.clone());
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(WAIT), "the first sweep landed");
    (
        Deployment {
            state,
            fake,
            chat,
            store,
            cache,
            ids,
            _dir: dir,
        },
        bulk,
    )
}

#[tokio::test]
async fn a_range_read_step_claims_its_span_only_when_the_provider_proved_it_reached_the_end() {
    let clock = ManualClock::at(T0 + HOUR);
    let (d, bulk) = bulk_deployment(&testing::config_toml(), 10, &clock, |chat| {
        BulkReads::new(chat, true, false, false)
    })
    .await;
    let iso = vibe_talk::clock::iso_from_ms;
    let since = T0 + 2 * MINUTE;
    let page = format!(
        "/api/v1/channels/{READ_CHANNEL}/page?since={}&until={}",
        iso(since),
        iso(T0 + HOUR)
    );

    // The provider read the whole span but did not say so: the rows, and no claim.
    let unproven = get(&d.state, &page).await;
    assert_eq!(unproven["has_more"], true, "{unproven}");
    assert_eq!(held(&d.cache), 8);
    assert!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main).is_empty(),
        "a range read the provider did not prove claims nothing"
    );

    // The same step, proved: its span, as any walk from `since` proves it.
    bulk.prove(true);
    clock.advance(MINUTE);
    let proven = get(&d.state, &page).await;
    assert_eq!(proven["has_more"], false, "{proven}");
    let newest = T0 + 9 * MINUTE;
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main),
        [Interval {
            t0_ms: since,
            t1_ms: newest - SETTLE_MS,
            listed_ms: clock.now(),
            full_ms: Some(clock.now()),
            complete: true,
            source: Source::Read,
        }]
    );

    // At read scope, the same fill under the refresher grant (`#2846`).
    let fresh = ManualClock::at(T0 + HOUR);
    let (d, bulk) = bulk_deployment(&testing::config_toml(), 10, &fresh, |chat| {
        BulkReads::new(chat, true, false, false)
    })
    .await;
    bulk.prove(true);
    assert_eq!(
        call_as(&d.state, &page, testing::READ_TOKEN).await,
        StatusCode::OK
    );
    assert_eq!(held(&d.cache), 8);
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main).len(),
        1,
        "a proved read-scope step claims its span"
    );
}

#[tokio::test]
async fn a_step_that_resumes_after_a_message_never_takes_one_of_its_millisecond_for_deleted() {
    // Two messages created in one millisecond, as their snowflakes say, and two later ones. The
    // fake numbers the messages it seeds from 10^18 up, all of them in that id's millisecond.
    let at = MessageId("1000000000000000000".to_owned())
        .created_at_ms()
        .expect("a snowflake");
    let clock = ManualClock::at(at + HOUR);
    let d = deployment(false, 0, &clock).await;
    let first = d.fake.seed(&id(READ_CHANNEL), "Ada", "first");
    let second = d.fake.seed(&id(READ_CHANNEL), "Ada", "second");
    assert_eq!(first.created_at_ms(), Some(at), "{first}");
    assert_eq!(
        second.created_at_ms(),
        Some(at),
        "one millisecond: {second}"
    );
    d.fake
        .seed_at(&id(READ_CHANNEL), "Ada", "third", at + 5 * MINUTE);
    d.fake
        .seed_at(&id(READ_CHANNEL), "Ada", "fourth", at + 10 * MINUTE);

    // A step of one message ends between the two, and hands back where the next one resumes.
    let iso = vibe_talk::clock::iso_from_ms;
    let step = get(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/page?since={}&limit=1",
            iso(at)
        ),
    )
    .await;
    assert_eq!(step["has_more"], true, "{step}");
    let resume = step["next_since"]
        .as_str()
        .expect("a resume point")
        .to_owned();
    assert!(resume.contains(first.as_str()), "{resume}");
    assert!(holds(&d.cache, &read_chan(), &first));

    // The next step lists everything after the first message, the second included, and so all of
    // the span from the next millisecond on. The first message is not in it, and still exists.
    clock.advance(MINUTE);
    let next = get(
        &d.state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/page?since={}&limit=10",
            resume.replace('~', "%7E")
        ),
    )
    .await;
    assert_eq!(next["has_more"], false, "{next}");
    assert_eq!(next["messages"].as_array().expect("messages").len(), 3);
    assert!(
        holds(&d.cache, &read_chan(), &first),
        "a message of the step's first millisecond that the step before returned is not deleted"
    );
    assert!(!tombstoned(&d.cache, &read_chan(), &first));
    let claimed = coverage(&d.cache, &read_chan(), &CacheScope::Main);
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    assert_eq!(
        claimed[0].t0_ms,
        at + 1,
        "from the millisecond after the one it resumed in"
    );
}

#[tokio::test]
async fn a_count_by_range_reads_is_a_walk_only_when_the_provider_proved_it_reached_since() {
    let clock = ManualClock::at(T0 + HOUR);
    let (d, bulk) = bulk_deployment(&testing::config_toml(), 10, &clock, |chat| {
        BulkReads::new(chat, true, false, false)
    })
    .await;
    let since = T0 + 2 * MINUTE;
    let count = format!(
        "/api/v1/channels/{READ_CHANNEL}/count?since={}",
        vibe_talk::clock::iso_from_ms(since)
    );

    let unproven = get(&d.state, &count).await;
    assert_eq!(unproven["counted"], 8, "{unproven}");
    assert_eq!(held(&d.cache), 8, "the rows it read");
    assert!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main).is_empty(),
        "a count the provider did not prove reached `since` claims nothing"
    );

    bulk.prove(true);
    clock.advance(MINUTE);
    get(&d.state, &count).await;
    let claimed = coverage(&d.cache, &read_chan(), &CacheScope::Main);
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    assert_eq!(
        (claimed[0].t0_ms, claimed[0].source),
        (since, Source::Walk),
        "a proved count is a walk, from the oldest row it read"
    );

    // At read scope, the same walk under the refresher grant (`#2846`).
    let fresh = ManualClock::at(T0 + HOUR);
    let (d, bulk) = bulk_deployment(&testing::config_toml(), 10, &fresh, |chat| {
        BulkReads::new(chat, true, false, false)
    })
    .await;
    bulk.prove(true);
    assert_eq!(
        call_as(&d.state, &count, testing::READ_TOKEN).await,
        StatusCode::OK
    );
    assert_eq!(held(&d.cache), 8);
    assert_eq!(
        coverage(&d.cache, &read_chan(), &CacheScope::Main).len(),
        1,
        "a proved read-scope count walks"
    );
}

#[tokio::test]
async fn a_lookup_by_id_writes_what_it_found_and_takes_nothing_it_proved_absent_for_deleted() {
    let clock = ManualClock::at(T0 + HOUR);
    let (d, _bulk) = bulk_deployment(&testing::config_toml(), 10, &clock, |chat| {
        BulkReads::new(chat, false, true, false)
    })
    .await;
    let by_id = |message: &MessageId| {
        format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            message.as_str()
        )
    };

    // Found: that row, and no claim.
    get(&d.state, &by_id(&d.ids[3])).await;
    assert_eq!(held(&d.cache), 1);
    assert!(holds(&d.cache, &read_chan(), &d.ids[3]));
    assert!(coverage(&d.cache, &read_chan(), &CacheScope::Main).is_empty());

    // Proved absent: not found, and what the file holds of it stays, since that proof is the
    // provider's word about one place it looked.
    get(&d.state, &by_id(&d.ids[5])).await;
    assert!(holds(&d.cache, &read_chan(), &d.ids[5]));
    clock.advance(MINUTE);
    d.fake.delete(&d.ids[5]);
    let (status, _) = call(&d.state, "GET", &by_id(&d.ids[5])).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(holds(&d.cache, &read_chan(), &d.ids[5]));
    assert!(!tombstoned(&d.cache, &read_chan(), &d.ids[5]));

    // At read scope, the same write under the refresher grant (`#2846`).
    assert_eq!(
        call_as(&d.state, &by_id(&d.ids[7]), testing::READ_TOKEN).await,
        StatusCode::OK
    );
    assert!(holds(&d.cache, &read_chan(), &d.ids[7]));
}

#[tokio::test]
async fn a_read_of_several_channels_at_once_is_rows_only_on_a_bridge_at_either_scope() {
    // A bridge whose own recent reads go through Flat, where a read of one channel alone would be
    // listed as `flat`.
    let configuration = format!(
        "{}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n",
        testing::config_toml().replace(
            "[discord]",
            "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"\n\
             recent_view = \"flat\"",
        )
    );
    for caller in [vibe_talk::auth::Scope::Write, vibe_talk::auth::Scope::Read] {
        let clock = ManualClock::at(T0 + HOUR);
        let (d, _bulk) = bulk_deployment(&configuration, 10, &clock, |chat| {
            BulkReads::new(chat, false, false, true)
        })
        .await;
        vibe_talk::ops::activity(&d.state, caller, vibe_talk::ops::ActivityRequest::default())
            .await
            .expect("activity");
        assert_eq!(
            held(&d.cache),
            10,
            "the rows the read of several channels answered ({caller:?})"
        );
        for scope in [CacheScope::Flat, CacheScope::Main] {
            assert!(
                coverage(&d.cache, &read_chan(), &scope).is_empty(),
                "nothing says a bridge answers several channels from its Flat list: {scope:?}"
            );
        }
    }
}

// ---- `#297 cache-coverage-races` ----------------------------------------------------------------

/// Edit the reply at `reply_ts` of the thread rooted at `root` upstream: its text, and Slack's
/// record of the edit. Its root says nothing of it.
fn edit_slack_reply(fake: &slack_fake::Fake, root: &str, reply_ts: &str, text: &str) {
    fake.with(|s| {
        for r in s
            .replies
            .get_mut(&(SLACK_CH.to_owned(), root.to_owned()))
            .expect("thread")
        {
            if r["ts"] == serde_json::json!(reply_ts) {
                r["text"] = serde_json::json!(text);
                r["edited"] =
                    serde_json::json!({"user": "UREPLIER1", "ts": slack_fake::ts(200, 0)});
            }
        }
    });
}

/// A Slack window answers a thread reply from Flat's memory, which keeps a reply's text up to
/// `FLAT_RECONCILE` after an edit, yet offers it as seen at the window's start. Learned first by a
/// lookup by id, the edit must stand: the copy from memory reports no edit, which every Slack copy
/// of an edited message does, so it is the older version, however late it was seen. (The review's
/// probe `review_probe_a_slack_window_from_flat_memory_never_reverts_an_edit_a_lookup_learned`.)
#[tokio::test]
async fn a_slack_window_from_flat_memory_never_reverts_an_edit_a_lookup_learned() {
    let (fixture, root) = slack_conversation_with_a_thread();
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-flat-memory-window");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");
    let reply_ts = slack_fake::ts(70, 0);
    let reply = slack_id(&reply_ts);
    // 1. A window: Flat's memory now holds the reply as first written.
    vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
        .await
        .expect("a window");
    assert_eq!(
        cached(&cache, &slack_chan(), &reply).message.content,
        "an earlier reply"
    );
    // 2. The reply is edited upstream; its root says nothing of it.
    edit_slack_reply(&fake, &root, &reply_ts, "the reply as edited");
    clock.advance(MINUTE);
    // 3. A lookup by id sees the edit, and the cache takes it.
    let (_, looked) = vibe_talk::ops::message_by_id_scoped(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        reply.as_str(),
        None,
        Some(&root),
    )
    .await
    .expect("looked up");
    assert_eq!(looked.content, "the reply as edited");
    assert_eq!(
        cached(&cache, &slack_chan(), &reply).message.content,
        "the reply as edited"
    );
    clock.advance(MINUTE);
    // 4. A window a minute later: Flat's memory answers the reply as it was.
    let window =
        vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
            .await
            .expect("a window");
    let upstream_text = window
        .messages
        .iter()
        .find(|m| m.id == reply)
        .map(|m| m.content.clone());
    assert_eq!(
        upstream_text.as_deref(),
        Some("an earlier reply"),
        "the window answered the reply from Flat's memory"
    );
    assert_eq!(
        cached(&cache, &slack_chan(), &reply).message.content,
        "the reply as edited",
        "the cache reverted an edit it had learned"
    );
}

/// The same for a Slack Flat page, which answers the reply from the same memory. (The review's
/// probe `review_probe_flat_page_variant`.)
#[tokio::test]
async fn a_slack_flat_page_from_flat_memory_never_reverts_an_edit_a_lookup_learned() {
    let (fixture, root) = slack_conversation_with_a_thread();
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-flat-memory-page");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let cache = state.message_cache.cache().expect("installed");
    let reply_ts = slack_fake::ts(70, 0);
    let reply = slack_id(&reply_ts);
    let flat = format!("/api/v1/channels/{SLACK_CH}/timeline?view=flat&limit=20");
    get(&state, &flat).await;
    assert_eq!(
        cached(&cache, &slack_chan(), &reply).message.content,
        "an earlier reply"
    );
    edit_slack_reply(&fake, &root, &reply_ts, "the reply as edited");
    clock.advance(MINUTE);
    let (_, looked) = vibe_talk::ops::message_by_id_scoped(
        &state,
        vibe_talk::auth::Scope::Write,
        SLACK_CH,
        reply.as_str(),
        None,
        Some(&root),
    )
    .await
    .expect("looked up");
    assert_eq!(looked.content, "the reply as edited");
    clock.advance(MINUTE);
    // In band: the page Flat's memory answered is measured.
    let page = timeline(&state, SLACK_CH, TimelineView::Flat, 20).await;
    let upstream_text = page["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["id"] == serde_json::json!(reply.as_str()))
        .map(|m| m["content"].clone());
    assert_eq!(
        upstream_text,
        Some(serde_json::json!("an earlier reply")),
        "the page answered the reply from Flat's memory"
    );
    assert_eq!(
        cached(&cache, &slack_chan(), &reply).message.content,
        "the reply as edited",
        "the cache reverted an edit it had learned"
    );
}

/// `#319 slack-reply-by-id`: a lookup by id of a reply proves it absent from Slack's history, and
/// the server then finds it in the thread it knows the reply to be in, and answers with it. The
/// shadow's comparison is with that answer: compared with the lookup's empty one, the reply the
/// cache would have served was counted as a row upstream no longer lists.
#[tokio::test]
async fn a_reply_found_in_the_thread_the_server_knows_is_compared_with_that_answer() {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..6)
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
    // Two replies, far enough apart that the first lies below the band of the thread's head.
    slack_fake::thread(
        &mut fixture,
        SLACK_CH,
        &mut list[1],
        &[
            (slack_fake::ts(70, 0), "an earlier reply".to_owned()),
            (slack_fake::ts(290, 0), "a later reply".to_owned()),
        ],
    );
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-known-thread-shadow");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let reply = slack_id(&slack_fake::ts(70, 0));
    // The server's recent window of the channel holds the reply, and so names its thread; and a
    // read of the thread proves the stretch the reply is in.
    vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
        .await
        .expect("a window");
    get(
        &state,
        &format!("/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={root}&limit=50"),
    )
    .await;
    // Everything those reads offered is written before the ask, so that its evaluation never
    // waits on the writer.
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(WAIT));
    clock.advance(5 * 1_000);
    let (_, found) = vibe_talk::ops::message_by_id(
        &state,
        vibe_talk::auth::Scope::Read,
        SLACK_CH,
        reply.as_str(),
        None,
    )
    .await
    .expect("found in its thread");
    assert_eq!(found.content, "an earlier reply");
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.asked, counted.would_serve),
        (1, 1),
        "held, its thread revalidated moments ago: {counted:?}"
    );
    assert_eq!(
        (counted.compared, counted.agreed, counted.extra_rows),
        (1, 1, 0),
        "compared with the reply the request answered with: {counted:?}"
    );
}

/// The live poller offers what its walk read as of when the walk began (`LiveHub::publish_read`),
/// and under the stamp taken then: a channel erased while the walk was on its way back must not
/// get back, from the walk's publish, a message read before the erase.
#[tokio::test]
async fn a_pollers_publish_never_lands_after_an_erase_made_while_its_read_was_out() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 5, &clock).await;
    let fresh = d
        .fake
        .seed_at(&id(READ_CHANNEL), "Ada", "a new message", T0 + 30 * MINUTE);
    let (walk, HeldRead { entered, release }) = HeldWalk::holding(&d.fake);
    let mut cursor = Some(d.ids[4].numeric().expect("a snowflake"));
    let hub = Arc::clone(&d.state.live);
    let poll = tokio::spawn(async move {
        poll_once(walk.as_ref(), &hub, &id(READ_CHANNEL), 50, &mut cursor)
            .await
            .map(|tick| tick.published)
    });
    entered.await.expect("the walk reached the provider");
    // While the walk's page is on its way back, the channel is erased (access to it confirmed
    // lost, say).
    clock.advance(MINUTE);
    d.cache.erase_channels(std::slice::from_ref(&read_chan()));
    assert!(d.cache.quiesce_blocking(WAIT));
    clock.advance(MINUTE);
    drop(release);
    assert_eq!(poll.await.expect("joined").expect("polled"), 1);
    assert!(
        !holds(&d.cache, &read_chan(), &fresh),
        "what the walk read before the erase was written after it"
    );
    assert_eq!(held(&d.cache), 0, "nothing of the erased channel is held");
}

/// An adapter may push full events for a provider this server does not poll, Slack included (the
/// poller is off unless `live_poll_seconds` is set), and the contract lets an event leave a
/// message's `edited_timestamp` out when its path cannot say. A message edited once, which a read
/// brought with Slack's `edited`, then edited again, the adapter pushing the second edit with no
/// edit time: the cache must take the text it was told. (The review's probe
/// `rr1_an_adapter_pushed_slack_edit_without_an_edit_time_is_taken`.)
#[tokio::test]
async fn an_adapters_pushed_slack_edit_without_an_edit_time_is_taken() {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..6)
        .map(|n| {
            slack_fake::profiled(
                &slack_fake::ts(n * 60, 0),
                "UADA00001",
                "Ada",
                &format!("message {n}"),
            )
        })
        .collect();
    list[3]["text"] = serde_json::json!("first edit");
    list[3]["edited"] = serde_json::json!({"user": "UADA00001", "ts": slack_fake::ts(200, 0)});
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-adapter-edit");
    let clock = ManualClock::at(slack_ms(3_600));
    let ingest_table = format!("[ingest]\ntoken = \"{INGEST_TOKEN}\"");
    let state = slack_deployment_with(&fake, &dir, &clock, SLACK_CH, &ingest_table).await;
    let cache = state.message_cache.cache().expect("installed");
    let window =
        vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
            .await
            .expect("a window");
    let target = slack_id(&slack_fake::ts(180, 0));
    let mut edit = window
        .messages
        .iter()
        .find(|m| m.id == target)
        .expect("held")
        .clone();
    assert_eq!(edit.content, "first edit");
    assert!(
        edit.edited_timestamp.is_some(),
        "the read brought the edit time"
    );
    assert_eq!(
        cached(&cache, &slack_chan(), &target).message.content,
        "first edit"
    );
    clock.advance(MINUTE);
    edit.content = "second edit".to_owned();
    edit.edited_timestamp = None;
    let status = ingest(&state, pushed("e1", "update", &edit)).await;
    assert!(status.is_success(), "{status}");
    assert_eq!(
        cached(&cache, &slack_chan(), &target).message.content,
        "second edit",
        "the cache threw away an edit the adapter pushed"
    );
}

/// `#319 slack-reply-by-id`, the other way: a Slack reply the cache holds, its thread known, is
/// deleted upstream. The lookup by id misses it in the channel, the read of the thread it was in
/// misses it too, and the request answers that the message is unknown. The cache would have served
/// the deleted reply: that is a difference, compared and counted as a row upstream no longer
/// lists. (The review's probe
/// `review_probe_a_deleted_reply_the_cache_would_serve_is_counted_as_extra`.)
#[tokio::test]
async fn a_deleted_reply_the_cache_would_serve_from_a_known_thread_is_counted_as_extra() {
    let mut fixture = slack_fake::FakeState::default();
    let mut list: Vec<Value> = (0..6)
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
        &mut list[1],
        &[
            (slack_fake::ts(70, 0), "an earlier reply".to_owned()),
            (slack_fake::ts(290, 0), "a later reply".to_owned()),
        ],
    );
    fixture.history.insert(SLACK_CH.to_owned(), list);
    let fake = slack_fake::Fake::start(fixture, 20).await;
    let dir = TempDir::new("cache-fill-known-thread-deleted");
    let clock = ManualClock::at(slack_ms(3_600));
    let state = slack_deployment(&fake, &dir, &clock).await;
    let reply_ts = slack_fake::ts(70, 0);
    let reply = slack_id(&reply_ts);
    vibe_talk::ops::messages(&state, vibe_talk::auth::Scope::Write, SLACK_CH, Some(20))
        .await
        .expect("a window");
    get(
        &state,
        &format!("/api/v1/channels/{SLACK_CH}/timeline?view=thread&thread_id={root}&limit=50"),
    )
    .await;
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(WAIT));
    // The reply is deleted upstream.
    fake.with(|s| {
        s.replies
            .get_mut(&(SLACK_CH.to_owned(), root.clone()))
            .expect("thread")
            .retain(|r| r["ts"] != serde_json::json!(reply_ts));
    });
    clock.advance(5 * 1_000);
    let answered = vibe_talk::ops::message_by_id(
        &state,
        vibe_talk::auth::Scope::Read,
        SLACK_CH,
        reply.as_str(),
        None,
    )
    .await;
    assert!(
        matches!(answered, Err(vibe_talk::ops::OpError::UnknownMessage)),
        "the reply is gone upstream: {:?}",
        answered.map(|(_, m)| m.content)
    );
    let counted = shadow_of(&state, "message_by_id").await;
    assert_eq!(
        (counted.asked, counted.would_serve),
        (1, 1),
        "the cache would have served it: {counted:?}"
    );
    assert_eq!(
        (counted.compared, counted.extra_rows),
        (1, 1),
        "the deleted reply the cache would have served is a counted difference: {counted:?}"
    );
}

/// A live-fed bridge (adapters push through `[ingest]`). The owner hides the read channel in
/// Settings: a sweep erases it, and records a drop as it does. While it is hidden, a message is
/// deleted upstream and the adapter pushes the deletion: the server refuses it, as it refuses any
/// push for a channel it does not answer for, so the file never learns of it. The owner shows the
/// channel again, and a write-scope read begun after that is answered from the copy the bridge
/// took while the channel was hidden, before the deletion: the deleted message is back in the
/// cache. Upstream no longer has it, and the shadow must not count the cache as one that would
/// serve it, five seconds on or a day and an hour on. (The review's probe
/// `r3_e2e_a_deletion_pushed_while_hidden_is_never_undone_by_a_copy_from_then`.)
#[tokio::test]
async fn a_deletion_pushed_while_the_channel_was_hidden_is_never_vouched_for_once_shown_again() {
    let clock = ManualClock::at(T0 + HOUR);
    let text = testing::config_toml().replace(
        "[discord]",
        "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"\n\
         recent_view = \"flat\"",
    );
    let text = format!("{text}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n");
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&text);
    let ids: Vec<MessageId> = (0..5)
        .map(|n| {
            fake.seed_at(
                &id(READ_CHANNEL),
                "Ada",
                &format!("message {n}"),
                T0 + n * MINUTE,
            )
        })
        .collect();
    let bridge = Arc::new(CopyKeepingBridge {
        inner: Arc::new(TimelineChat::new(fake.clone())),
        copy: std::sync::Mutex::new(None),
    });
    state.replace_chat(bridge.clone());
    let dir = TempDir::new("cache-fill-hidden-deletion");
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    get(&state, &flat_page()).await;
    assert_eq!(held(&cache), 5);

    clock.advance(MINUTE);
    state
        .hidden_channels
        .write()
        .expect("hidden")
        .insert(id(READ_CHANNEL));
    state.refresh_routes();
    assert!(cache.quiesce_blocking(WAIT));

    clock.advance(MINUTE);
    let copy = vibe_talk::chat::ChatClient::fetch_recent(fake.as_ref(), &id(READ_CHANNEL), 50)
        .await
        .expect("read");
    let copied_at = clock.now();

    clock.advance(10 * MINUTE);
    let gone = ids[1].clone();
    fake.delete(&gone);
    assert_eq!(
        ingest(&state, pushed_deletion("e1", &gone)).await,
        StatusCode::NOT_FOUND,
        "a push for a hidden channel is refused"
    );

    clock.advance(MINUTE);
    state
        .hidden_channels
        .write()
        .expect("hidden")
        .remove(&id(READ_CHANNEL));
    state.refresh_routes();
    assert!(cache.quiesce_blocking(WAIT));

    clock.advance(MINUTE);
    *bridge.copy.lock().expect("copy") = Some((copy, vibe_talk::clock::iso_from_ms(copied_at)));
    vibe_talk::ops::resolve(
        &state,
        vibe_talk::auth::Scope::Write,
        READ_CHANNEL,
        "message",
        None,
        None,
        false,
    )
    .await
    .expect("resolved");
    *bridge.copy.lock().expect("copy") = None;
    assert!(cache.quiesce_blocking(WAIT));
    assert!(
        holds(&cache, &read_chan(), &gone),
        "the copy from before the deletion brought the message back"
    );

    for (step, label) in [(5_000, "5 s"), (25 * HOUR, "25 h")] {
        clock.advance(step);
        let status = call_as(
            &state,
            &format!("/api/v1/channels/{READ_CHANNEL}/messages/{}", gone.as_str()),
            testing::READ_TOKEN,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{label}: upstream deleted it"
        );
        let counted = shadow_of(&state, "message_by_id").await;
        assert_eq!(
            (counted.would_serve, counted.extra_rows),
            (0, 0),
            "{label}: the cache would serve a message deleted upstream, whose deletion the \
             adapter pushed while the channel was hidden: {counted:?}"
        );
    }
}

/// A bridge the server polls (`live_poll_seconds`): the poller publishes creations alone, and the
/// ingest route refuses an adapter's pushes for a polled provider, so no deletion ever reaches the
/// cache. Its feed must vouch for nothing: a message read by id (rows only, which claim nothing),
/// then deleted upstream, is never counted as one the cache would serve, two minutes on or a day
/// and an hour on. (The review's probe
/// `r3_e2e_a_polled_bridge_never_delivers_a_deletion_so_its_feed_vouches_for_none`.)
#[tokio::test]
async fn a_polled_bridges_feed_never_vouches_for_a_message_it_could_not_report_deleted() {
    let clock = ManualClock::at(T0 + HOUR);
    let text = testing::config_toml().replace(
        "[discord]",
        "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"\n\
         live_poll_seconds = 30",
    );
    let text = format!("{text}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n");
    let (mut state, fake, _store) = testing::state_with_store_from_toml(&text);
    let ids: Vec<MessageId> = (0..5)
        .map(|n| {
            fake.seed_at(
                &id(READ_CHANNEL),
                "Ada",
                &format!("message {n}"),
                T0 + n * MINUTE,
            )
        })
        .collect();
    state.replace_chat(Arc::new(TimelineChat::new(fake.clone())));
    let dir = TempDir::new("cache-fill-polled-bridge");
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    let target = ids[2].clone();
    get(
        &state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            target.as_str()
        ),
    )
    .await;
    assert!(cache.quiesce_blocking(WAIT));
    assert!(holds(&cache, &read_chan(), &target), "the lookup filled it");

    clock.advance(MINUTE);
    fake.delete(&target);
    assert_eq!(
        ingest(&state, pushed_deletion("e1", &target)).await,
        StatusCode::CONFLICT,
        "a polled provider's push is refused"
    );
    for (step, label) in [(MINUTE, "2 min"), (25 * HOUR, "25 h")] {
        clock.advance(step);
        let status = call_as(
            &state,
            &format!(
                "/api/v1/channels/{READ_CHANNEL}/messages/{}",
                target.as_str()
            ),
            testing::READ_TOKEN,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "{label}: upstream deleted it"
        );
        let counted = shadow_of(&state, "message_by_id").await;
        assert_eq!(
            (counted.would_serve, counted.extra_rows),
            (0, 0),
            "{label}: the feed vouches for a deleted message nothing could report deleted: \
             {counted:?}"
        );
    }
}

/// An unpolled bridge with `[ingest]`, an adapter feeding it, its five messages seeded upstream.
struct AdapterFed {
    state: AppState,
    fake: Arc<FakeDiscord>,
    cache: Arc<MessageCache>,
    ids: Vec<MessageId>,
    _store: Arc<FakeStore>,
    _dir: TempDir,
}

/// An [`AdapterFed`] bridge whose message `n` says `body(n)`, its cache's clock `clock`.
async fn adapter_fed_bridge(
    tag: &str,
    body: impl Fn(i64) -> String,
    clock: &Arc<ManualClock>,
) -> AdapterFed {
    let text = testing::config_toml().replace(
        "[discord]",
        "[discord]\nthread_api = \"bridge\"\napi_base = \"http://127.0.0.1:9/api\"",
    );
    let text = format!("{text}\n[ingest]\ntoken = \"{INGEST_TOKEN}\"\n");
    let (mut state, fake, store) = testing::state_with_store_from_toml(&text);
    let ids: Vec<MessageId> = (0..5)
        .map(|n| fake.seed_at(&id(READ_CHANNEL), "Ada", &body(n), T0 + n * MINUTE))
        .collect();
    state.replace_chat(Arc::new(TimelineChat::new(fake.clone())));
    let dir = TempDir::new(tag);
    let state = testing::with_message_cache(state, dir.path(), clock.clone()).await;
    let cache = state.message_cache.cache().expect("installed");
    AdapterFed {
        state,
        fake,
        cache,
        ids,
        _store: store,
        _dir: dir,
    }
}

/// Read `target` by id with the read token, `step` after the last such read, and hand back what
/// the shadow has counted for lookups by id since the process started.
async fn read_by_id_after(
    state: &AppState,
    clock: &ManualClock,
    target: &MessageId,
    step: i64,
) -> vibe_talk::cache::shadow::ConsumerCounts {
    clock.advance(step);
    let status = call_as(
        state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            target.as_str()
        ),
        testing::READ_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    shadow_of(state, "message_by_id").await
}

/// An unpolled bridge fed by an adapter. A message read by id (rows only) is edited upstream so its
/// new text is a strict prefix of the old ("message 2 and a tail" to "message 2"), and the adapter
/// pushes the edit. The cache keeps the text it holds (rule 5 takes the prefix for a snippet), so
/// it must never count that text as one it would serve, 5 s on or a day and an hour on. (The
/// review's probe `r4_p1_e2e_a_pushed_edit_that_shortens_the_text_is_never_served_as_the_old_text`.)
#[tokio::test]
async fn a_pushed_edit_that_shortens_a_message_is_never_served_as_its_old_text() {
    let clock = ManualClock::at(T0 + HOUR);
    let AdapterFed {
        state,
        fake,
        cache,
        ids,
        _store,
        _dir,
    } = adapter_fed_bridge(
        "cache-fill-pushed-prefix",
        |n| format!("message {n} and a tail"),
        &clock,
    )
    .await;
    let target = ids[2].clone();
    get(
        &state,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/messages/{}",
            target.as_str()
        ),
    )
    .await;
    assert!(holds(&cache, &read_chan(), &target), "the lookup filled it");

    clock.advance(MINUTE);
    fake.edit(&target, "message 2");
    let status = ingest(
        &state,
        pushed("e1", "update", &said(&fake, &target, "message 2")),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        cached(&cache, &read_chan(), &target).message.content,
        "message 2 and a tail",
        "rule 5 keeps the text a read brought"
    );
    for (step, label) in [(5_000, "5 s"), (25 * HOUR, "25 h")] {
        let counted = read_by_id_after(&state, &clock, &target, step).await;
        assert_eq!(
            counted.content_differs, 0,
            "{label}: the cache would serve text the adapter's pushed edit took away: {counted:?}"
        );
    }
}

/// An unpolled bridge fed by an adapter. A message is posted upstream with a long body, and the
/// adapter pushes its creation with a snippet for a body, as a bridge does when its live event has
/// none. The cache holds the snippet as possibly one, so it must never count it as the whole
/// message, 5 s on or a day and an hour on. (The review's probe
/// `r4_p2_e2e_a_pushed_snippet_is_never_served_as_the_whole_message`.)
#[tokio::test]
async fn a_pushed_snippet_is_never_served_as_the_whole_message() {
    let clock = ManualClock::at(T0 + HOUR);
    let AdapterFed {
        state,
        fake,
        cache,
        ids,
        _store,
        _dir,
    } = adapter_fed_bridge(
        "cache-fill-pushed-snippet",
        |n| format!("message {n} with its whole body"),
        &clock,
    )
    .await;
    let target = ids[4].clone();
    clock.advance(MINUTE);
    let status = ingest(
        &state,
        pushed("e1", "create", &said(&fake, &target, "message 4 with…")),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let row = cached(&cache, &read_chan(), &target);
    assert_eq!(row.message.content, "message 4 with…");
    assert!(row.content_partial, "a pushed text may be a snippet");
    for (step, label) in [(5_000, "5 s"), (25 * HOUR, "25 h")] {
        let counted = read_by_id_after(&state, &clock, &target, step).await;
        assert_eq!(
            counted.content_differs, 0,
            "{label}: the cache would serve a pushed snippet as the whole message: {counted:?}"
        );
    }
}

/// `#2847 held-gates-dated-answer`: a page whose every held text is a
/// pushed snippet answers dated and empty at once, naming the partial
/// text — it does not wait upstream for the whole texts.
#[tokio::test]
async fn an_all_partial_page_answers_dated_and_empty_at_once() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(true, 5, &clock).await;
    get(&d.state, &flat_page()).await;
    clock.advance(MINUTE);
    for (n, target) in d.ids.iter().enumerate() {
        let status = ingest(
            &d.state,
            pushed(
                &format!("e{n}"),
                "create",
                &said(&d.fake, target, &format!("message {n} with…")),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    for target in &d.ids {
        assert!(
            cached(&d.cache, &read_chan(), target).content_partial,
            "every held text is a snippet"
        );
    }

    let HeldRead { entered, release } = d.chat.hold_next_timeline();
    let reader = d.state.clone();
    let read =
        tokio::spawn(async move { get(&reader, &format!("{}&reason=enter", flat_page())).await });
    let body = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("the all-partial page answered at once, upstream held")
        .expect("the read ran");
    assert!(
        body["messages"].as_array().expect("messages").is_empty(),
        "no snippet is shown as a whole message: {body}"
    );
    let why = body["refresh_failed"].as_str().expect("the doubt is named");
    assert!(why.contains("without their full text"), "{body}");
    assert!(body["as_of"].is_string(), "dated: {body}");
    entered
        .await
        .expect("the read behind the answer reached the provider");
    drop(release);
}

/// `#3468`: a snippet the copy withheld leaves a held recap pending, and
/// it makes a cache count a floor where coverage alone wouldn't. The
/// scope's rows still reach the window's start either way, so where they
/// end can't tell the two answers apart; only the copy's own doubt can.
/// The search fixture's count couldn't show that second half, since its
/// coverage already forced a floor. Here a second listing settles the
/// band first, so the count is exact until the snippet lands. The test
/// credential asks, since it starts no fill behind a pending answer to
/// repair the copy under the assertions.
#[tokio::test]
async fn a_withheld_snippet_leaves_a_held_recap_pending() {
    let clock = ManualClock::at(T0 + HOUR);
    let d = deployment(false, 5, &clock).await;
    let main = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
    get(&d.state, &main).await;
    // A second listing once the band has settled, so coverage proves the
    // span whole and isn't a second reason for a floor beside the doubt.
    clock.advance(11 * MINUTE);
    get(&d.state, &main).await;
    let recap = || async {
        vibe_talk::ops::recap(
            &d.state,
            vibe_talk::auth::Scope::TestRead,
            READ_CHANNEL,
            T0,
            T0 + 30 * MINUTE,
            false,
        )
        .await
        .expect("the held copy answers")
    };
    let since = vibe_talk::clock::iso_from_ms(T0 + MINUTE);
    let count = || async {
        vibe_talk::read_reason::ReadReason::Tool
            .scope(vibe_talk::ops::count_within(
                &d.state,
                vibe_talk::auth::Scope::TestRead,
                READ_CHANNEL,
                Some(&since),
                None,
                Some(500),
                false,
            ))
            .await
            .expect("the count answers")
    };
    let whole = recap().await;
    assert_eq!(whole.counts.unread, 5, "{whole:?}");
    assert!(
        !whole.pending && !whole.truncated,
        "the copy proved this window before the snippet: {whole:?}"
    );
    let exact = count().await;
    assert_eq!(
        (exact.counted, exact.at_least, exact.as_of.is_some()),
        (4, false, true),
        "coverage proves this span, so nothing but the doubt can floor it: {exact:?}"
    );

    clock.advance(MINUTE);
    let status = ingest(
        &d.state,
        pushed("e1", "create", &said(&d.fake, &d.ids[2], "message 2 with…")),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(
        cached(&d.cache, &read_chan(), &d.ids[2]).content_partial,
        "the pushed text may be a snippet"
    );
    settled(&d.state).await;

    let short = recap().await;
    assert_eq!(
        short.counts.unread, 4,
        "the snippet isn't shown as a whole message: {short:?}"
    );
    assert!(
        short.pending && short.truncated,
        "a withheld snippet left the scope complete: {short:?}"
    );
    let floor = count().await;
    assert_eq!(
        (floor.counted, floor.at_least, floor.as_of.is_some()),
        (3, true, true),
        "the copy still answered it, and its doubt is the only thing that \
         changed: {floor:?}"
    );
}

/// A held recap window whose copy a real fill proved, with Main re-listed
/// once its band settled: what the `#3468` tests below need before they
/// spoil one fact at a time, since a window that already pended couldn't
/// say which fact pended it.
async fn filled_recap_copy(d: &Deployment, clock: &Arc<ManualClock>, until_ms: i64) {
    let main = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=99");
    for _ in 0..2 {
        vibe_talk::ops::recap(
            &d.state,
            vibe_talk::auth::Scope::Write,
            READ_CHANNEL,
            T0 - MINUTE,
            until_ms,
            false,
        )
        .await
        .expect("the held copy answers while it fills");
        filled(&d.state).await;
        clock.advance(11 * MINUTE);
        get(&d.state, &main).await;
    }
}

async fn held_recap(
    d: &Deployment,
    since_ms: i64,
    until_ms: i64,
) -> vibe_talk::recap::RecapResponse {
    vibe_talk::ops::recap(
        &d.state,
        vibe_talk::auth::Scope::TestRead,
        READ_CHANNEL,
        since_ms,
        until_ms,
        false,
    )
    .await
    .expect("the held copy answers")
}

fn recap_texts(response: &vibe_talk::recap::RecapResponse) -> Vec<&str> {
    response
        .groups
        .iter()
        .flat_map(|group| group.messages.iter())
        .map(|message| message.message.content.as_str())
        .collect()
}

/// `#3468`: a snippet below the newest held page leaves the recap pending
/// too. The five-row test above can't see this, since the newest page's
/// doubt covered the whole scope there; here coverage proves the stretch
/// the step back serves, so only the snippet that step withholds can say
/// the window is short a message.
#[tokio::test]
async fn a_snippet_below_the_newest_held_page_leaves_the_recap_pending() {
    let clock = ManualClock::at(T0 + 4 * HOUR);
    let d = deployment(false, 150, &clock).await;
    filled_recap_copy(&d, &clock, T0 + 3 * HOUR).await;

    let whole = held_recap(&d, T0 - MINUTE, T0 + 3 * HOUR).await;
    assert_eq!(whole.counts.unread, 150, "{whole:?}");
    assert!(
        !whole.pending && !whole.truncated,
        "the copy proved this window whole first, threadless list and all: {whole:?}"
    );

    clock.advance(MINUTE);
    let status = ingest(
        &d.state,
        pushed(
            "e-below",
            "create",
            &said(&d.fake, &d.ids[10], "message 10 with…"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(
        cached(&d.cache, &read_chan(), &d.ids[10]).content_partial,
        "the pushed text may be a snippet"
    );
    settled(&d.state).await;

    let short = held_recap(&d, T0 - MINUTE, T0 + 3 * HOUR).await;
    assert_eq!(
        short.counts.unread, 149,
        "the snippet isn't shown as a whole message: {short:?}"
    );
    assert!(
        short.pending && short.truncated,
        "a withheld snippet below the newest page left the recap exact-looking: {short:?}"
    );
}

/// `#3468`: a historical held window keeps a thread that was active in it
/// and again after it. The summary names only the thread's latest
/// activity, so requiring that activity to stand inside the window
/// dropped the thread whenever its root sat below the Main walk, and
/// nothing else in the answer said a scope went unread.
///
/// The thread is read before the channel grows around it, because the
/// timeline fake picks a thread out of the channel's newest hundred
/// messages and couldn't fill this one afterwards. That staging is also
/// what makes the assertion strong: the copy demonstrably holds the
/// in-window reply, Main's own pages never carry it once replies stand
/// apart as Discord's do, and the list is the only read that can name
/// the thread.
#[tokio::test]
async fn a_historical_held_recap_keeps_a_thread_updated_after_its_window() {
    let clock = ManualClock::at(T0 + 5 * HOUR);
    let d = deployment(false, 0, &clock).await;
    let chan = id(READ_CHANNEL);
    let root = d
        .fake
        .seed_thread_at(&chan, "Ada", "old root", "old-thread", true, None, Some(T0));
    let in_window = d.fake.seed_thread_at(
        &chan,
        "Ada",
        "reply in window",
        "old-thread",
        false,
        Some(&root),
        Some(T0 + 120 * MINUTE + MINUTE / 2),
    );
    d.fake.seed_thread_at(
        &chan,
        "Ada",
        "reply after window",
        "old-thread",
        false,
        Some(&root),
        Some(T0 + 140 * MINUTE + MINUTE / 2),
    );
    in_band(
        &d.state,
        vibe_talk::auth::Scope::Write,
        READ_CHANNEL,
        TimelineRequest {
            thread_id: Some("old-thread".to_owned()),
            ..ask(TimelineView::Thread, 99)
        },
    )
    .await;
    assert!(
        holds(&d.cache, &read_chan(), &in_window),
        "the copy holds the in-window reply before Main grows around it"
    );
    d.fake.keep_replies_apart();
    for i in 1..=250_i64 {
        d.fake
            .seed_at(&chan, "Ada", &format!("main {i}"), T0 + i * MINUTE);
    }
    filled_recap_copy(&d, &clock, T0 + 260 * MINUTE).await;
    assert!(
        holds(&d.cache, &read_chan(), &in_window),
        "the fill neither lost nor needed to fetch the reply again"
    );

    // Main's held walk stops well below the window's start and still well
    // above the root, so the thread list is the only thing naming it.
    let historical = held_recap(&d, T0 + 110 * MINUTE, T0 + 130 * MINUTE).await;
    let texts = recap_texts(&historical);
    assert!(
        texts.contains(&"reply in window"),
        "a thread updated after the window lost its in-window reply: {historical:?}"
    );
    assert!(
        !texts.contains(&"reply after window"),
        "the late reply that named the thread doesn't stand in the window: {historical:?}"
    );
    assert_eq!(
        historical.counts.unread, 21,
        "twenty Main messages and the reply, each once: {historical:?}"
    );
    assert!(
        !historical.pending && !historical.truncated,
        "every scope the window needed was read and proved: {historical:?}"
    );
}

/// `#3468`: a thread list that hands back nothing still says why. A
/// threadless channel's list is proven empty and its recap stays exact,
/// while records the list can't carry — here an old thread whose root
/// arrived only as a push snippet, below everything the window's Main
/// walk reads — leave the same window pending rather than exact-looking.
#[tokio::test]
async fn an_absent_thread_list_pends_a_held_recap_only_where_records_stand_behind_it() {
    let clock = ManualClock::at(T0 + 4 * HOUR);
    let d = deployment(false, 150, &clock).await;
    filled_recap_copy(&d, &clock, T0 + 3 * HOUR).await;

    let whole = held_recap(&d, T0 + 100 * MINUTE, T0 + 160 * MINUTE).await;
    assert_eq!(whole.counts.unread, 50, "{whole:?}");
    assert!(
        !whole.pending && !whole.truncated,
        "a proven-empty list doesn't pend a threadless channel: {whole:?}"
    );

    let chan = id(READ_CHANNEL);
    let root = d.fake.seed_thread_at(
        &chan,
        "Ada",
        "old root",
        "old-thread",
        true,
        None,
        Some(T0 - 10 * MINUTE),
    );
    let reply = d.fake.seed_thread_at(
        &chan,
        "Ada",
        "old reply",
        "old-thread",
        false,
        Some(&root),
        Some(T0 - 9 * MINUTE),
    );
    clock.advance(MINUTE);
    for (event, message, text) in [
        ("e-root", &root, "old root with…"),
        ("e-reply", &reply, "old reply with…"),
    ] {
        let status = ingest(
            &d.state,
            pushed(event, "create", &said(&d.fake, message, text)),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    assert!(
        cached(&d.cache, &read_chan(), &root).content_partial,
        "the root arrived only as a snippet, so the list can't carry its thread"
    );
    settled(&d.state).await;

    let doubted = held_recap(&d, T0 + 100 * MINUTE, T0 + 160 * MINUTE).await;
    assert_eq!(
        doubted.counts.unread, 50,
        "the old thread adds nothing to this window: {doubted:?}"
    );
    assert!(
        doubted.pending && doubted.truncated,
        "records behind an absent list left the recap exact-looking: {doubted:?}"
    );
}
