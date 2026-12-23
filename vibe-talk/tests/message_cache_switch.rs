//! `#208 persistent-cache`, `#2846 serve-off-upstream-first`: the message
//! cache is always on — what decides where its copy lives (the store, an
//! explicit path, or memory), how an erase is recorded and honoured, and
//! what the routes answer — exercised through the server's own startup
//! and its routes.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::cache::lifecycle::{Lifecycle, Started, Trouble};
use vibe_talk::cache::{
    file, marker, CacheOptions, ChanKey, Incoming, MessageCache, Observation, Scope as CacheScope,
};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::state::AppState;
use vibe_talk::testing::{self, ManualClock, TempDir, READ_CHANNEL, READ_TOKEN, WRITE_TOKEN};

const MINUTE: i64 = 60_000;
/// 2026-10-01T00:00:00Z.
const T0: i64 = 1_790_812_800_000;
const WAIT: Duration = Duration::from_secs(20);
/// The provider key a single-provider test deployment names its provider by.
const LEGACY: &str = vibe_talk::config::LEGACY_DISCORD_PROVIDER_KEY;

/// The store's file. Its directory is private, as the real store makes it.
fn store_path(dir: &Path) -> PathBuf {
    dir.join("state").join("store.sqlite3")
}

/// The cache file at the default path, beside the store.
fn default_cache(dir: &Path) -> PathBuf {
    file::default_path(&store_path(dir), &file::host_name())
}

fn sidecar(dir: &Path) -> PathBuf {
    marker::sidecar_path(&store_path(dir))
}

fn inode(path: &Path) -> u64 {
    std::fs::metadata(path).expect("metadata").ino()
}

/// The file's inode, with the file itself held open so the number stays
/// that file's for as long as the caller keeps the handle. A bare number
/// can't tell a replacement from the original, because ext4 hands a
/// freed inode straight to the next file made in its place — an erased
/// cache came back under exactly the number the test had recorded, and
/// the case read a correct erase as one that never ran. The kernel
/// doesn't free an inode while a descriptor holds it, so the fresh file
/// has to take another number, and a file that stands untouched keeps
/// its own. A plain open takes no lock, so the erase under test isn't
/// impeded by the handle that watches it.
fn pinned_inode(path: &Path) -> (u64, std::fs::File) {
    let file = std::fs::File::open(path).expect("pin the cache file");
    (file.metadata().expect("metadata").ino(), file)
}

/// The test server's configuration, with `table` as its `[message_cache]` body, or none.
fn config_text(dir: &Path, table: Option<&str>) -> String {
    let mut text = format!(
        "{}\n[storage]\npath = \"{}\"\n",
        testing::config_toml(),
        store_path(dir).display()
    );
    if let Some(table) = table {
        text.push_str("\n[message_cache]\n");
        text.push_str(table);
        text.push('\n');
    }
    text
}

/// A server started as `main` starts one: the lifecycle first, then the sink armed with the
/// channels it answers for.
async fn server(dir: &Path, table: Option<&str>, clock: &Arc<ManualClock>) -> (AppState, Started) {
    file::ensure_private_dir(&dir.join("state")).expect("a private store directory");
    let (state, _discord, _store) = testing::state_with_store_from_toml(&config_text(dir, table));
    let (started, _lifecycle) = Lifecycle::start_with(
        &state.config,
        &state.message_cache,
        Arc::clone(clock) as Arc<dyn vibe_talk::cache::Clock>,
    );
    state.message_cache.arm();
    state.refresh_routes();
    (state, started)
}

/// A server with no store and no explicit cache path: the copy lives in memory.
async fn memory_server(clock: &Arc<ManualClock>) -> (AppState, Started) {
    let (state, _discord, _voice) = testing::state_from_toml(&testing::config_toml());
    let (started, _lifecycle) = Lifecycle::start_with(
        &state.config,
        &state.message_cache,
        Arc::clone(clock) as Arc<dyn vibe_talk::cache::Clock>,
    );
    state.message_cache.arm();
    state.refresh_routes();
    (state, started)
}

/// Stop a server's cache, as a process exiting would: its handle let go, and its lock with it.
fn stop(state: AppState) {
    drop(state.message_cache.uninstall());
    drop(state);
}

/// A cache file made at `path` and closed again.
fn leave_a_cache_at(path: &Path) {
    drop(MessageCache::open(CacheOptions::new(path)).expect("a cache opens"));
    assert!(path.exists());
}

const ON: &str = "max_days = 14";

/// A message of the read-only channel really written at `at_ms`.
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
        channel_id: ChannelId(READ_CHANNEL.to_owned()),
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

/// Offer `count` rows of the read-only channel straight to the cache, as a read of it would, and
/// wait until they are applied.
fn fill(cache: &MessageCache, count: i64, now_ms: i64) {
    let chan = ChanKey::new(LEGACY, READ_CHANNEL);
    let rows = (0..count)
        .map(|n| {
            Incoming::new(
                message(T0 + n * MINUTE, &format!("row {n}")),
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

/// A server with the cache on, its accounts checked, and `count` rows in it.
async fn filled_server(dir: &Path, count: i64) -> (AppState, Arc<ManualClock>) {
    let clock = ManualClock::at(T0 + 60 * MINUTE);
    let (state, started) = server(dir, Some(ON), &clock).await;
    assert_eq!(started, Started::Opened);
    assert!(state.message_cache.identities_verified(WAIT).await);
    let cache = state.message_cache.cache().expect("open");
    fill(&cache, count, clock.now());
    assert_eq!(held(&cache), u64::try_from(count).expect("small"));
    (state, clock)
}

/// A decoupled fill finished (`#3204`): its behind reads ended and
/// the writer caught up, and neither a landed page nor a spent
/// refresh schedule is left, as an in-band fill left neither.
async fn filled(state: &AppState) {
    tokio::time::timeout(WAIT, async {
        while state.message_cache.any_refresh_running() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind reads finished");
    if let Some(cache) = state.message_cache.cache() {
        assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
    }
    state.landed.age(Duration::from_secs(3600));
    state.refresh_schedule.age(Duration::from_secs(3600));
}

async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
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

async fn switch(state: &AppState, enabled: bool) -> (StatusCode, Value) {
    send(
        state,
        "PUT",
        "/api/v1/message-cache",
        WRITE_TOKEN,
        Some(json!({ "enabled": enabled })),
    )
    .await
}

async fn erase(state: &AppState) -> (StatusCode, Value) {
    send(state, "DELETE", "/api/v1/message-cache", WRITE_TOKEN, None).await
}

async fn client_config(state: &AppState, token: &str) -> Value {
    let (status, body) = send(state, "GET", "/api/v1/client-config", token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Make every write of the sidecar fail, whoever runs the test: it is written through a temporary
/// file beside it, and a directory stands in that file's place. Returns what to remove to undo it.
fn block_the_sidecar(dir: &Path) -> PathBuf {
    let mut temporary = sidecar(dir).into_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::create_dir(&temporary).expect("block the write");
    temporary
}

#[tokio::test]
async fn startup_opens_the_file_beside_the_store_and_registers_it() {
    let scratch = TempDir::new("cache-always-open");
    let dir = scratch.path();
    let clock = ManualClock::at(T0);
    let (state, started) = server(dir, Some(ON), &clock).await;
    assert_eq!(started, Started::Opened);
    assert!(state.message_cache.cache().is_some_and(|c| c.is_open()));
    assert!(default_cache(dir).exists());
    assert_eq!(
        marker::load(&sidecar(dir)).expect("load").paths,
        vec![default_cache(dir)],
        "the file was not registered"
    );
}

#[tokio::test]
async fn a_pending_erase_recorded_beside_the_store_erases_at_the_next_start_and_opens_fresh() {
    let scratch = TempDir::new("cache-always-pending");
    let dir = scratch.path();
    let (state, clock) = filled_server(dir, 5).await;
    let (before, _pin) = pinned_inode(&default_cache(dir));
    stop(state);
    // The pending record written, and the process gone before it erased.
    marker::write_pending(&sidecar(dir), &default_cache(dir), T0).expect("pending");
    let (state, started) = server(dir, Some(ON), &clock).await;
    assert_eq!(
        started,
        Started::Opened,
        "the next start opens a fresh copy"
    );
    assert_ne!(
        inode(&default_cache(dir)),
        before,
        "the copy was not erased"
    );
    let cache = state.message_cache.cache().expect("open");
    assert_eq!(held(&cache), 0);
    assert!(
        !marker::load(&sidecar(dir)).expect("load").erase_owed(),
        "the honoured record was not cleared"
    );
}

#[tokio::test]
async fn the_legacy_off_marker_erases_at_the_next_start() {
    let scratch = TempDir::new("cache-always-legacy-off");
    let dir = scratch.path();
    let (state, clock) = filled_server(dir, 3).await;
    let (before, _pin) = pinned_inode(&default_cache(dir));
    stop(state);
    let mut legacy = marker::Sidecar {
        off: true,
        off_at_ms: Some(T0),
        ..marker::Sidecar::default()
    };
    legacy.register(&default_cache(dir));
    marker::store(&sidecar(dir), &legacy).expect("legacy sidecar");
    let (state, started) = server(dir, Some(ON), &clock).await;
    assert_eq!(started, Started::Opened);
    assert_ne!(
        inode(&default_cache(dir)),
        before,
        "the legacy off was not honoured"
    );
    let cache = state.message_cache.cache().expect("open");
    assert_eq!(held(&cache), 0);
    assert!(!marker::load(&sidecar(dir)).expect("load").off);
}

#[tokio::test]
async fn an_absent_table_opens_the_defaults_beside_the_store() {
    let scratch = TempDir::new("cache-always-absent");
    let dir = scratch.path();
    let clock = ManualClock::at(T0);
    let (state, started) = server(dir, None, &clock).await;
    assert_eq!(started, Started::Opened, "absent is the defaults, cache on");
    assert!(default_cache(dir).exists());
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(status["available"], true, "{status}");
    assert_eq!(status["history"]["mode"], "full", "{status}");
}

#[tokio::test]
async fn no_store_and_no_path_keeps_the_copy_in_memory_and_the_routes_still_answer() {
    let clock = ManualClock::at(T0);
    let (state, started) = memory_server(&clock).await;
    assert_eq!(started, Started::Ephemeral);
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(status["available"], true, "{status}");
    assert_eq!(status["ephemeral"], true, "{status}");
    assert!(status.get("reason").is_none(), "{status}");
    let (status, body) = erase(&state).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ephemeral"], true, "{body}");
    let (status, body) = switch(&state, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ephemeral"], true, "{body}");
}

#[tokio::test]
async fn a_cache_whose_path_cannot_be_registered_first_degrades_to_memory() {
    let scratch = TempDir::new("cache-always-unregistered");
    let dir = scratch.path();
    file::ensure_private_dir(&dir.join("state")).expect("dir");
    let _blocked = block_the_sidecar(dir);
    let clock = ManualClock::at(T0);
    let (state, started) = server(dir, Some(ON), &clock).await;
    assert_eq!(
        started,
        Started::Ephemeral,
        "trouble degrades; the file stays unopened"
    );
    assert!(
        !default_cache(dir).exists(),
        "a cache file was made that no erase could find"
    );
    assert_eq!(
        state.message_cache.lifecycle().and_then(|l| l.trouble()),
        Some(Trouble::SwitchUnwritable)
    );
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(status["ephemeral"], true, "{status}");
    assert_eq!(status["reason"], "switch_unwritable", "{status}");
}

#[tokio::test]
async fn put_false_erases_and_opens_fresh_and_put_true_is_a_noop() {
    let scratch = TempDir::new("cache-always-erase");
    let dir = scratch.path();
    let (state, _clock) = filled_server(dir, 5).await;
    let (before, _pin) = pinned_inode(&default_cache(dir));

    let (status, body) = switch(&state, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true, "{body}");
    assert!(
        body.get("enabled").is_none(),
        "the retired field stands: {body}"
    );
    assert!(body.get("reason").is_none(), "{body}");
    assert!(body.get("ephemeral").is_none(), "{body}");
    assert_eq!(body["messages"], 0, "{body}");
    assert_eq!(body["max_days"], 14, "{body}");
    assert_ne!(
        inode(&default_cache(dir)),
        before,
        "the file was not replaced"
    );
    assert!(
        !marker::load(&sidecar(dir)).expect("load").erase_owed(),
        "the completed erase left its record standing"
    );
    let cache = state.message_cache.cache().expect("open");
    assert_eq!(held(&cache), 0);
    // The account table went with the old file: the provider is checked again.
    assert!(state.message_cache.identities_verified(WAIT).await);
    let recorded = tokio::task::spawn_blocking(move || {
        assert!(cache.barrier_blocking(WAIT));
        cache.account(LEGACY).served().flatten()
    })
    .await
    .expect("read");
    assert!(recorded.is_some(), "the account was not checked again");

    let (status, body) = switch(&state, true).await;
    assert_eq!(
        (status, body["available"].clone()),
        (StatusCode::OK, json!(true))
    );
    // DELETE is the same erase.
    let (status, body) = erase(&state).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true);
    assert_eq!(body["messages"], 0);
}

#[tokio::test]
async fn an_unsaved_erase_still_erases_the_open_copy_and_the_retry_honours_it() {
    let scratch = TempDir::new("cache-always-unsaved");
    let dir = scratch.path();
    let (state, _clock) = filled_server(dir, 5).await;
    let cache = state.message_cache.cache().expect("open");

    let blocked = block_the_sidecar(dir);
    let (status, body) = switch(&state, false).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "message_cache_erase_unsaved");
    assert_eq!(held(&cache), 0, "the open copy was not erased in place");
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(
        status["erase_pending"], true,
        "the unsaved erase is held: {status}"
    );
    assert_eq!(status["reason"], "switch_unwritable", "{status}");
    std::fs::remove_dir(&blocked).expect("unblock");

    let (status, body) = switch(&state, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true, "{body}");
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert!(status.get("erase_pending").is_none(), "{status}");
    assert!(status.get("reason").is_none(), "{status}");
}

/// The owner erases while a write-scope read is still in flight, holding its fill. The fill's
/// stamp was for the file the erase replaced, so what it saw reaches nothing.
#[tokio::test]
async fn an_erase_while_a_fill_is_in_flight_still_opens_a_fresh_file() {
    let scratch = TempDir::new("cache-always-in-flight");
    let dir = scratch.path();
    let (state, _clock) = filled_server(dir, 5).await;
    let in_flight = state
        .message_cache
        .begin_foreground(
            vibe_talk::auth::Scope::Write,
            &ChannelId(READ_CHANNEL.to_owned()),
        )
        .expect("a fill begins");
    let (status, body) = switch(&state, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true, "{body}");
    in_flight.offer_walk(&[message(T0 + 30 * MINUTE, "seen by the old fill")]);
    let cache = state.message_cache.cache().expect("open");
    assert!(cache.is_open());
    assert_eq!(held(&cache), 0, "the old fill reached the fresh file");
}

#[tokio::test]
async fn an_erased_copy_refills_from_the_next_read_at_once() {
    let scratch = TempDir::new("cache-always-refill");
    let dir = scratch.path();
    let clock = ManualClock::at(T0 + 60 * MINUTE);
    file::ensure_private_dir(&dir.join("state")).expect("dir");
    let (state, fake, _store) = testing::state_with_store_from_toml(&config_text(dir, Some(ON)));
    let read = ChannelId(READ_CHANNEL.to_owned());
    for n in 0..3 {
        fake.seed_at(&read, "Ada", &format!("row {n}"), T0 + n * MINUTE);
    }
    let (started, _lifecycle) = Lifecycle::start_with(
        &state.config,
        &state.message_cache,
        Arc::clone(&clock) as Arc<dyn vibe_talk::cache::Clock>,
    );
    assert_eq!(started, Started::Opened);
    state.message_cache.arm();
    state.refresh_routes();
    assert!(state.message_cache.identities_verified(WAIT).await);
    let cache = state.message_cache.cache().expect("open");
    let uri = format!("/api/v1/channels/{READ_CHANNEL}/timeline?view=main&limit=50");
    // Fill through a real read (untagged HTTP, so behind its dated
    // answer, `#3204`), then erase.
    let (status, _body) = send(&state, "GET", &uri, WRITE_TOKEN, None).await;
    assert_eq!(status, StatusCode::OK);
    filled(&state).await;
    assert_eq!(held(&cache), 3, "the first fill landed");
    let (status, _body) = erase(&state).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(held(&cache), 0);
    assert!(
        state.message_cache.identities_verified(WAIT).await,
        "the fresh file's accounts are checked again"
    );
    // The cold copy answers dated-empty at once (`#2848`, `#3204`);
    // the read behind it refills the copy, and the next read serves
    // from it.
    let (status, body) = send(&state, "GET", &uri, WRITE_TOKEN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(0), "{body}");
    assert_eq!(
        body["refresh_failed"], "This server holds nothing of this view yet; it is being read.",
        "{body}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    assert_eq!(body["has_more"], true, "unknown, never the end: {body}");
    filled(&state).await;
    assert_eq!(held(&cache), 3, "the behind fill landed");
    let (status, body) = send(&state, "GET", &uri, WRITE_TOKEN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["messages"].as_array().is_some_and(|m| !m.is_empty()),
        "the refilled copy served nothing: {body}"
    );
}

#[tokio::test]
async fn no_tool_reaches_the_switch_whatever_the_credential() {
    let scratch = TempDir::new("cache-always-tools");
    let dir = scratch.path();
    let clock = ManualClock::at(T0);
    let (state, _) = server(dir, Some(ON), &clock).await;
    for tool in [
        vibe_talk::send_approval::Approval::Ask,
        vibe_talk::send_approval::Approval::Direct,
    ]
    .into_iter()
    .flat_map(|approval| vibe_talk::mcp::tool_manifest(&[], approval))
    {
        assert!(
            !tool.path.contains("message-cache") && !tool.name.contains("cache"),
            "{} reaches the message cache's switch",
            tool.name
        );
    }
    for token in [READ_TOKEN, WRITE_TOKEN] {
        let (status, body) = send(
            &state,
            "POST",
            "/mcp",
            token,
            Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tools = body["result"]["tools"].as_array().expect("tools");
        assert!(!tools.is_empty());
        for tool in tools {
            let name = tool["name"].as_str().expect("name");
            assert!(!name.contains("cache"), "{name} is offered to a model");
        }
    }
    for invented in ["set_message_cache", "erase_message_cache", "message_cache"] {
        let (_, body) = send(
            &state,
            "POST",
            "/mcp",
            WRITE_TOKEN,
            Some(json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": invented, "arguments": { "enabled": false } },
            })),
        )
        .await;
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("unknown tool")),
            "{invented} was not refused: {body}"
        );
    }
    assert!(state.message_cache.cache().is_some_and(|c| c.is_open()));
    assert!(!marker::load(&sidecar(dir)).expect("load").erase_owed());
}

#[tokio::test]
async fn a_read_token_cannot_switch_or_erase() {
    let scratch = TempDir::new("cache-always-read-token");
    let dir = scratch.path();
    let clock = ManualClock::at(T0);
    let (state, _) = server(dir, Some(ON), &clock).await;
    for (method, body) in [("PUT", Some(json!({ "enabled": true }))), ("DELETE", None)] {
        let (status, _) = send(&state, method, "/api/v1/message-cache", READ_TOKEN, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
    }
}

async fn purge(state: &AppState) -> Value {
    let (status, body) = send(state, "DELETE", "/api/v1/storage", WRITE_TOKEN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn the_purge_erases_the_file_and_keeps_the_cache_on() {
    let scratch = TempDir::new("cache-always-purge");
    let dir = scratch.path();
    let (state, _clock) = filled_server(dir, 6).await;
    // A file an earlier configuration left in the store's directory goes too.
    let earlier = dir
        .join("state")
        .join("store.message-cache-earlier.sqlite3");
    leave_a_cache_at(&earlier);
    let before = state.message_cache.cache().expect("open");

    let body = purge(&state).await;
    assert!(
        body["purged"]
            .as_array()
            .is_some_and(|names| names.contains(&json!("message_cache"))),
        "{body}"
    );
    let after = state.message_cache.cache().expect("still behind the sink");
    assert!(
        Arc::ptr_eq(&before, &after) && after.is_open(),
        "the purge turned it off"
    );
    assert_eq!(held(&after), 0, "the purge left rows in the file");
    assert!(!earlier.exists(), "the purge left an earlier cache file");
    assert!(!marker::load(&sidecar(dir)).expect("load").erase_owed());
    assert!(state.message_cache.identities_verified(WAIT).await);
    let (status, body) = erase(&state).await;
    assert_eq!(
        (status, body["available"].clone()),
        (StatusCode::OK, json!(true))
    );
}

#[tokio::test]
async fn the_purge_names_every_table_the_store_empties_and_the_message_cache() {
    // Read from the store's own purge, so a table added there without a name here fails.
    let source =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/store/sqlite.rs"))
            .expect("the store's source");
    let body = source
        .split_once("async fn purge_everything(")
        .expect("the store has a purge")
        .1;
    let body = &body[..body.find("\n    }\n").expect("the purge ends")];
    let mut emptied: Vec<String> = body
        .split("DELETE FROM ")
        .skip(1)
        .map(|rest| {
            let table: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            match table.as_str() {
                "channel_aliases" => "aliases".to_owned(),
                "pin_revisions" => "pins".to_owned(),
                "message_label_state" => "message_labels".to_owned(),
                "read_mark_epochs" => "read_marks".to_owned(),
                "thread_hue_tombstones" => "thread_hues".to_owned(),
                _ => table,
            }
        })
        .collect();
    emptied.push("message_cache".to_owned());
    emptied.sort();
    emptied.dedup();
    assert!(emptied.len() > 10, "{emptied:?}");
    let mut named: Vec<String> = vibe_talk::http::api::PURGED
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    named.sort();
    assert_eq!(
        named, emptied,
        "the purge's answer and what it empties differ"
    );

    let scratch = TempDir::new("cache-always-purge-names");
    let clock = ManualClock::at(T0);
    let (state, _) = server(scratch.path(), None, &clock).await;
    assert_eq!(
        purge(&state).await["purged"],
        json!(vibe_talk::http::api::PURGED)
    );
}

#[tokio::test]
async fn client_config_carries_the_status_for_write_scope_in_numbers_and_never_a_path() {
    let scratch = TempDir::new("cache-always-status");
    let dir = scratch.path();
    let (state, _clock) = filled_server(dir, 9).await;
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(status["available"], true, "{status}");
    assert!(status.get("reason").is_none(), "{status}");
    assert!(status.get("ephemeral").is_none(), "{status}");
    assert!(status.get("erase_pending").is_none(), "{status}");
    assert_eq!(status["messages"], 9, "{status}");
    assert_eq!(status["channels"], 1);
    assert!(
        status["bytes"].as_u64().is_some_and(|bytes| bytes > 0),
        "{status}"
    );
    assert_eq!(
        (status["max_days"].clone(), status["max_megabytes"].clone()),
        (json!(14), json!(256))
    );
    assert!(status.get("oldest_covered").is_none(), "{status}");
    assert_eq!(status["history"]["mode"], "full", "{status}");
    // Numbers, booleans and codes: nothing that names a file, a channel or a message.
    let text = status.to_string();
    for leak in [
        dir.to_string_lossy().as_ref(),
        ".sqlite3",
        "/",
        READ_CHANNEL,
    ] {
        assert!(!text.contains(leak), "{leak} is in the status: {text}");
    }
    let fields: Vec<&String> = status.as_object().expect("an object").keys().collect();
    assert!(
        fields.iter().all(|name| [
            "available",
            "reason",
            "bytes",
            "messages",
            "channels",
            "oldest_covered",
            "max_days",
            "max_megabytes",
            "history",
            "ephemeral",
            "erase_pending"
        ]
        .contains(&name.as_str())),
        "{fields:?}"
    );
    // The read token, which cannot switch it, is not told.
    let config = client_config(&state, READ_TOKEN).await;
    assert!(config.get("message_cache").is_none(), "{config}");
    // An erase is seen at once, not after the status is measured again.
    let (status, _) = switch(&state, false).await;
    assert_eq!(status, StatusCode::OK);
    let status = client_config(&state, WRITE_TOKEN).await["message_cache"].clone();
    assert_eq!(
        (status["available"].clone(), status["messages"].clone()),
        (json!(true), json!(0)),
        "{status}"
    );
}
