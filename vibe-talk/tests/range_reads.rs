//! remote-ops-audit W10 `#287 bulk-reads`: time-range reads of a channel.
//!
//! The first test pins what `/page` and `/count` answer, and every upstream read they make, on a
//! provider that overrides nothing but the three methods every provider must write. Its fixture
//! was recorded by the code as it stood BEFORE `ChatClient::fetch_range` existed, so it is the
//! proof that a provider without a range read of its own still gets those answers byte for byte,
//! at the same cost, once the routes read through the trait's default. Rewrite it only for a
//! change that is MEANT to alter what such a provider is asked or answers:
//! `VIBE_TALK_UPDATE_FIXTURES=1 cargo test --test integration range_reads::`.

use crate::slack_fake;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use slack_fake::{profiled, system, thread, ts, Fake, FakeState};
use tower::ServiceExt as _;
use vibe_talk::chat::{
    ChatClient, ChatError, ChatIdentity, RangeOrder, RangeRead, ReadCaps, ReadScope, Support,
    TimeRange,
};
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::model::{ChannelId, ChannelInfo, Message, MessageId};
use vibe_talk::providers::{ChatRouter, ProviderEntry};
use vibe_talk::testing::{READ_CHANNEL, READ_TOKEN};

/// 2026-08-17T20:53:20Z, the first message of the fixture.
const BASE_MS: i64 = 1_787_000_000_000;
/// One message a minute.
const MINUTE_MS: i64 = 60_000;

/// A provider that writes only what the trait requires, and logs every page it is asked for.
///
/// Everything else runs the trait's default body on THIS client, which is the case the fixture
/// pins: a provider with no override of its own.
struct Plain {
    inner: Arc<FakeDiscord>,
    log: Mutex<Vec<String>>,
}

impl Plain {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().expect("log"))
    }
}

#[async_trait]
impl ChatClient for Plain {
    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        self.log.lock().expect("log").push(format!(
            "fetch_page limit={limit} before={} after={}",
            before.map_or("-", MessageId::as_str),
            after.map_or("-", MessageId::as_str),
        ));
        self.inner.fetch_page(channel, limit, before, after).await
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

fn iso(ms: i64) -> String {
    vibe_talk::clock::iso_from_ms(ms).replace(':', "%3A")
}

/// The channel the fixture reads: four hours at one message a minute, every seventh a placeholder
/// the default noise rules call read, and messages on and either side of the edges the cases use.
fn seed(discord: &FakeDiscord) {
    let channel = ChannelId(READ_CHANNEL.to_owned());
    for i in 0..240_i64 {
        let author = ["ada", "grace", "linus"][usize::try_from(i % 3).expect("small")];
        let content = if i % 7 == 3 {
            "Working…".to_owned()
        } else {
            format!("m{i}")
        };
        discord.seed_at(&channel, author, &content, BASE_MS + i * MINUTE_MS);
    }
    let since = since_ms();
    let until = until_ms();
    discord.seed_at(&channel, "ada", "just before since", since - 1);
    discord.seed_at(&channel, "grace", "just before until", until - 1);
    discord.seed_at(&channel, "linus", "exactly at until", until);
}

/// Exactly on the 31st message.
fn since_ms() -> i64 {
    BASE_MS + 30 * MINUTE_MS
}

/// Half way between two messages.
fn until_ms() -> i64 {
    BASE_MS + 100 * MINUTE_MS + 30_000
}

async fn get(router: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {READ_TOKEN}"))
                .body(Body::empty())
                .expect("request"),
        )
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

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/range_reads_default.json")
}

/// Every case: what was asked, what came back, and every upstream page it took.
async fn record() -> Value {
    let (mut state, discord) = vibe_talk::testing::state();
    seed(&discord);
    let plain = Arc::new(Plain {
        inner: Arc::clone(&discord),
        log: Mutex::new(Vec::new()),
    });
    let namespace = state.config.providers[0].namespace();
    state.replace_providers(Arc::new(ChatRouter::single(
        Arc::clone(&plain) as Arc<dyn ChatClient>,
        &namespace,
        0,
    )));
    let router = vibe_talk::http::router(state);
    let base = format!("/api/v1/channels/{READ_CHANNEL}");
    let (since, until) = (since_ms(), until_ms());
    let newest = BASE_MS + 239 * MINUTE_MS;
    let m50 = MessageId::at_time_ms(BASE_MS + 50 * MINUTE_MS);

    let mut queries = vec![
        format!("page?since={}&limit=3", iso(since)),
        format!("page?since={}&until={}", iso(since), iso(since + 90_000)),
        format!("page?since={}", iso(newest + 1)),
        format!(
            "page?since={}&until={}&limit=50",
            iso(BASE_MS - MINUTE_MS),
            iso(BASE_MS + 5 * MINUTE_MS)
        ),
        format!("page?since={}&until={}", iso(until - 1), iso(until + 1)),
        "page?limit=4".to_owned(),
        format!("page?before={}&limit=4", m50.as_str()),
        format!("count?since={}", iso(since)),
        format!("count?since={}&cap=50", iso(since)),
        "count?cap=120".to_owned(),
        "count".to_owned(),
        format!("count?since={}", iso(newest + 1)),
        format!("count?since={}", iso(BASE_MS - MINUTE_MS)),
    ];
    // A whole range walk, each step from the `next_since` the one before handed back.
    let mut walk = Some(format!(
        "page?since={}&until={}&limit=5",
        iso(since),
        iso(until)
    ));
    let mut cases = Vec::new();
    let mut steps = 0;
    while let Some(query) = walk.take() {
        let (case, body) = run(&router, &base, &query, &plain, &discord).await;
        cases.push(case);
        steps += 1;
        walk = body["next_since"]
            .as_str()
            .filter(|_| steps < 20)
            .map(|next| {
                format!(
                    "page?since={}&until={}&limit=5",
                    next.replace(':', "%3A"),
                    iso(until)
                )
            });
    }
    assert!(steps > 3, "the walk took several steps: {steps}");
    for query in queries.drain(..) {
        cases.push(run(&router, &base, &query, &plain, &discord).await.0);
    }
    Value::Array(cases)
}

async fn run(
    router: &axum::Router,
    base: &str,
    query: &str,
    plain: &Plain,
    discord: &FakeDiscord,
) -> (Value, Value) {
    let sent_before = discord.fetch_count();
    // A page answer may be dated with its read behind it (`#2851
    // page-route-cache-answer`): settle the way the page consumer
    // does — re-read until nothing is pending and no refresh is
    // outstanding — so the case records the landed answer and the
    // whole upstream cost of reaching it, deterministically.
    let mut pages = Vec::new();
    let mut attempts = 0;
    let (status, mut body) = loop {
        let (status, body) = get(router, &format!("{base}/{query}")).await;
        pages.extend(plain.take());
        attempts += 1;
        if (body["older_pending"] != true && body.get("refresh_failed").is_none())
            || attempts > 2_000
        {
            break (status, body);
        }
        tokio::task::yield_now().await;
    };
    // The dated instant itself is wall-clock: record that the answer
    // was dated, not when. Row versions are the same clock: record
    // that a row carries one, not its value.
    if body.get("as_of").is_some_and(Value::is_string) {
        body["as_of"] = json!("<dated>");
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if message.get("observed_ms").is_some_and(Value::is_number) {
                message["observed_ms"] = json!(1);
            }
        }
    }
    let sent = discord.fetch_count() - sent_before;
    let case = json!({
        "query": query,
        "status": status.as_u16(),
        "upstream_requests": sent,
        "pages": pages,
        "body": body,
    });
    (case, body)
}

#[tokio::test]
async fn a_provider_without_a_range_read_gets_todays_page_and_count_answers_at_todays_cost() {
    let recorded = record().await;
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&recorded).expect("serializes")
    );
    let path = fixture_path();
    if std::env::var_os("VIBE_TALK_UPDATE_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("mkdir");
        std::fs::write(&path, &text).expect("write the fixture");
        return;
    }
    let held = std::fs::read_to_string(&path).expect("the recorded fixture");
    let held: Value = serde_json::from_str(&held).expect("the fixture is JSON");
    let (held, recorded) = (
        held.as_array().expect("cases"),
        recorded.as_array().expect("cases"),
    );
    assert_eq!(held.len(), recorded.len(), "the same cases");
    for (was, now) in held.iter().zip(recorded) {
        assert_eq!(
            was, now,
            "{} no longer answers or reads upstream as it did before range reads existed",
            was["query"]
        );
    }
    // The fixture is not vacuous: reads happened, and both kinds of answer are in it.
    let reads: u64 = held
        .iter()
        .map(|case| case["upstream_requests"].as_u64().expect("count"))
        .sum();
    assert!(reads > held.len() as u64, "{reads} reads");
    assert!(held.iter().all(|case| case["status"] == 200));
    assert!(held
        .iter()
        .any(|case| case["body"]["at_least"] == true && case["body"]["cap"] == 50));
    assert!(held
        .iter()
        .any(|case| case["body"]["has_more"] == true && case["body"]["next_since"].is_string()));
}

/// One range read a provider was asked for: channel, order, limit and cursor.
type Asked = (ChannelId, RangeOrder, u16, Option<String>);

/// A provider that reads by time itself, and records each range read it is asked for.
struct Native {
    asked: Mutex<Vec<Asked>>,
}

#[async_trait]
impl ChatClient for Native {
    fn provider_name(&self) -> &str {
        "Native"
    }

    fn read_caps(&self, _channel: &ChannelId) -> ReadCaps {
        ReadCaps {
            range: Support::Native,
            page_rows: 20,
            ..ReadCaps::default()
        }
    }

    async fn fetch_range(
        &self,
        channel: &ChannelId,
        _scope: &ReadScope,
        _range: TimeRange,
        order: RangeOrder,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<RangeRead, ChatError> {
        self.asked.lock().expect("asked").push((
            channel.clone(),
            order,
            limit,
            cursor.map(str::to_owned),
        ));
        Ok(RangeRead {
            exhausted: true,
            ..RangeRead::default()
        })
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: "1".to_owned(),
            username: "native".to_owned(),
            workspace: None,
        })
    }

    async fn fetch_page(
        &self,
        _: &ChannelId,
        _: u16,
        _: Option<&MessageId>,
        _: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        Err(ChatError::Refused(
            "a range read never pages here".to_owned(),
        ))
    }

    async fn post_message(
        &self,
        _: &ChannelId,
        _: &str,
        _: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read only".to_owned()))
    }
}

fn routed(id: &ChannelId, provider: &str) -> ChannelInfo {
    ChannelInfo {
        id: id.clone(),
        label: provider.to_owned(),
        writable: false,
        alias: None,
        added: false,
        provider: Some(provider.to_owned()),
        write_source: None,
    }
}

/// remote-ops-audit W10: the router forwards a range read, and the question whether one is cheap,
/// to the channel's own provider, and each is timed under that provider.
#[tokio::test]
async fn the_router_asks_each_channels_own_provider_whether_and_how_it_reads_by_time() {
    let native = Arc::new(Native {
        asked: Mutex::new(Vec::new()),
    });
    let plain = Arc::new(FakeDiscord::new());
    let (on_native, on_plain) = (ChannelId("10".to_owned()), ChannelId("20".to_owned()));
    plain.register_channel(&on_plain);
    plain.seed_at(&on_plain, "ada", "inside", BASE_MS + 1_000);
    plain.seed_at(&on_plain, "ada", "past the end", BASE_MS + 9_000);
    let router = ChatRouter::new(
        vec![
            ProviderEntry {
                key: "native".to_owned(),
                namespace: "native".to_owned(),
                client: Arc::clone(&native) as Arc<dyn ChatClient>,
                live_poll_seconds: 0,
            },
            ProviderEntry {
                key: "plain".to_owned(),
                namespace: "plain".to_owned(),
                client: Arc::clone(&plain) as Arc<dyn ChatClient>,
                live_poll_seconds: 0,
            },
        ],
        Some("plain"),
    );
    router.replace_routes(&[routed(&on_native, "native"), routed(&on_plain, "plain")]);
    let nowhere = ChannelId("30".to_owned());

    assert_eq!(router.read_caps(&on_native).range, Support::Native);
    assert_eq!(router.read_caps(&on_native).page_rows, 20);
    assert_eq!(router.read_caps(&on_plain), ReadCaps::default());
    assert_eq!(
        router.read_caps(&nowhere),
        ReadCaps::default(),
        "an unrouted channel is not claimed to be cheap"
    );

    let range = TimeRange {
        since_ms: BASE_MS,
        until_ms: Some(BASE_MS + 5_000),
    };
    let read = router
        .fetch_range(
            &on_native,
            &ReadScope::Main,
            range,
            RangeOrder::NewestFirst,
            40,
            Some("c"),
        )
        .await
        .expect("native read");
    assert!(read.exhausted);
    assert_eq!(
        native.asked.lock().expect("asked").clone(),
        [(
            on_native.clone(),
            RangeOrder::NewestFirst,
            40,
            Some("c".to_owned())
        )]
    );
    assert_eq!(plain.fetch_count(), 0);

    let read = router
        .fetch_range(
            &on_plain,
            &ReadScope::Main,
            range,
            RangeOrder::OldestFirst,
            40,
            None,
        )
        .await
        .expect("plain read");
    assert_eq!(read.messages.len(), 1, "trimmed to the window: {read:?}");
    assert_eq!(read.messages[0].content, "inside");
    assert_eq!(plain.fetch_count(), 1);
    assert_eq!(native.asked.lock().expect("asked").len(), 1);

    let error = router
        .fetch_range(
            &nowhere,
            &ReadScope::Main,
            range,
            RangeOrder::OldestFirst,
            40,
            None,
        )
        .await
        .expect_err("unrouted");
    assert!(matches!(error.cause(), ChatError::Refused(_)), "{error}");

    // Each read is timed under its own provider, and under what it cost there: the native one as
    // a range read, the plain one as the one page it was, as `/page?since=` always was.
    let report = router.profile().report();
    let timed = |key: &str, name: &str| {
        report
            .providers
            .iter()
            .filter(|provider| provider.provider == key)
            .flat_map(|provider| &provider.operations)
            .filter(|row| row.name == name)
            .map(|row| row.count)
            .sum::<u64>()
    };
    assert_eq!(timed("native", "fetch_range"), 1);
    assert_eq!(timed("native", "fetch_page"), 0);
    assert_eq!(timed("plain", "fetch_page"), 1);
    assert_eq!(timed("plain", "fetch_range"), 0);
}

const SLACK_CH: &str = "C0000MAIN1";

fn slack_channel() -> ChannelId {
    ChannelId(SLACK_CH.to_owned())
}

/// Milliseconds of a fixture `ts` that falls on a whole millisecond.
fn slack_ms(seconds: i64) -> i64 {
    (slack_fake::BASE_SECS + seconds) * 1000
}

/// A conversation of `older` messages one second apart, then `inside` more from second 10 000:
/// the window a test reads starts on the first of those.
fn slack_history(older: i64, inside: i64, newer: i64) -> FakeState {
    let mut state = FakeState::default();
    let mut list = Vec::new();
    for i in 0..older {
        list.push(profiled(&ts(i, 0), "UADA00001", "Ada", &format!("old {i}")));
    }
    for i in 0..inside {
        list.push(profiled(
            &ts(10_000 + i, 0),
            "UADA00001",
            "Ada",
            &format!("in {i}"),
        ));
    }
    for i in 0..newer {
        list.push(profiled(
            &ts(20_000 + i, 0),
            "UADA00001",
            "Ada",
            &format!("new {i}"),
        ));
    }
    state.history.insert(SLACK_CH.to_owned(), list);
    state
}

fn contents(read: &RangeRead) -> Vec<String> {
    read.messages.iter().map(|m| m.content.clone()).collect()
}

/// remote-ops-audit W10 proof. Newest first, a window with 150 messages in it and 400 before it
/// costs one `conversations.history` call per 20 rows it holds, every one pinned to the window,
/// and is exhausted only because Slack said so.
#[tokio::test]
async fn slack_reads_a_window_newest_first_in_one_call_per_page_it_holds() {
    let fake = Fake::start(slack_history(400, 150, 0), 20).await;
    let client = fake.client();
    assert_eq!(
        client.read_caps(&slack_channel()),
        ReadCaps {
            range: Support::Native,
            by_ids: Support::Native,
            heads: Support::Emulated,
            heads_cover_edits: false,
            many_channels: Support::Emulated,
            many_threads: Support::Native,
            page_rows: 20,
        }
    );
    let read = client
        .fetch_range(
            &slack_channel(),
            &ReadScope::Main,
            TimeRange {
                since_ms: slack_ms(10_000),
                until_ms: None,
            },
            RangeOrder::NewestFirst,
            500,
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        contents(&read),
        (0..150).map(|i| format!("in {i}")).collect::<Vec<_>>(),
        "every message of the window, oldest first, and none before it"
    );
    assert!(read.exhausted, "Slack answered has_more: false");
    assert_eq!(read.next, None);
    let calls = fake.requests("conversations.history");
    assert_eq!(calls.len(), 8, "150 rows at 20 a page: {calls:?}");
    let latest = calls[0].get("latest").cloned().expect("latest is pinned");
    for call in &calls {
        assert_eq!(
            call.get("oldest").map(String::as_str),
            Some(ts(10_000, 0).as_str())
        );
        assert_eq!(
            call.get("latest"),
            Some(&latest),
            "one window for every page"
        );
        assert_eq!(call.get("inclusive").map(String::as_str), Some("true"));
    }
}

/// A step stops at what it was asked for and hands back Slack's cursor; the next step reads the
/// same pinned window from there, and the walk is the window, once.
#[tokio::test]
async fn slack_continues_a_window_from_its_own_cursor_without_reading_anything_twice() {
    let fake = Fake::start(slack_history(10, 150, 0), 20).await;
    let client = fake.client();
    let range = TimeRange {
        since_ms: slack_ms(10_000),
        until_ms: None,
    };
    let mut cursor: Option<String> = None;
    let mut walked: Vec<String> = Vec::new();
    let mut steps = 0;
    loop {
        let read = client
            .fetch_range(
                &slack_channel(),
                &ReadScope::Main,
                range,
                RangeOrder::NewestFirst,
                50,
                cursor.as_deref(),
            )
            .await
            .expect("read");
        steps += 1;
        assert!(read.messages.len() <= 50);
        let mut step = contents(&read);
        step.extend(walked);
        walked = step;
        if read.exhausted {
            assert_eq!(read.next, None);
            break;
        }
        cursor = Some(read.next.expect("a step short of the end continues"));
        assert!(steps < 10, "the walk ends");
    }
    assert_eq!(steps, 3);
    assert_eq!(
        walked,
        (0..150).map(|i| format!("in {i}")).collect::<Vec<_>>()
    );
    // Each step of 50 is pages of 20, 20 and the 10 still wanted: never a row asked for and
    // dropped, which Slack's cursor would then step over.
    let calls = fake.requests("conversations.history");
    let asked: Vec<&str> = calls
        .iter()
        .map(|call| call.get("limit").map_or("", String::as_str))
        .collect();
    assert_eq!(
        asked,
        ["50", "30", "10", "50", "30", "10", "50", "30", "10"]
    );
    assert!(calls
        .iter()
        .all(|call| call.get("latest") == calls[0].get("latest")));

    // A cursor is for the read that issued it.
    let error = client
        .fetch_range(
            &slack_channel(),
            &ReadScope::Main,
            TimeRange {
                since_ms: slack_ms(9_000),
                until_ms: None,
            },
            RangeOrder::NewestFirst,
            50,
            cursor.as_deref(),
        )
        .await
        .expect_err("another window");
    assert!(matches!(error.cause(), ChatError::Refused(_)), "{error}");
}

/// remote-ops-audit W10: a step with nothing real in it is not the end of the window. Slack's
/// `has_more` is the only proof, however short the step.
#[tokio::test]
async fn slack_never_takes_a_short_step_for_the_end_of_the_window() {
    let mut state = FakeState::default();
    let mut list: Vec<Value> = (0..5)
        .map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("real {i}")))
        .collect();
    list.extend((0..60).map(|i| system(&ts(100 + i, 0), "channel_join")));
    state.history.insert(SLACK_CH.to_owned(), list);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let range = TimeRange {
        since_ms: slack_ms(0),
        until_ms: None,
    };
    let read = client
        .fetch_range(
            &slack_channel(),
            &ReadScope::Main,
            range,
            RangeOrder::NewestFirst,
            5,
            None,
        )
        .await
        .expect("read");
    assert!(read.messages.is_empty(), "{:?}", contents(&read));
    assert!(!read.exhausted, "nothing real in a step proves nothing");
    assert_eq!(
        fake.calls("conversations.history"),
        2,
        "one page and one more"
    );
    let mut cursor = read.next;
    let mut found = Vec::new();
    for _ in 0..20 {
        let Some(at) = cursor.take() else { break };
        let read = client
            .fetch_range(
                &slack_channel(),
                &ReadScope::Main,
                range,
                RangeOrder::NewestFirst,
                5,
                Some(&at),
            )
            .await
            .expect("read");
        found.splice(0..0, contents(&read));
        if read.exhausted {
            break;
        }
        cursor = read.next;
    }
    assert_eq!(
        found,
        (0..5).map(|i| format!("real {i}")).collect::<Vec<_>>()
    );
}

/// remote-ops-audit W10: oldest first, a window with an end is read up to that end and no
/// further, so a span costs what it holds, not what came after it.
#[tokio::test]
async fn slack_reads_a_span_oldest_first_without_reading_past_its_end() {
    let fake = Fake::start(slack_history(10, 30, 400), 20).await;
    let client = fake.client();
    let range = TimeRange {
        since_ms: slack_ms(10_000),
        until_ms: Some(slack_ms(20_000)),
    };
    let read = client
        .fetch_range(
            &slack_channel(),
            &ReadScope::Main,
            range,
            RangeOrder::OldestFirst,
            11,
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        contents(&read),
        (0..11).map(|i| format!("in {i}")).collect::<Vec<_>>()
    );
    assert!(!read.exhausted, "19 more are in the window");
    let calls = fake.requests("conversations.history");
    assert_eq!(
        calls.len(),
        2,
        "30 rows at 20 a page, none of the 400 after: {calls:?}"
    );
    for call in &calls {
        assert_eq!(
            call.get("latest").map(String::as_str),
            Some(ts(20_000, 0).as_str()),
            "bounded by the window's end"
        );
    }
    let mut walked = contents(&read);
    let mut cursor = read.next;
    while let Some(at) = cursor.take() {
        let read = client
            .fetch_range(
                &slack_channel(),
                &ReadScope::Main,
                range,
                RangeOrder::OldestFirst,
                11,
                Some(&at),
            )
            .await
            .expect("read");
        walked.extend(contents(&read));
        if read.exhausted {
            break;
        }
        cursor = read.next;
    }
    assert_eq!(
        walked,
        (0..30).map(|i| format!("in {i}")).collect::<Vec<_>>()
    );
    assert!(fake
        .requests("conversations.history")
        .iter()
        .all(|call| call.get("latest").map(String::as_str) == Some(ts(20_000, 0).as_str())));
}

/// A thread is read by time through `conversations.replies`, in its own order, from its own
/// cursor; a whole history with replies is refused rather than guessed.
#[tokio::test]
async fn slack_reads_a_threads_window_through_its_replies() {
    let mut state = FakeState::default();
    let mut root = profiled(&ts(0, 0), "UADA00001", "Ada", "root");
    let replies: Vec<(String, String)> = (0..50)
        .map(|i| (ts(100 + i, 0), format!("reply {i}")))
        .collect();
    thread(&mut state, SLACK_CH, &mut root, &replies);
    state.history.insert(SLACK_CH.to_owned(), vec![root]);
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let range = TimeRange {
        since_ms: slack_ms(110),
        until_ms: Some(slack_ms(140)),
    };
    let scope = ReadScope::Thread(ts(0, 0));
    let read = client
        .fetch_range(
            &slack_channel(),
            &scope,
            range,
            RangeOrder::OldestFirst,
            100,
            None,
        )
        .await
        .expect("read");
    assert_eq!(
        contents(&read),
        (10..40).map(|i| format!("reply {i}")).collect::<Vec<_>>()
    );
    assert!(read.exhausted);
    let calls = fake.requests("conversations.replies");
    assert_eq!(calls.len(), 2, "30 replies at 20 a page: {calls:?}");
    for call in &calls {
        assert_eq!(call.get("ts").map(String::as_str), Some(ts(0, 0).as_str()));
        assert_eq!(
            call.get("oldest").map(String::as_str),
            Some(ts(110, 0).as_str())
        );
        assert!(call.contains_key("latest"));
    }
    assert_eq!(fake.calls("conversations.history"), 0);

    let error = client
        .fetch_range(
            &slack_channel(),
            &ReadScope::Flat,
            range,
            RangeOrder::OldestFirst,
            100,
            None,
        )
        .await
        .expect_err("refused");
    assert!(matches!(error.cause(), ChatError::Refused(_)), "{error}");
}

/// A Slack deployment built from configuration exactly as `main` builds one, its one channel the
/// conversation the Slack fixtures fill.
fn slack_deployment(fake: &Fake) -> vibe_talk::state::AppState {
    let text = format!(
        r#"
[auth]
read_token = "{read}"
write_token = "{write}"

[[providers]]
key = "slack"
kind = "slack"
api_base = "{base}"
token = "{token}"

[[channels]]
id = "{SLACK_CH}"
label = "team"
writable = false
"#,
        read = READ_TOKEN,
        write = vibe_talk::testing::WRITE_TOKEN,
        base = fake.base,
        token = slack_fake::TOKEN,
    );
    let (mut state, _discord, _store) = vibe_talk::testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    state
}

fn slack_id(ts: &str) -> Value {
    json!(vibe_talk::slack::message_id_from_ts(ts)
        .expect("encodable")
        .as_str())
}

/// remote-ops-audit W10 proof: `/count` since an instant on Slack, with 150 messages since then
/// and 400 before, is eight `conversations.history` calls, every one with `oldest` at that instant
/// and `latest` pinned, and stops exactly there. It was ten before, walking back past the instant
/// a hundred at a time.
#[tokio::test]
async fn a_slack_count_since_an_instant_reads_that_window_and_nothing_older() {
    let fake = Fake::start(slack_history(400, 150, 0), 20).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let base = format!("/api/v1/channels/{SLACK_CH}");
    let (status, body) = get(
        &router,
        &format!("{base}/count?since={}", iso(slack_ms(10_000))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 150, "{body}");
    assert_eq!(body["at_least"], false, "Slack said has_more: false");
    assert_eq!(body["newest_seen"], slack_id(&ts(10_149, 0)));
    assert_eq!(body["oldest_seen"], slack_id(&ts(10_000, 0)));
    let calls = fake.requests("conversations.history");
    assert_eq!(calls.len(), 8, "{calls:?}");
    let latest = calls[0].get("latest").cloned().expect("latest is set");
    for call in &calls {
        assert_eq!(
            call.get("oldest").map(String::as_str),
            Some(ts(10_000, 0).as_str())
        );
        assert_eq!(call.get("latest"), Some(&latest));
        assert_eq!(call.get("inclusive").map(String::as_str), Some("true"));
    }

    // The cap still bounds what is read, and says the answer is a lower bound.
    let (status, body) = get(
        &router,
        &format!("{base}/count?since={}&cap=50", iso(slack_ms(10_000))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 50, "{body}");
    assert_eq!(body["at_least"], true);
    assert_eq!(
        fake.calls("conversations.history"),
        8 + 3,
        "20, 20 and the 10 still wanted"
    );
}

/// `#3468`: hidden system traffic doesn't spend a native range count's cap.
///
/// Weekly roots stand at both ends of a ten-row span, with a transcript root and a placeholder
/// inside it, and the caps sit where a gate and a subtraction part ways. The deployment has a
/// store but no message cache, and the store starts empty, so the first count can class the
/// roots only from the fixed titles standing in the rows it read itself. Main carries each
/// answered thread's root alone, transcripts keep counting, and placeholders keep spending the
/// cap because they're rows this reader may see. Both seen ids stay raw, so either end may be
/// the hidden root the walk actually reached.
#[tokio::test]
async fn a_slack_range_count_reads_past_hidden_roots_instead_of_subtracting_them() {
    let mut state = FakeState::default();
    let mut list: Vec<Value> = (0..5)
        .map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("old {i}")))
        .collect();
    let weekly = |state: &mut FakeState, seconds: i64, week: &str| {
        let title = vibe_talk::system_threads::glossary_definition_title(week);
        let mut root = profiled(&ts(seconds, 0), "UVIBETALK", "vibe-talk", &title);
        thread(
            state,
            SLACK_CH,
            &mut root,
            &[
                (
                    ts(seconds, 100_000),
                    "Definition request: what does moonbase mean here?".to_owned(),
                ),
                (
                    ts(seconds, 200_000),
                    "Definition answer: moonbase is the nightly cache sweep.".to_owned(),
                ),
            ],
        );
        root
    };
    list.push(weekly(&mut state, 10_000, "2026-09-13"));
    list.push(profiled(
        &ts(10_001, 0),
        "UADA00001",
        "Ada",
        "ordinary first",
    ));
    let mut trace = profiled(
        &ts(10_002, 0),
        "UAGENT001",
        "coding agent",
        "liaison main session trace, 2026-09-20 ET",
    );
    thread(
        &mut state,
        SLACK_CH,
        &mut trace,
        &[(ts(10_002, 100_000), "thinking about the sweep".to_owned())],
    );
    list.push(trace);
    list.push(profiled(
        &ts(10_003, 0),
        "UAGENT001",
        "coding agent",
        "Working…",
    ));
    list.extend(
        (10_004..10_009).map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("ordinary {i}"))),
    );
    list.push(weekly(&mut state, 10_009, "2026-09-20"));
    state.history.insert(SLACK_CH.to_owned(), list);
    let fake = Fake::start(state, 20).await;
    let deployment = slack_deployment(&fake);
    assert!(
        !deployment.message_cache.cache_open(),
        "this proof needs rows the provider read, not a copy"
    );
    assert!(
        deployment
            .store
            .system_threads(&slack_channel())
            .await
            .expect("system rows")
            .is_empty(),
        "the store already classed a thread, so a title wouldn't be what's tested"
    );
    let router = vibe_talk::http::router(deployment);
    let base = format!(
        "/api/v1/channels/{SLACK_CH}/count?since={}",
        iso(slack_ms(10_000))
    );
    let history = |fake: &Fake| fake.calls("conversations.history");

    // Eight rows are visible. At a cap of exactly eight the first step reads eight raw rows,
    // one of them the newest weekly root, so a gate asks for one more and reaches every visible
    // row. Subtracting the root afterwards would stop after that first call with six counted.
    let calls = history(&fake);
    let (status, body) = get(&router, &format!("{base}&cap=8")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counted"], 7,
        "six ordinary rows and the trace root: {body}"
    );
    assert_eq!(
        body["noise"], 1,
        "the placeholder still spends the cap: {body}"
    );
    assert_eq!(
        body["at_least"], true,
        "the visible ceiling stopped it with the oldest root unread: {body}"
    );
    assert_eq!(body["oldest_seen"], slack_id(&ts(10_001, 0)), "{body}");
    assert_eq!(
        body["newest_seen"],
        slack_id(&ts(10_009, 0)),
        "newest_seen is raw and may be hidden: {body}"
    );
    assert_eq!(history(&fake) - calls, 2, "the gate read one step further");

    // One more visible row of ceiling lets the second step reach the oldest weekly root, and
    // Slack then proves the window exhausted. A subtraction would never make that call, so it
    // would leave at_least standing for a span the count could have finished.
    let calls = history(&fake);
    let (status, body) = get(&router, &format!("{base}&cap=9")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 7, "{body}");
    assert_eq!(body["noise"], 1, "{body}");
    assert_eq!(
        body["at_least"], false,
        "Slack said has_more: false: {body}"
    );
    assert_eq!(
        body["oldest_seen"],
        slack_id(&ts(10_000, 0)),
        "oldest_seen is raw at this end too: {body}"
    );
    assert_eq!(body["newest_seen"], slack_id(&ts(10_009, 0)), "{body}");
    assert_eq!(history(&fake) - calls, 2, "nine raw rows, then the root");

    // Shown, the same ceiling of nine is spent by the nine newest raw rows, so the count stops
    // in one call and says it's a floor. Only the flag changed between these two answers.
    let calls = history(&fake);
    let (status, body) = get(&router, &format!("{base}&cap=9&include_system=true")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counted"], 8,
        "the newest weekly root counts now: {body}"
    );
    assert_eq!(body["noise"], 1, "{body}");
    assert_eq!(body["at_least"], true, "{body}");
    assert_eq!(body["oldest_seen"], slack_id(&ts(10_001, 0)), "{body}");
    assert_eq!(body["newest_seen"], slack_id(&ts(10_009, 0)), "{body}");
    assert_eq!(history(&fake) - calls, 1, "shown rows spend the cap");

    // And with room for all ten, the flagged count is exact: both roots, the trace root, and
    // the ordinary work, with no reply from any thread in a Main range.
    let calls = history(&fake);
    let (status, body) = get(&router, &format!("{base}&cap=10&include_system=true")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 9, "{body}");
    assert_eq!(body["noise"], 1, "{body}");
    assert_eq!(body["at_least"], false, "{body}");
    assert_eq!(body["oldest_seen"], slack_id(&ts(10_000, 0)), "{body}");
    assert_eq!(history(&fake) - calls, 1);
    assert_eq!(
        fake.calls("conversations.replies"),
        0,
        "a Main range count never opens a thread"
    );
}

/// A provider that reads by time itself and carries replies in Main, as a bridge's pages do.
/// Its page read refuses, so a count that falls back to the backward walk fails rather than
/// passing for the range count's answer.
struct NativeReplies {
    inner: Arc<FakeDiscord>,
    ranges: Mutex<usize>,
}

#[async_trait]
impl ChatClient for NativeReplies {
    fn provider_name(&self) -> &str {
        "Native Replies"
    }

    fn supports_threading(&self) -> bool {
        true
    }

    fn read_caps(&self, _channel: &ChannelId) -> ReadCaps {
        ReadCaps {
            range: Support::Native,
            ..ReadCaps::default()
        }
    }

    async fn fetch_range(
        &self,
        channel: &ChannelId,
        _scope: &ReadScope,
        range: TimeRange,
        order: RangeOrder,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<RangeRead, ChatError> {
        *self.ranges.lock().expect("ranges") += 1;
        assert_eq!(order, RangeOrder::NewestFirst);
        let mut all: Vec<Message> = Vec::new();
        let mut before: Option<MessageId> = None;
        loop {
            let batch = self
                .inner
                .fetch_page(channel, 100, before.as_ref(), None)
                .await?;
            let Some(oldest) = batch.first().map(|message| message.id.clone()) else {
                break;
            };
            let short = batch.len() < 100;
            all.extend(batch);
            if short {
                break;
            }
            before = Some(oldest);
        }
        all.sort_by_key(|message| (message.created_ms().unwrap_or(i64::MAX), message.id.clone()));
        all.dedup_by(|next, kept| next.id == kept.id);
        let window: Vec<Message> = all
            .into_iter()
            .filter(|message| message.created_ms().is_some_and(|ms| range.contains(ms)))
            .collect();
        // The cursor is how many of the window's newest rows earlier steps returned.
        let returned: usize = cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
        let end = window.len().saturating_sub(returned);
        let start = end.saturating_sub(usize::from(limit.max(1)));
        Ok(RangeRead {
            messages: window[start..end].to_vec(),
            next: (start > 0).then(|| (window.len() - start).to_string()),
            exhausted: start == 0,
            ..RangeRead::default()
        })
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, ChatError> {
        self.inner.fetch_timeline(channel, request).await
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        _: &ChannelId,
        _: u16,
        _: Option<&MessageId>,
        _: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        Err(ChatError::Refused(
            "a range count never pages here".to_owned(),
        ))
    }

    async fn post_message(
        &self,
        _: &ChannelId,
        _: &str,
        _: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read only".to_owned()))
    }
}

/// `#3468`: a native range count places replies from their opening before it judges the cap
/// or exhaustion, since nothing older than `since` will ever arrive to class them.
///
/// Slack's Main carries roots alone, so the test above can't show this; a bridge's carries the
/// replies. Ten ordinary rows and the weekly title sit at the span's start under 150 replies,
/// and nothing reads the channel first, so neither the store nor a copy knows the thread.
#[tokio::test]
async fn a_range_count_places_replies_from_their_opening_before_judging_the_cap() {
    let at = |i: i64| BASE_MS + i * 1_000;
    let seed = |discord: &FakeDiscord| {
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let ordinary: Vec<_> = (0..10)
            .map(|i| discord.seed_at(&channel, "ada", &format!("ordinary {i}"), at(i)))
            .collect();
        let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
        let root = discord.seed_thread_at(
            &channel,
            "vibe-talk-bot",
            &title,
            "weekly-definitions",
            true,
            None,
            Some(at(10)),
        );
        let replies: Vec<_> = (0..150_i64)
            .map(|i| {
                discord.seed_thread_at(
                    &channel,
                    "coding agent",
                    &format!("Definition answer {i}"),
                    "weekly-definitions",
                    false,
                    Some(&root),
                    Some(at(11 + i)),
                )
            })
            .collect();
        (ordinary, replies)
    };
    let deployment = |discord: &Arc<FakeDiscord>, state: &mut vibe_talk::state::AppState| {
        let backend = Arc::new(NativeReplies {
            inner: Arc::clone(discord),
            ranges: Mutex::new(0),
        });
        state.replace_chat(Arc::clone(&backend) as Arc<dyn ChatClient>);
        backend
    };
    let base = format!("/api/v1/channels/{READ_CHANNEL}/count");

    // The cap: the first step asks for fifty and gets fifty replies, so the opening is the
    // only thing that can keep the count reading toward the ordinary rows.
    let (mut state, discord) = vibe_talk::testing::state();
    let (ordinary, replies) = seed(&discord);
    let backend = deployment(&discord, &mut state);
    let router = vibe_talk::http::router(state);
    let (status, body) = get(&router, &format!("{base}?since={}&cap=50", iso(at(0)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counted"], 10,
        "hidden replies spent a range count's cap: {body}"
    );
    assert_eq!(body["noise"], 0, "{body}");
    assert_eq!(
        body["at_least"], false,
        "the provider proved the window whole: {body}"
    );
    assert_eq!(body["oldest_seen"], ordinary[0].as_str(), "{body}");
    assert_eq!(body["newest_seen"], replies[149].as_str(), "{body}");
    assert!(
        *backend.ranges.lock().expect("ranges") > 1,
        "one range read means the cap stopped the count on replies alone"
    );

    // Exhaustion inside the replies, on a fresh server: fifty replies stand in the span and
    // no ordinary row does, so the exact total is zero rather than fifty.
    let (mut state, discord) = vibe_talk::testing::state();
    let (_ordinary, replies) = seed(&discord);
    deployment(&discord, &mut state);
    let router = vibe_talk::http::router(state);
    let (status, body) = get(&router, &format!("{base}?since={}&cap=500", iso(at(111)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["counted"], 0,
        "an exhausted span of weekly replies counted as ordinary work: {body}"
    );
    assert_eq!(body["at_least"], false, "{body}");
    assert_eq!(body["newest_seen"], replies[149].as_str(), "{body}");
}

/// A provider whose range steps are scripted and whose page may be stuck
/// (`#3468`), over the fake for everything else. The script's last step
/// repeats, which is what a cursor that doesn't move looks like.
struct ScriptedCount {
    inner: Arc<FakeDiscord>,
    ranges: Mutex<Vec<RangeRead>>,
    stuck_page: Option<Vec<Message>>,
}

#[async_trait]
impl ChatClient for ScriptedCount {
    fn provider_name(&self) -> &str {
        "Scripted Count"
    }

    fn supports_threading(&self) -> bool {
        true
    }

    fn read_caps(&self, _channel: &ChannelId) -> ReadCaps {
        ReadCaps {
            range: Support::Native,
            ..ReadCaps::default()
        }
    }

    async fn fetch_range(
        &self,
        _channel: &ChannelId,
        _scope: &ReadScope,
        _range: TimeRange,
        _order: RangeOrder,
        _limit: u16,
        _cursor: Option<&str>,
    ) -> Result<RangeRead, ChatError> {
        let mut ranges = self.ranges.lock().expect("ranges");
        Ok(if ranges.len() > 1 {
            ranges.remove(0)
        } else {
            ranges[0].clone()
        })
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &vibe_talk::threads::TimelineRequest,
    ) -> Result<vibe_talk::threads::TimelinePage, ChatError> {
        self.inner.fetch_timeline(channel, request).await
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        self.inner.identity().await
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        match &self.stuck_page {
            Some(page) => Ok(page.clone()),
            None => self.inner.fetch_page(channel, limit, before, after).await,
        }
    }

    async fn post_message(
        &self,
        _channel: &ChannelId,
        _content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Err(ChatError::Refused("read only".to_owned()))
    }
}

/// `#3468`: a range count that declines doesn't hand the walk behind it a
/// fresh opening bound, and a cursor that doesn't move can't inflate a
/// floor on either walk.
#[tokio::test]
async fn a_declined_range_count_keeps_its_opening_bound_and_stuck_cursors_count_once() {
    let at = |i: i64| BASE_MS + i * 1_000;
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let base = format!("/api/v1/channels/{READ_CHANNEL}/count");
    let deployment = |state: &mut vibe_talk::state::AppState,
                      discord: &Arc<FakeDiscord>,
                      ranges: Vec<RangeRead>,
                      stuck_page: Option<Vec<Message>>| {
        state.replace_chat(Arc::new(ScriptedCount {
            inner: Arc::clone(discord),
            ranges: Mutex::new(ranges),
            stuck_page,
        }) as Arc<dyn ChatClient>);
    };

    // The decline. Twenty-five definition replies meet the cap on the
    // first range step, so their openings spend the whole bound before
    // the next step turns out to be emulated. The page walk that takes
    // over meets every reply beside one ordinary thread's, with every
    // root below its only batch. That thread stays unplaced only if the
    // bound survived the decline; a fresh one would open it and answer
    // an exact one.
    let (mut state, discord) = vibe_talk::testing::state();
    let mut weekly_replies = Vec::new();
    for i in 0..25_i64 {
        let title =
            vibe_talk::system_threads::glossary_definition_title(&format!("2025-01-{:02}", i + 1));
        let thread = format!("weekly-{i:02}");
        let root = discord.seed_thread_at(
            &channel,
            "vibe-talk-bot",
            &title,
            &thread,
            true,
            None,
            Some(at(i)),
        );
        weekly_replies.push((thread, root));
    }
    let ordinary_root = discord.seed_thread_at(
        &channel,
        "ada",
        "ordinary root",
        "ordinary-thread",
        true,
        None,
        Some(at(25)),
    );
    for i in 0..74_i64 {
        discord.seed_at(&channel, "ada", &format!("before the span {i}"), at(26 + i));
    }
    let mut first = Vec::new();
    for (i, (thread, root)) in weekly_replies.iter().enumerate() {
        let reply = discord.seed_thread_at(
            &channel,
            "coding agent",
            &format!("Definition answer {i}"),
            thread,
            false,
            Some(root),
            Some(at(100 + i as i64)),
        );
        first.push(discord.message(&reply).expect("the fake holds it"));
    }
    discord.seed_thread_at(
        &channel,
        "ada",
        "ordinary work",
        "ordinary-thread",
        false,
        Some(&ordinary_root),
        Some(at(125)),
    );
    deployment(
        &mut state,
        &discord,
        vec![
            RangeRead {
                messages: first,
                next: Some("more".to_owned()),
                ..RangeRead::default()
            },
            RangeRead {
                emulated: true,
                ..RangeRead::default()
            },
        ],
        None,
    );
    let router = vibe_talk::http::router(state);
    let (status, body) = get(&router, &format!("{base}?since={}&cap=25", iso(at(100)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["counted"].clone(), body["at_least"].clone()),
        (json!(0), json!(true)),
        "the walk behind a declined range count got a fresh opening bound: {body}"
    );

    // A range cursor that doesn't move. Sixteen steps of the same ten
    // rows are ten messages and a bound, not a floor of a hundred and
    // sixty that `at_least` would only make worse.
    let (mut state, discord) = vibe_talk::testing::state();
    let rows: Vec<Message> = (0..10_i64)
        .map(|i| {
            let id = discord.seed_at(&channel, "ada", &format!("ordinary {i}"), at(i));
            discord.message(&id).expect("the fake holds it")
        })
        .collect();
    deployment(
        &mut state,
        &discord,
        vec![RangeRead {
            messages: rows,
            next: Some("stuck".to_owned()),
            ..RangeRead::default()
        }],
        None,
    );
    let router = vibe_talk::http::router(state);
    let (status, body) = get(&router, &format!("{base}?since={}&cap=500", iso(at(0)))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["counted"].clone(), body["at_least"].clone()),
        (json!(10), json!(true)),
        "a stuck range cursor inflated the floor: {body}"
    );

    // The page walk's version: a full batch that comes back however far
    // back the walk asks. Its step bound ends it, the rows count once.
    let (mut state, discord) = vibe_talk::testing::state();
    let page: Vec<Message> = (0..100_i64)
        .map(|i| {
            let id = discord.seed_at(&channel, "ada", &format!("ordinary {i}"), at(i));
            discord.message(&id).expect("the fake holds it")
        })
        .collect();
    deployment(&mut state, &discord, vec![RangeRead::default()], Some(page));
    let router = vibe_talk::http::router(state);
    let (status, body) = get(&router, &format!("{base}?cap=500")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (body["counted"].clone(), body["at_least"].clone()),
        (json!(100), json!(true)),
        "a stuck page inflated the floor: {body}"
    );
}

/// remote-ops-audit W10: `/page` through a span with an end on Slack reads the span, never what
/// came after it. Before, each step read from `since` to now — up to ten pages and then narrowing
/// probes — and trimmed the rest away.
#[tokio::test]
async fn a_slack_page_walk_through_a_span_reads_the_span_and_nothing_after_it() {
    let fake = Fake::start(slack_history(10, 30, 400), 20).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let until = iso(slack_ms(20_000));
    let mut query = format!(
        "/api/v1/channels/{SLACK_CH}/page?since={}&until={until}&limit=10",
        iso(slack_ms(10_000))
    );
    let mut walked: Vec<String> = Vec::new();
    for step in 0..10 {
        let (status, body) = get(&router, &query).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        walked.extend(
            body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .map(|m| m["content"].as_str().expect("content").to_owned()),
        );
        if step == 0 {
            assert_eq!(body["has_more"], true);
            assert_eq!(
                fake.calls("conversations.history"),
                2,
                "30 rows at 20 a page, none of the 400 after the span"
            );
        }
        let Some(next) = body["next_since"].as_str() else {
            break;
        };
        query = format!(
            "/api/v1/channels/{SLACK_CH}/page?since={}&until={until}&limit=10",
            next.replace(':', "%3A")
        );
    }
    assert_eq!(
        walked,
        (0..30).map(|i| format!("in {i}")).collect::<Vec<_>>()
    );
    let calls = fake.requests("conversations.history");
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls
        .iter()
        .all(|call| call.get("latest").map(String::as_str) == Some(ts(20_000, 0).as_str())));
}

/// remote-ops-audit W10: a span with no end on Slack is read from `since` to now, and when that is
/// more than one window, a step can stop short of what follows. Such a step says there may be more,
/// so the walk reaches every message instead of ending early. Before, a step of three messages out
/// of a window of 430 answered `has_more: false`.
#[tokio::test]
async fn a_slack_page_walk_with_no_end_never_stops_short_of_the_newest_message() {
    let fake = Fake::start(slack_history(10, 30, 400), 20).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let mut query = format!(
        "/api/v1/channels/{SLACK_CH}/page?since={}&limit=50",
        iso(slack_ms(10_000))
    );
    let mut walked: Vec<String> = Vec::new();
    let mut steps = 0;
    loop {
        let (status, body) = get(&router, &query).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        steps += 1;
        walked.extend(
            body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .map(|m| m["content"].as_str().expect("content").to_owned()),
        );
        let Some(next) = body["next_since"].as_str() else {
            assert_eq!(body["has_more"], false);
            break;
        };
        assert!(steps < 200, "the walk ends");
        query = format!(
            "/api/v1/channels/{SLACK_CH}/page?since={}&limit=50",
            next.replace(':', "%3A")
        );
    }
    let expected: Vec<String> = (0..30)
        .map(|i| format!("in {i}"))
        .chain((0..400).map(|i| format!("new {i}")))
        .collect();
    assert_eq!(walked.len(), expected.len(), "after {steps} steps");
    assert_eq!(walked, expected);
}

/// A Slack `ts` for an instant in milliseconds since the epoch.
fn slack_ts_at(ms: i64) -> String {
    format!("{}.{:06}", ms.div_euclid(1000), ms.rem_euclid(1000) * 1000)
}

/// Fix round 1 of remote-ops-audit W10 `#287 bulk-reads`: a window with no end runs to Slack's now,
/// not this host's. With Slack's clock 20 s ahead, the newest message is stamped 20 s past this
/// host's present. A recent read, which names no `latest`, has it; the range read, the count since
/// an instant and the walk through a span must have it too, rather than drop it and still call the
/// window exhausted.
#[tokio::test]
async fn a_slack_window_with_no_end_keeps_a_message_stamped_ahead_of_this_hosts_clock() {
    let now = jiff::Timestamp::now().as_millisecond();
    let mut state = FakeState::default();
    state.history.insert(
        SLACK_CH.to_owned(),
        vec![
            profiled(
                &slack_ts_at(now - 120_000),
                "UADA00001",
                "Ada",
                "two minutes ago",
            ),
            profiled(
                &slack_ts_at(now - 30_000),
                "UADA00001",
                "Ada",
                "thirty seconds ago",
            ),
            profiled(
                &slack_ts_at(now + 20_000),
                "UADA00001",
                "Ada",
                "just now, by Slack's clock",
            ),
        ],
    );
    let fake = Fake::start(state, 20).await;
    let client = fake.client();
    let since = now - 60_000;
    let expected = ["thirty seconds ago", "just now, by Slack's clock"];
    let recent: Vec<String> = client
        .fetch_recent(&slack_channel(), 50)
        .await
        .expect("recent")
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert!(
        recent.iter().any(|c| c == expected[1]),
        "a recent read has it: {recent:?}"
    );
    for order in [RangeOrder::NewestFirst, RangeOrder::OldestFirst] {
        let read = client
            .fetch_range(
                &slack_channel(),
                &ReadScope::Main,
                TimeRange {
                    since_ms: since,
                    until_ms: None,
                },
                order,
                50,
                None,
            )
            .await
            .expect("range read");
        assert_eq!(contents(&read), expected, "{order:?}");
        assert!(read.exhausted, "{order:?}");
    }

    let router = vibe_talk::http::router(slack_deployment(&fake));
    let base = format!("/api/v1/channels/{SLACK_CH}");
    let (status, body) = get(&router, &format!("{base}/count?since={}", iso(since))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 2, "{body}");
    assert_eq!(body["at_least"], false, "{body}");
    let (status, body) = get(
        &router,
        &format!("{base}/page?since={}&limit=10", iso(since)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let paged: Vec<&str> = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["content"].as_str().expect("content"))
        .collect();
    assert_eq!(paged, expected, "{body}");
    assert_eq!(body["has_more"], false, "{body}");
}

/// A loopback bridge that serves range reads of one channel from a fixed list, and records every
/// request it is sent.
async fn range_bridge(messages: Vec<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        let messages = messages.clone();
        async move {
            let asked = uri.to_string();
            log.lock().expect("log").push(asked.clone());
            if asked.contains("since=") {
                axum::Json(json!({"messages": messages, "next": null, "exhausted": true}))
            } else {
                axum::Json(Value::Array(messages))
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base, seen)
}

fn bridge_wire(ms: i64, content: &str) -> Value {
    json!({
        "id": MessageId::at_time_ms(ms).as_str(),
        "channel_id": READ_CHANNEL,
        "content": content,
        "timestamp": vibe_talk::clock::iso_from_ms(ms),
        "author": { "id": "7", "username": "bridge", "bot": false }
    })
}

fn bridge_deployment(base: &str, extra: &str) -> vibe_talk::state::AppState {
    let text = vibe_talk::testing::config_toml().replace(
        "[discord]",
        &format!("[discord]\nthread_api = \"bridge\"\napi_base = \"{base}\"\n{extra}"),
    );
    let (mut state, _discord, _store) = vibe_talk::testing::state_with_store_from_toml(&text);
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    state
}

/// remote-ops-audit W10 `#287 bulk-reads`: a bridge configured with `range_reads` answers a count
/// since an instant with one range read, and its word that the window is exhausted makes the count
/// exact. Without the setting, the same count is the backward walk of `/messages` it always was,
/// and the bridge is never sent the request it may not serve.
#[tokio::test]
async fn a_bridge_reads_a_count_window_itself_only_when_configured_to() {
    let since = BASE_MS + 10 * MINUTE_MS;
    let messages = vec![
        bridge_wire(since, "on the edge"),
        bridge_wire(since + MINUTE_MS, "inside"),
        bridge_wire(since + 2 * MINUTE_MS, "newest"),
    ];
    let query = format!("/api/v1/channels/{READ_CHANNEL}/count?since={}", iso(since));

    let (base, seen) = range_bridge(messages.clone()).await;
    let router = vibe_talk::http::router(bridge_deployment(&base, "range_reads = true"));
    let (status, body) = get(&router, &query).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 3, "{body}");
    assert_eq!(
        body["at_least"], false,
        "the bridge said the window is exhausted"
    );
    let asked = seen.lock().expect("log").clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].starts_with(&format!(
            "/channels/{READ_CHANNEL}/messages?since={}&order=newest&limit=",
            vibe_talk::clock::iso_from_ms(since).replace(':', "%3A")
        )),
        "{asked:?}"
    );

    let (base, seen) = range_bridge(messages).await;
    let router = vibe_talk::http::router(bridge_deployment(&base, ""));
    let (status, body) = get(&router, &query).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 3, "{body}");
    let asked = seen.lock().expect("log").clone();
    assert_eq!(
        asked,
        [format!("/channels/{READ_CHANNEL}/messages?limit=100")],
        "the walk back it always was"
    );
}

/// A loopback bridge whose range reads answer `window` from a copy it could not bring up to date
/// (`as_of`), while its plain message list, the read `/page` and `/count` always made, has
/// `current`. Records every request it is sent.
async fn stale_range_bridge(
    window: Vec<Value>,
    current: Vec<Value>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        let (window, current) = (window.clone(), current.clone());
        async move {
            let asked = uri.to_string();
            log.lock().expect("log").push(asked.clone());
            if asked.contains("since=") {
                axum::Json(json!({
                    "messages": window,
                    "next": null,
                    "exhausted": true,
                    "as_of": "2026-08-17T21:00:00Z"
                }))
            } else {
                axum::Json(Value::Array(current))
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base, seen)
}

/// remote-ops-audit section 4.3 `#287 bulk-reads`: never serve anything older than today's read
/// would. A bridge that answers a window from a copy it could not bring up to date says so with
/// `as_of`, and may be missing what was said since; `/count` and `/page` then make the read they
/// always made instead of answering from that copy, at the cost of the wasted request.
#[tokio::test]
async fn a_bridge_window_from_an_older_copy_is_read_again_as_it_always_was() {
    let since = BASE_MS + 10 * MINUTE_MS;
    let current = vec![
        bridge_wire(since, "on the edge"),
        bridge_wire(since + MINUTE_MS, "inside"),
        bridge_wire(since + 2 * MINUTE_MS, "said after the copy"),
    ];
    let window = current[..2].to_vec();
    let (base, seen) = stale_range_bridge(window, current).await;
    let router = vibe_talk::http::router(bridge_deployment(&base, "range_reads = true"));
    let range_request = format!(
        "/channels/{READ_CHANNEL}/messages?since={}",
        vibe_talk::clock::iso_from_ms(since).replace(':', "%3A")
    );

    let (status, body) = get(
        &router,
        &format!("/api/v1/channels/{READ_CHANNEL}/count?since={}", iso(since)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counted"], 3, "not the older copy's 2: {body}");
    let asked = std::mem::take(&mut *seen.lock().expect("log"));
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].starts_with(&range_request), "{asked:?}");
    assert_eq!(
        asked[1],
        format!("/channels/{READ_CHANNEL}/messages?limit=100"),
        "then the walk back it always was"
    );

    let (status, body) = get(
        &router,
        &format!(
            "/api/v1/channels/{READ_CHANNEL}/page?since={}&limit=10",
            iso(since)
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let said: Vec<&str> = body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["content"].as_str().expect("content"))
        .collect();
    assert_eq!(said, ["on the edge", "inside", "said after the copy"]);
    let asked = std::mem::take(&mut *seen.lock().expect("log"));
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].starts_with(&range_request), "{asked:?}");
    assert!(
        asked[1].starts_with(&format!(
            "/channels/{READ_CHANNEL}/messages?limit=11&after="
        )),
        "then the page after `since` it always was: {asked:?}"
    );
}

/// How a loopback bridge without range reads answers one.
#[derive(Clone, Copy, Debug)]
enum Unserved {
    /// The HTTP status of an adapter that has no such route, or refuses the method.
    Status(u16),
    /// The plain message list of an adapter that ignored the window and answered `/messages`.
    PlainList,
    /// A channel the bridge does not know: `404` to every read of it, range read or not.
    UnknownChannel,
}

/// A loopback bridge that serves the plain message list as it always did, and answers a range read
/// as `unserved` says. Records every request it is sent.
async fn unserving_range_bridge(
    messages: Vec<Value>,
    unserved: Unserved,
) -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::response::IntoResponse as _;

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        let messages = messages.clone();
        async move {
            let asked = uri.to_string();
            log.lock().expect("log").push(asked.clone());
            match unserved {
                Unserved::Status(status) if asked.contains("since=") => (
                    StatusCode::from_u16(status).expect("status"),
                    axum::Json(json!({"detail": "Not Found"})),
                )
                    .into_response(),
                Unserved::UnknownChannel => (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"detail": "Unknown Channel"})),
                )
                    .into_response(),
                _ => axum::Json(Value::Array(messages)).into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base, seen)
}

/// Which of `/count?since=` and `/page?since=` [`count_and_page`] asks first.
#[derive(Clone, Copy, Debug)]
enum First {
    Count,
    Page,
}

/// What `/count?since=` and `/page?since=` answered, the fields a caller reads, asking `first`
/// first: what one route learns of a bridge (that it does not serve range reads, say) can change
/// how the other reads it.
async fn count_and_page(router: &axum::Router, since: i64, first: First) -> (Value, Value) {
    let count = || async {
        let (status, count) = get(
            router,
            &format!("/api/v1/channels/{READ_CHANNEL}/count?since={}", iso(since)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{count}");
        count
    };
    let page = || async {
        let (status, page) = get(
            router,
            &format!(
                "/api/v1/channels/{READ_CHANNEL}/page?since={}&limit=10",
                iso(since)
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        page
    };
    let (count, page) = match first {
        First::Count => {
            let count = count().await;
            (count, page().await)
        }
        First::Page => {
            let page = page().await;
            (count().await, page)
        }
    };
    let ids = |list: &Value| -> Vec<String> {
        list.as_array()
            .expect("messages")
            .iter()
            .map(|m| m["id"].as_str().expect("id").to_owned())
            .collect()
    };
    (
        json!({
            "counted": count["counted"],
            "at_least": count["at_least"],
            "newest_seen": count["newest_seen"],
            "oldest_seen": count["oldest_seen"],
        }),
        json!({
            "ids": ids(&page["messages"]),
            "has_more": page["has_more"],
            "next_since": page["next_since"],
        }),
    )
}

/// Fix round 1 of remote-ops-audit W10 `#287 bulk-reads`: a bridge configured with `range_reads`
/// whose adapter does not serve them (rolled back, say) answers `404`, `405` or `501`, or the plain
/// message list. `/count` and `/page` then answer exactly what they answer with the setting off,
/// from the reads they always made, rather than fail. The bridge is not asked for a range read
/// again while that is remembered, so the next reads cost what they cost with the setting off.
///
/// Fix round 2: each route is asked FIRST on a deployment of its own, so each answers the step the
/// bridge did not serve itself, before anything is remembered. Asked second, a route only ever
/// read a bridge already known not to serve range reads, and `/page`'s reading of an unserved step
/// as the setting off reads it (rather than as a native step, which says `has_more` on a short one)
/// went untested.
#[tokio::test]
async fn a_bridge_that_does_not_serve_range_reads_is_read_as_before() {
    let since = BASE_MS + 10 * MINUTE_MS;
    let messages = vec![
        bridge_wire(since - MINUTE_MS, "before"),
        bridge_wire(since, "on the edge"),
        bridge_wire(since + MINUTE_MS, "newest"),
    ];
    let channel = ChannelId(READ_CHANNEL.to_owned());

    let (base, seen) = unserving_range_bridge(messages.clone(), Unserved::Status(404)).await;
    let state = bridge_deployment(&base, "");
    assert_eq!(state.chat.read_caps(&channel).range, Support::Emulated);
    let router = vibe_talk::http::router(state);
    let today = count_and_page(&router, since, First::Count).await;
    assert_eq!(today.0["counted"], 2, "{today:?}");
    let today_asked = std::mem::take(&mut *seen.lock().expect("log"));
    assert!(today_asked.iter().all(|asked| !asked.contains("since=")));

    for unserved in [
        Unserved::Status(404),
        Unserved::Status(405),
        Unserved::Status(501),
        Unserved::PlainList,
    ] {
        let (base, seen) = unserving_range_bridge(messages.clone(), unserved).await;
        let router = vibe_talk::http::router(bridge_deployment(&base, "range_reads = true"));
        assert_eq!(
            count_and_page(&router, since, First::Page).await,
            today,
            "{unserved:?}: `/page` first gives the answers made without the setting"
        );
        let asked = std::mem::take(&mut *seen.lock().expect("log"));
        assert_eq!(
            asked
                .iter()
                .filter(|asked| asked.contains("since="))
                .count(),
            1,
            "{unserved:?}: asked once, by `/page`, then remembered: {asked:?}"
        );
        assert!(asked[0].contains("since="), "{unserved:?}: {asked:?}");

        let (base, seen) = unserving_range_bridge(messages.clone(), unserved).await;
        let state = bridge_deployment(&base, "range_reads = true");
        let chat = Arc::clone(&state.chat);
        assert_eq!(chat.read_caps(&channel).range, Support::Native);
        let router = vibe_talk::http::router(state);
        assert_eq!(
            count_and_page(&router, since, First::Count).await,
            today,
            "{unserved:?}: `/count` first gives the answers made without the setting"
        );
        let asked = std::mem::take(&mut *seen.lock().expect("log"));
        assert_eq!(
            asked
                .iter()
                .filter(|asked| asked.contains("since="))
                .count(),
            1,
            "{unserved:?}: asked once, then remembered: {asked:?}"
        );
        assert!(asked[0].contains("since="), "{unserved:?}: {asked:?}");
        assert_eq!(
            chat.read_caps(&channel).range,
            Support::Emulated,
            "{unserved:?}: diagnostics say the bridge's range reads are emulated meanwhile"
        );

        // Remembered: the same reads again cost exactly what they cost without the setting.
        assert_eq!(
            count_and_page(&router, since, First::Count).await,
            today,
            "{unserved:?}"
        );
        let again = std::mem::take(&mut *seen.lock().expect("log"));
        assert_eq!(again, today_asked, "{unserved:?}");
    }
}

/// Fix round 1 of remote-ops-audit W10 `#287 bulk-reads`: only a bridge that shows it lacks the
/// route is read as before. A channel it does not know fails as it does with the setting off, and
/// proves nothing about the bridge, so nothing is remembered. A step that continued the bridge's
/// own cursor and was not served starts from the window's edge, never handing the bridge's cursor
/// to `/messages`, and says it is emulated so its caller starts over.
#[tokio::test]
async fn only_a_bridge_without_the_route_has_its_range_reads_made_as_before() {
    let since = BASE_MS + 10 * MINUTE_MS;
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let messages = vec![bridge_wire(since, "on the edge")];
    let count = format!("/api/v1/channels/{READ_CHANNEL}/count?since={}", iso(since));

    let (base, _seen) = unserving_range_bridge(messages.clone(), Unserved::UnknownChannel).await;
    let today = get(
        &vibe_talk::http::router(bridge_deployment(&base, "")),
        &count,
    )
    .await;
    assert_eq!(today.0, StatusCode::BAD_GATEWAY, "{today:?}");
    let state = bridge_deployment(&base, "range_reads = true");
    let chat = Arc::clone(&state.chat);
    let unknown = get(&vibe_talk::http::router(state), &count).await;
    assert_eq!(unknown, today, "fails as it does with the setting off");
    assert_eq!(
        chat.read_caps(&channel).range,
        Support::Native,
        "an unknown channel proves nothing about the bridge"
    );

    let (base, seen) = unserving_range_bridge(messages, Unserved::Status(404)).await;
    let state = bridge_deployment(&base, "range_reads = true");
    let read = state
        .chat
        .fetch_range(
            &channel,
            &ReadScope::Main,
            TimeRange {
                since_ms: since,
                until_ms: None,
            },
            RangeOrder::NewestFirst,
            50,
            Some("the-bridges-own-cursor"),
        )
        .await
        .expect("read as before");
    assert!(read.emulated, "{read:?}");
    assert_eq!(contents(&read), ["on the edge"]);
    let asked = seen.lock().expect("log").clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].contains("cursor=the-bridges-own-cursor"),
        "{asked:?}"
    );
    assert_eq!(
        asked[1],
        format!("/channels/{READ_CHANNEL}/messages?limit=50"),
        "from the window's edge"
    );
}

/// How a loopback bridge that serves range reads answers the first steps of a span short.
#[derive(Clone, Copy, Debug)]
enum ShortSteps {
    /// The first step empty with a `next`; on that cursor, the whole window, exhausted.
    ThenServed,
    /// Every step empty, with a `next` that never runs out, and never exhausted.
    Forever,
    /// The first step empty with nowhere further to go, and not exhausted.
    Nowhere,
    /// The first step one message whose creation instant cannot be read, with a `next`, and not
    /// exhausted: nothing to resume after either.
    Undated,
}

/// A loopback bridge that serves range reads of one channel as its contract allows, answering the
/// steps through `window` as `steps` says and its plain message list with `all`. Records every
/// request it is sent.
async fn short_step_bridge(
    all: Vec<Value>,
    window: Vec<Value>,
    steps: ShortSteps,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        let (all, window) = (all.clone(), window.clone());
        async move {
            let asked = uri.to_string();
            log.lock().expect("log").push(asked.clone());
            if !asked.contains("since=") {
                return axum::Json(Value::Array(all));
            }
            // This bridge's cursors are `p1`, `p2`, …: how many steps the walk has taken.
            let taken = asked
                .split("cursor=p")
                .nth(1)
                .and_then(|rest| rest.split('&').next())
                .and_then(|n| n.parse::<u32>().ok())
                .unwrap_or(0);
            axum::Json(match steps {
                ShortSteps::ThenServed if taken > 0 => {
                    json!({"messages": window, "next": null, "exhausted": true})
                }
                ShortSteps::Nowhere => json!({"messages": [], "next": null, "exhausted": false}),
                ShortSteps::Undated => json!({
                    "messages": [{
                        "id": "undated",
                        "channel_id": READ_CHANNEL,
                        "content": "undated",
                        "timestamp": "some time",
                        "author": { "id": "7", "username": "bridge", "bot": false }
                    }],
                    "next": "p1",
                    "exhausted": false
                }),
                _ => json!({"messages": [], "next": format!("p{}", taken + 1), "exhausted": false}),
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base, seen)
}

/// Fix round 2 of remote-ops-audit W10 `#287 bulk-reads`: a bridge "may answer fewer, as long as
/// next and exhausted say so", and a short answer is not exhaustion. A walk through a span whose
/// step came back empty and not exhausted follows the bridge's `next`; when that runs out (after
/// `MAX_SPAN_STEPS` range reads, or at once with no `next`) and still leaves no message to resume
/// after (none, or a newest one whose instant cannot be read), the step is the read `/page` makes
/// with the setting off. Before, such a step answered `has_more: false` with no `next_since`: the
/// walk was over, and every message of the span lost.
#[tokio::test]
async fn a_short_range_step_from_a_bridge_is_never_the_end_of_a_page_walk() {
    let since = BASE_MS + 10 * MINUTE_MS;
    let all = vec![
        bridge_wire(since - MINUTE_MS, "before"),
        bridge_wire(since + 1, "just after"),
        bridge_wire(since + 2 * MINUTE_MS, "newest"),
    ];
    let window = all[1..].to_vec();
    let page = format!(
        "/api/v1/channels/{READ_CHANNEL}/page?since={}&limit=10",
        iso(since)
    );
    let answer = |status: StatusCode, body: &Value| {
        assert_eq!(status, StatusCode::OK, "{body}");
        let said: Vec<&str> = body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| m["content"].as_str().expect("content"))
            .collect();
        json!({"said": said, "has_more": body["has_more"], "next_since": body["next_since"]})
    };

    // With the setting off: the page after `since` it always was.
    let (base, seen) = short_step_bridge(all.clone(), window.clone(), ShortSteps::Forever).await;
    let (status, body) = get(
        &vibe_talk::http::router(bridge_deployment(&base, "")),
        &page,
    )
    .await;
    let today = answer(status, &body);
    assert_eq!(
        today,
        json!({"said": ["just after", "newest"], "has_more": false, "next_since": null})
    );
    let today_asked = seen.lock().expect("log").clone();
    assert_eq!(today_asked.len(), 1, "{today_asked:?}");
    assert!(
        today_asked[0].starts_with(&format!(
            "/channels/{READ_CHANNEL}/messages?limit=11&after="
        )),
        "{today_asked:?}"
    );

    // The bridge's `next` is followed: the span from the bridge, in one request more.
    let (base, seen) = short_step_bridge(all.clone(), window.clone(), ShortSteps::ThenServed).await;
    let (status, body) = get(
        &vibe_talk::http::router(bridge_deployment(&base, "range_reads = true")),
        &page,
    )
    .await;
    assert_eq!(answer(status, &body), today, "the span, not an empty end");
    let asked = seen.lock().expect("log").clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].contains("since=") && !asked[0].contains("cursor="),
        "{asked:?}"
    );
    assert!(
        asked[1].contains("since=") && asked[1].ends_with("&cursor=p1"),
        "{asked:?}"
    );

    // No proof and nowhere to resume after: the read made with the setting off, after a bounded
    // number of wasted range reads.
    for (steps, range_reads) in [
        (ShortSteps::Forever, vibe_talk::ops::MAX_SPAN_STEPS),
        (ShortSteps::Nowhere, 1),
        (ShortSteps::Undated, 1),
    ] {
        let (base, seen) = short_step_bridge(all.clone(), window.clone(), steps).await;
        let (status, body) = get(
            &vibe_talk::http::router(bridge_deployment(&base, "range_reads = true")),
            &page,
        )
        .await;
        assert_eq!(answer(status, &body), today, "{steps:?}");
        let asked = seen.lock().expect("log").clone();
        assert_eq!(asked.len(), range_reads + 1, "{steps:?}: {asked:?}");
        assert!(
            asked[..range_reads]
                .iter()
                .all(|asked| asked.contains("since=")),
            "{steps:?}: {asked:?}"
        );
        assert_eq!(asked[range_reads], today_asked[0], "{steps:?}: {asked:?}");
    }
}

/// Fix round 2 of remote-ops-audit W10 `#287 bulk-reads`: on Slack, a step through a span with no
/// end comes back empty and not exhausted when the window is too large to read whole and a run of
/// system events next to `since` outlasts the narrowing probes (`Narrowed::Proven`). Its `next`
/// continues past the stretch it proved empty, and `/page` follows it, so the walk reaches the
/// messages after the run. Before, that step answered `has_more: false` and the walk ended there.
#[tokio::test]
async fn a_slack_page_walk_crosses_a_run_of_system_events_one_step_cannot_prove_empty() {
    let mut state = FakeState::default();
    let mut list: Vec<Value> = (0..5)
        .map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("old {i}")))
        .collect();
    list.extend((0..100).map(|i| system(&ts(10_000 + i, 0), "channel_join")));
    list.extend(
        (0..3).map(|i| profiled(&ts(10_100 + i, 0), "UADA00001", "Ada", &format!("in {i}"))),
    );
    state.history.insert(SLACK_CH.to_owned(), list);
    // Two rows a page: ten pages do not hold the window, and each probe proves two rows at most.
    let fake = Fake::start(state, 2).await;
    let since = slack_ms(10_000);

    // The fixture is the case: one range step, as `/page?limit=5` asks for it, proves only part
    // of the run empty and continues past it.
    let first = fake
        .client()
        .fetch_range(
            &slack_channel(),
            &ReadScope::Main,
            TimeRange {
                since_ms: since,
                until_ms: None,
            },
            RangeOrder::OldestFirst,
            6,
            None,
        )
        .await
        .expect("read");
    assert!(
        first.messages.is_empty() && !first.exhausted && first.next.is_some(),
        "{first:?}"
    );

    let router = vibe_talk::http::router(slack_deployment(&fake));
    let mut query = format!(
        "/api/v1/channels/{SLACK_CH}/page?since={}&limit=5",
        iso(since)
    );
    let mut walked: Vec<String> = Vec::new();
    for steps in 1.. {
        let (status, body) = get(&router, &query).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        walked.extend(
            body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .map(|m| m["content"].as_str().expect("content").to_owned()),
        );
        let Some(next) = body["next_since"].as_str() else {
            assert_eq!(body["has_more"], false);
            break;
        };
        assert!(steps < 10, "the walk ends");
        query = format!(
            "/api/v1/channels/{SLACK_CH}/page?since={}&limit=5",
            next.replace(':', "%3A")
        );
    }
    assert_eq!(walked, ["in 0", "in 1", "in 2"]);
}

/// Fix round 2 of remote-ops-audit W10 `#287 bulk-reads`: on Slack, a run of system events too long
/// for `MAX_SPAN_STEPS` range reads to cross leaves the step to the read `/page` made before range
/// reads existed, and that read remembers the stretch it proved empty. So asking for the same step
/// again moves forward, as it did before, until it reaches the first real message after the run.
/// Before, the range read answered every repeat from `since` again, proved the same stretch, and
/// never got further.
#[tokio::test]
async fn a_repeated_slack_span_step_moves_past_a_run_of_system_events_no_step_can_cross() {
    let mut state = FakeState::default();
    let mut list: Vec<Value> = (0..5)
        .map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("old {i}")))
        .collect();
    list.extend((0..300).map(|i| system(&ts(10_000 + i, 0), "channel_join")));
    list.extend(
        (0..3).map(|i| profiled(&ts(10_300 + i, 0), "UADA00001", "Ada", &format!("in {i}"))),
    );
    state.history.insert(SLACK_CH.to_owned(), list);
    let fake = Fake::start(state, 2).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let query = format!(
        "/api/v1/channels/{SLACK_CH}/page?since={}&limit=5",
        iso(slack_ms(10_000))
    );
    let mut answers: Vec<Vec<String>> = Vec::new();
    for _ in 0..12 {
        let (status, body) = get(&router, &query).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let said: Vec<String> = body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|m| m["content"].as_str().expect("content").to_owned())
            .collect();
        let reached = !said.is_empty();
        answers.push(said);
        if reached {
            break;
        }
    }
    assert!(
        answers[0].is_empty(),
        "the fixture is the case: one request does not cross the run: {answers:?}"
    );
    let last = answers.last().expect("asked");
    assert_eq!(
        last.first().map(String::as_str),
        Some("in 0"),
        "repeats move forward to the first message after the run, skipping none: {answers:?}"
    );
}

/// The `///` lines just above `item` in `source`, joined into one line of prose.
fn doc_above(source: &str, item: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.trim() == item)
        .unwrap_or_else(|| panic!("{item} is in the source"));
    let mut doc: Vec<&str> = lines[..at]
        .iter()
        .rev()
        .map(|line| line.trim())
        .take_while(|line| line.starts_with("///"))
        .map(|line| line.trim_start_matches('/').trim())
        .collect();
    doc.reverse();
    doc.join(" ")
}

/// Fix round 3 of remote-ops-audit W10 `#287 bulk-reads`: what the README and the rustdoc promise
/// of a Slack span step that `MAX_SPAN_STEPS` range reads cannot carry past a run of system events.
/// That step is answered by the read `/page` made before range reads, and that read answers an
/// empty page with `has_more: false` and no `next_since`, as it always has (the base gives the
/// same answer). Both places said a span step "never" answers `false` there, which is exactly the
/// completeness promise a caller would rely on to keep walking; they now say what it answers, and
/// that asking again moves forward (see the test above this one).
#[tokio::test]
async fn the_docs_say_what_a_slack_span_step_answers_when_no_range_read_can_cross_a_run() {
    let mut state = FakeState::default();
    let mut list: Vec<Value> = (0..5)
        .map(|i| profiled(&ts(i, 0), "UADA00001", "Ada", &format!("old {i}")))
        .collect();
    list.extend((0..300).map(|i| system(&ts(10_000 + i, 0), "channel_join")));
    list.extend(
        (0..3).map(|i| profiled(&ts(10_300 + i, 0), "UADA00001", "Ada", &format!("in {i}"))),
    );
    state.history.insert(SLACK_CH.to_owned(), list);
    let fake = Fake::start(state, 2).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let query = format!(
        "/api/v1/channels/{SLACK_CH}/page?since={}&limit=5",
        iso(slack_ms(10_000))
    );
    let (status, body) = get(&router, &query).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["messages"], &body["has_more"], &body["next_since"]),
        (&json!([]), &json!(false), &Value::Null),
        "the case the docs describe: the read /page made before range reads, answered as it was"
    );

    let readme = include_str!("../README.md");
    let bullet = readme
        .split("* **Reads by time.**")
        .nth(1)
        .and_then(|rest| rest.split("\n* **").next())
        .expect("the Slack section has a Reads by time bullet")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        !bullet.contains("never stops short"),
        "the README promises a walk never stops short: {bullet}"
    );
    assert!(
        bullet.contains("may answer an empty page with `has_more: false`")
            && bullet.contains("Asking for the same step again moves forward"),
        "the README says what such a step answers, and how to move past it: {bullet}"
    );

    let ops = include_str!("../src/ops.rs");
    for item in [
        "pub has_more: bool,",
        "pub const MAX_SPAN_STEPS: usize = 3;",
    ] {
        let doc = doc_above(ops, item);
        assert!(
            !doc.contains("never by `false`") && !doc.contains("never answers `has_more: false`"),
            "{item} promises a span step never answers false: {doc}"
        );
        assert!(
            doc.contains("as that read always"),
            "{item} says such a step is answered as the read before range reads answered it: {doc}"
        );
    }
}

/// One message of a bridge fixture: numeric id, created ms, content.
type Wired = (u64, i64, &'static str);

/// A channel in which two messages, `c` and `d`, were created in the same millisecond, `d` a
/// moment after `c` and so with the later id, oldest first. `d`'s id has sequence bits, as a real
/// snowflake's has; the others have none.
fn same_millisecond_channel() -> Vec<Wired> {
    let at = |ms: i64| MessageId::at_time_ms(ms).numeric().expect("snowflake");
    vec![
        (at(BASE_MS - MINUTE_MS), BASE_MS - MINUTE_MS, "before"),
        (at(BASE_MS), BASE_MS, "a"),
        (at(BASE_MS + 1), BASE_MS + 1, "b"),
        (at(BASE_MS + 2), BASE_MS + 2, "c"),
        (at(BASE_MS + 2) + 1, BASE_MS + 2, "d"),
        (at(BASE_MS + 3), BASE_MS + 3, "e"),
        (at(BASE_MS + 4), BASE_MS + 4, "f"),
        (at(BASE_MS + 5), BASE_MS + 5, "g"),
    ]
}

/// Every message of [`same_millisecond_channel`] from `a` on, in order.
const FROM_A: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];

fn query_value(asked: &str, key: &str) -> Option<String> {
    asked.split_once('?').and_then(|(_, query)| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")).map(str::to_owned))
    })
}

/// A loopback bridge over `channel` that answers range reads as the README allows, at most three
/// messages a step (fewer than asked, with a `next`, and not exhausted), and
/// `/messages?after=&limit=` as Discord does. It serves the first `serves` range reads and answers
/// every later one `404`, as a bridge rolled back to a version without them would. Records every
/// request it is sent.
async fn same_millisecond_bridge(
    channel: Vec<Wired>,
    serves: usize,
) -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::response::IntoResponse as _;

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let log = Arc::clone(&log);
        let all = channel.clone();
        async move {
            let asked = uri.to_string();
            let served = {
                let mut log = log.lock().expect("log");
                log.push(asked.clone());
                log.iter().filter(|asked| asked.contains("since=")).count()
            };
            let limit: usize = query_value(&asked, "limit")
                .and_then(|limit| limit.parse().ok())
                .unwrap_or(50);
            let wire = |(id, ms, content): &Wired| {
                json!({
                    "id": id.to_string(),
                    "channel_id": READ_CHANNEL,
                    "content": content,
                    "timestamp": vibe_talk::clock::iso_from_ms(*ms),
                    "author": { "id": "7", "username": "bridge", "bot": false }
                })
            };
            if let Some(since) = query_value(&asked, "since") {
                if served > serves {
                    return (StatusCode::NOT_FOUND, "no such route").into_response();
                }
                let since =
                    vibe_talk::clock::instant_ms(&since.replace("%3A", ":")).expect("since");
                let window: Vec<&Wired> = all.iter().filter(|(_, ms, _)| *ms >= since).collect();
                // This bridge's cursors are `p3`, `p6`, …: how far into the window it got.
                let offset: usize = query_value(&asked, "cursor")
                    .and_then(|cursor| cursor.strip_prefix('p').and_then(|n| n.parse().ok()))
                    .unwrap_or(0);
                let page: Vec<Value> = window
                    .iter()
                    .skip(offset)
                    .take(limit.min(3))
                    .map(|message| wire(message))
                    .collect();
                let reached = offset + page.len();
                return axum::Json(if reached >= window.len() {
                    json!({"messages": page, "next": null, "exhausted": true})
                } else {
                    json!({"messages": page, "next": format!("p{reached}"), "exhausted": false})
                })
                .into_response();
            }
            let after: u64 = query_value(&asked, "after")
                .and_then(|after| after.parse().ok())
                .unwrap_or(0);
            axum::Json(Value::Array(
                all.iter()
                    .filter(|(id, _, _)| *id > after)
                    .take(limit)
                    .map(wire)
                    .collect(),
            ))
            .into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (base, seen)
}

/// A whole walk through the span from `since`, each step from the `next_since` the one before
/// handed back: every message it returned, and every `next_since`.
async fn span_walk(
    router: &axum::Router,
    channel: &str,
    since: i64,
    limit: u16,
) -> (Vec<String>, Vec<String>) {
    let mut since = iso(since);
    let (mut said, mut resumes) = (Vec::new(), Vec::new());
    for _ in 0..30 {
        let (status, body) = get(
            router,
            &format!("/api/v1/channels/{channel}/page?since={since}&limit={limit}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        said.extend(
            body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .map(|m| m["content"].as_str().expect("content").to_owned()),
        );
        if body["has_more"] != json!(true) {
            return (said, resumes);
        }
        let next = body["next_since"].as_str().expect("a place to resume");
        resumes.push(next.to_owned());
        since = next.replace(':', "%3A");
    }
    panic!("the walk did not end: {said:?}");
}

/// A walk of `channel` from `a` through a bridge configured with `setting`, at `limit`: what it
/// returned, its `next_since`s and every request the bridge was sent.
async fn bridge_walk(
    channel: Vec<Wired>,
    setting: &str,
    limit: u16,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (base, seen) = same_millisecond_bridge(channel, usize::MAX).await;
    let router = vibe_talk::http::router(bridge_deployment(&base, setting));
    let (said, resumes) = span_walk(&router, READ_CHANNEL, BASE_MS, limit).await;
    let asked = seen.lock().expect("log").clone();
    (said, resumes, asked)
}

/// Fix round 1 of remote-ops-audit W10-W14 `#287 bulk-reads`: a walk through a span never loses a
/// message created in the millisecond a step ended in. A bridge may answer a range read with
/// fewer messages than asked, and its short step here ends on `c`, created in the same millisecond
/// as `d`; a page size can end a step there too, with range reads or without. Before, every such
/// step resumed at the next millisecond, and `d` was skipped for good: with `range_reads` the walk
/// at `limit=5` lost it where today's walk showed it, and today's walk lost it at `limit=3`. Now
/// a step hands back the millisecond and `c`, and the next one reads the millisecond again and
/// leaves out what was returned. And today's walk resumed at the next millisecond with `after` the
/// id of the one before, so a step after `d`, whose id has sequence bits, read `d` again, dropped
/// it, and took the page one short for the walk's end: at `limit=1` it ended at `e`.
#[tokio::test]
async fn a_bridge_span_walk_never_loses_a_message_created_in_the_millisecond_a_step_ended_in() {
    // The case as it was found: a bridge's short step at `limit=5` ends on `c`.
    let (today, _, today_asked) = bridge_walk(same_millisecond_channel(), "", 5).await;
    let (native, resumes, asked) =
        bridge_walk(same_millisecond_channel(), "range_reads = true", 5).await;
    assert_eq!(today, FROM_A, "today's walk: {today_asked:?}");
    assert_eq!(native, today, "{resumes:?} {asked:?}");
    let c = MessageId::at_time_ms(BASE_MS + 2);
    assert_eq!(
        resumes.first(),
        Some(&format!(
            "{}~{}",
            vibe_talk::clock::iso_from_ms(BASE_MS + 2),
            c.as_str()
        )),
        "the fixture is the case: the first step is the bridge's three, ending on `c`: {asked:?}"
    );
    assert!(
        asked.iter().all(|asked| asked.contains("since=")),
        "{asked:?}"
    );

    // Every page size, with range reads and without.
    let mut lost = Vec::new();
    for setting in ["", "range_reads = true"] {
        for limit in 1..=7 {
            let (said, resumes, asked) =
                bridge_walk(same_millisecond_channel(), setting, limit).await;
            if said != FROM_A {
                lost.push(format!(
                    "{setting:?} limit={limit}: {said:?} {resumes:?} {asked:?}"
                ));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "every message once, in order:\n{}",
        lost.join("\n")
    );
}

/// Fix round 1 of remote-ops-audit W10-W14 `#287 bulk-reads`: the read `/page` makes without range
/// reads starts `after` the id of the millisecond before `since`, which lets through a message
/// created in that millisecond whose id has sequence bits, as a real snowflake's has. It is
/// dropped, and before, the page it took a place in was one short of the over-fetch, so the walk
/// ended there: from `a` at `limit=5` it never reached `f`. Now the page reads on after it for the
/// places such messages took.
#[tokio::test]
async fn todays_span_walk_is_not_cut_short_by_a_message_in_the_millisecond_before_since() {
    let mut channel = same_millisecond_channel();
    let at = MessageId::at_time_ms(BASE_MS - 1)
        .numeric()
        .expect("snowflake");
    channel.insert(1, (at + 5, BASE_MS - 1, "just before"));
    let mut lost = Vec::new();
    for setting in ["", "range_reads = true"] {
        for limit in 1..=7 {
            let (said, resumes, asked) = bridge_walk(channel.clone(), setting, limit).await;
            if said != FROM_A {
                lost.push(format!(
                    "{setting:?} limit={limit}: {said:?} {resumes:?} {asked:?}"
                ));
            }
        }
    }
    assert!(
        lost.is_empty(),
        "every message once, in order:\n{}",
        lost.join("\n")
    );

    // The fixture is the case: the first page read `after` the millisecond before `a`, and read on
    // after its last message for the place `just before` took.
    let (_, _, asked) = bridge_walk(channel, "", 5).await;
    let edge = MessageId::at_time_ms(BASE_MS - 1);
    assert_eq!(
        asked[..2],
        [
            format!(
                "/channels/{READ_CHANNEL}/messages?limit=6&after={}",
                edge.as_str()
            ),
            format!(
                "/channels/{READ_CHANNEL}/messages?limit=1&after={}",
                MessageId::at_time_ms(BASE_MS + 3).as_str()
            ),
        ],
        "{asked:?}"
    );
}

/// Fix round 1 of remote-ops-audit W10-W14 `#287 bulk-reads`, on Slack: a `ts` is microseconds, so
/// two messages can share a millisecond there too, and a span step ends between them whenever the
/// page size falls there. The walk returns every message once, in order, at every page size.
#[tokio::test]
async fn a_slack_span_walk_never_loses_a_message_created_in_the_millisecond_a_step_ended_in() {
    let mut state = FakeState::default();
    let mut list = vec![profiled(&ts(1, 0), "UADA00001", "Ada", "before")];
    for (micros, content) in [
        (0, "a"),
        (1_000, "b"),
        (2_000, "c"),
        (2_500, "d"),
        (3_000, "e"),
        (4_000, "f"),
        (5_000, "g"),
    ] {
        list.push(profiled(&ts(10_000, micros), "UADA00001", "Ada", content));
    }
    state.history.insert(SLACK_CH.to_owned(), list);
    let fake = Fake::start(state, 20).await;
    let router = vibe_talk::http::router(slack_deployment(&fake));
    let (mut lost, mut at_three) = (Vec::new(), Vec::new());
    for limit in 1..=7 {
        let (said, resumes) = span_walk(&router, SLACK_CH, slack_ms(10_000), limit).await;
        if said != FROM_A {
            lost.push(format!("limit={limit}: {said:?} {resumes:?}"));
        }
        if limit == 3 {
            at_three = resumes;
        }
    }
    assert!(
        lost.is_empty(),
        "every message once, in order:\n{}",
        lost.join("\n")
    );
    // The fixture is the case: at `limit=3` the page size ends the first step on `c`.
    let c = vibe_talk::slack::message_id_from_ts(&ts(10_000, 2_000)).expect("encodable");
    assert_eq!(
        at_three.first(),
        Some(&format!(
            "{}~{}",
            vibe_talk::clock::iso_from_ms(slack_ms(10_000) + 2),
            c.as_str()
        )),
    );
}

/// Fix round 1 of remote-ops-audit W10-W14 `#287 bulk-reads`: a step that resumes after a message,
/// and that a bridge which served range reads until then does not serve, is the read `/page` makes
/// without them, from just after that message. The bridge's own fallback reads from the window's
/// edge, the millisecond of that message, and here that brings back three messages already
/// returned; counted, they would take the page short of its over-fetch, and the walk would end
/// before `d`.
#[tokio::test]
async fn a_resumed_span_step_a_bridge_stops_serving_is_read_from_after_its_message() {
    let at = |ms: i64| MessageId::at_time_ms(ms).numeric().expect("snowflake");
    let channel: Vec<Wired> = vec![
        (at(BASE_MS), BASE_MS, "a"),
        (at(BASE_MS + 1), BASE_MS + 1, "b1"),
        (at(BASE_MS + 1) + 1, BASE_MS + 1, "b2"),
        (at(BASE_MS + 1) + 2, BASE_MS + 1, "b3"),
        (at(BASE_MS + 2), BASE_MS + 2, "c"),
        (at(BASE_MS + 3), BASE_MS + 3, "d"),
        (at(BASE_MS + 4), BASE_MS + 4, "e"),
    ];
    let (base, seen) = same_millisecond_bridge(channel, 2).await;
    let router = vibe_talk::http::router(bridge_deployment(&base, "range_reads = true"));
    let (said, resumes) = span_walk(&router, READ_CHANNEL, BASE_MS, 2).await;
    let asked = seen.lock().expect("log").clone();
    assert_eq!(
        said,
        ["a", "b1", "b2", "b3", "c", "d", "e"],
        "{resumes:?} {asked:?}"
    );
    // The fixture is the case: the third range read is refused, the bridge's fallback reads from
    // the millisecond of `b3`, and the step is read again from just after `b3`.
    let b3 = at(BASE_MS + 1) + 2;
    assert_eq!(
        resumes[..2],
        [
            format!(
                "{}~{}",
                vibe_talk::clock::iso_from_ms(BASE_MS + 1),
                at(BASE_MS + 1)
            ),
            format!("{}~{b3}", vibe_talk::clock::iso_from_ms(BASE_MS + 1)),
        ],
        "{asked:?}"
    );
    assert!(asked[2].contains("since="), "{asked:?}");
    assert!(
        asked[3].starts_with(&format!("/channels/{READ_CHANNEL}/messages?limit=")),
        "{asked:?}"
    );
    assert_eq!(
        asked[4],
        format!("/channels/{READ_CHANNEL}/messages?limit=3&after={b3}"),
        "{asked:?}"
    );
}
