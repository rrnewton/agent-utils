//! `#2845 discord-all-cache-answer`: Discord's All and Threads views answer from the
//! server's copy at once, upstream behind, labelled when the copy may be missing replies.
//!
//! The rig is a fake Discord whose timeline reads a test holds before they answer
//! (`TimelineChat::hold_next_timeline`): the manual release is the only synchronization,
//! and every assertion counts calls or orders events — no elapsed-time verdicts (owner
//! rule 346). A read that waited on upstream could not answer while its upstream read is
//! held, so an answer in hand before the release proves the decoupling; the counts prove
//! the upstream read still happened exactly once, behind it.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::cache::coverage::Source;
use vibe_talk::cache::{
    ChanKey, Incoming, ListEnd, ListStart, Listing, MessageCache, Observation, Proof, RefreshKey,
    Scope as CacheScope,
};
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

const LEGACY: &str = vibe_talk::config::LEGACY_DISCORD_PROVIDER_KEY;

fn at(minutes: i64) -> i64 {
    T0 + minutes * MINUTE
}

fn chan() -> ChannelId {
    ChannelId(READ_CHANNEL.to_owned())
}

fn message(at_ms: i64, text: &str) -> Message {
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

fn thread_record(root: &MessageId, is_root: bool, count: Option<u64>) -> MessageThread {
    MessageThread {
        class: None,
        system: None,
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

/// Seed `message` into the fake at its own instant, thread record and all, so the fake's
/// upstream answers carry the same ids the cache was offered.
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
            // The fake derives a root's count from the replies it holds; the counts
            // the cache is offered ride the offered messages themselves.
        }
        None => {
            fake.seed_at(&chan(), &message.author, &message.content, at_ms);
        }
    }
}

fn offer(cache: &MessageCache, chan: &ChanKey, observation: Observation) {
    cache.offer(chan.clone(), cache.stamp(chan), observation);
    assert!(cache.quiesce_blocking(WAIT), "the writer caught up");
}

fn listing(scope: CacheScope, rows: Vec<(Message, CacheScope)>, observed_ms: i64) -> Observation {
    Observation::Listing(Listing {
        scope,
        rows: rows
            .into_iter()
            .map(|(message, home)| Incoming::new(message, home))
            .collect(),
        observed_ms,
        proof: Some(Proof {
            from: ListStart::ScopeStart,
            until: ListEnd::Newest,
            complete: true,
            full: true,
            source: Source::Read,
        }),
    })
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
    _dir: TempDir,
}

impl Deployment {
    fn flat_reads(&self) -> usize {
        self.counting.timeline_reads(&chan(), TimelineView::Flat)
    }
    fn threads_reads(&self) -> usize {
        self.counting.timeline_reads(&chan(), TimelineView::Threads)
    }
    fn spawn_call(&self, uri: String) -> tokio::task::JoinHandle<(StatusCode, Value)> {
        let state = self.state.clone();
        tokio::spawn(async move { call(&state, &uri).await })
    }
}

/// The fixture's knobs: which shortfalls the copy carries.
#[derive(Default)]
struct Fixture {
    /// Thread B's root counts 3 replies; the file holds 1.
    short: bool,
    /// A thread rooted before the All window with a reply inside it.
    outside: bool,
    /// A thread with 25 held replies, counted exactly: the cap alone.
    capped: bool,
    /// Thread records the list cannot carry (a rootless reply, a zero-reply root).
    unlisted: bool,
    /// The provider is polled live, so a fresh Main listing can suppress a behind read.
    live_poll: bool,
    /// A newer reply only the fake holds, for the behind read to publish.
    new_reply: bool,
    /// Full-history retention, so a step that reaches the scope start is proven by its
    /// claims rather than clipped at the age limit (as the Slack step tests run).
    full_history: bool,
}

async fn deployment(tag: &str, fixture: Fixture) -> Deployment {
    let dir = TempDir::new(tag);
    let mut toml = if fixture.live_poll {
        testing::config_toml().replace(
            "bot_token = \"test-bot-token\"",
            "bot_token = \"test-bot-token\"\nlive_poll_seconds = 60",
        )
    } else {
        testing::config_toml()
    };
    if fixture.full_history {
        toml.push_str("\n[message_cache]\nbackfill = \"full\"\n");
    }
    let (mut state, fake, _voice) = testing::state_from_toml(&toml);
    let chat = Arc::new(TimelineChat::new(fake.clone()));
    let counting = Arc::new(CountingChat::new(chat.clone()));
    state.replace_chat(counting.clone());
    let clock = ManualClock::at(T0 + HOUR);
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    let cache = state.message_cache.cache().expect("a cache is installed");
    let key = ChanKey::new(LEGACY, READ_CHANNEL);
    let now = T0 + HOUR;
    let listed = now - 1_000;

    // The messages both sides hold, built once so ids agree.
    let root_a = root(at(1), "root a", Some(2));
    let a1 = reply(&root_a.id, at(3), "a one");
    let a2 = reply(&root_a.id, at(4), "a two");
    let root_b = root(at(2), "root b", Some(if fixture.short { 3 } else { 1 }));
    let b1 = reply(&root_b.id, at(5), "b one");
    let mut main_rows: Vec<(Message, CacheScope)> = vec![
        (message(at(0), "plain zero"), CacheScope::Main),
        (root_a.clone(), CacheScope::Main),
        (root_b.clone(), CacheScope::Main),
    ];
    for message in [
        message(at(0), "plain zero"),
        root_a.clone(),
        a1.clone(),
        a2.clone(),
        root_b.clone(),
        b1.clone(),
    ] {
        seed(&fake, &message);
    }
    // Thread listings land before Main's, so B's count of 3 is learned after its listing:
    // the shortfall is real, not a listing that already proved the thread whole.
    offer(
        &cache,
        &key,
        listing(
            CacheScope::Thread(root_a.id.as_str().to_owned()),
            vec![
                (root_a.clone(), CacheScope::Main),
                (
                    a1.clone(),
                    CacheScope::Thread(root_a.id.as_str().to_owned()),
                ),
                (
                    a2.clone(),
                    CacheScope::Thread(root_a.id.as_str().to_owned()),
                ),
            ],
            listed,
        ),
    );
    let root_b_listed = {
        let mut root = root_b.clone();
        if let Some(thread) = root.thread.as_mut() {
            thread.reply_count = Some(1);
        }
        root
    };
    offer(
        &cache,
        &key,
        listing(
            CacheScope::Thread(root_b.id.as_str().to_owned()),
            vec![
                (root_b_listed, CacheScope::Main),
                (
                    b1.clone(),
                    CacheScope::Thread(root_b.id.as_str().to_owned()),
                ),
            ],
            listed,
        ),
    );
    if fixture.outside {
        let root_c = root(at(-10), "root c", Some(1));
        let c1 = reply(&root_c.id, at(9), "c one");
        seed(&fake, &root_c);
        seed(&fake, &c1);
        offer(
            &cache,
            &key,
            listing(
                CacheScope::Thread(root_c.id.as_str().to_owned()),
                vec![
                    (root_c.clone(), CacheScope::Main),
                    (c1, CacheScope::Thread(root_c.id.as_str().to_owned())),
                ],
                listed,
            ),
        );
        main_rows.insert(0, (root_c, CacheScope::Main));
    }
    if fixture.capped {
        let root_d = root(at(1) + 30_000, "root d", Some(25));
        seed(&fake, &root_d);
        let mut rows = vec![(root_d.clone(), CacheScope::Main)];
        for n in 1..=25_i64 {
            let reply = reply(&root_d.id, at(2) + n * 1_000, &format!("d reply {n}"));
            seed(&fake, &reply);
            rows.push((reply, CacheScope::Thread(root_d.id.as_str().to_owned())));
        }
        offer(
            &cache,
            &key,
            listing(
                CacheScope::Thread(root_d.id.as_str().to_owned()),
                rows,
                listed,
            ),
        );
        main_rows.push((root_d, CacheScope::Main));
    }
    if fixture.unlisted {
        // A reply whose root the file never holds, and a root counted at no replies.
        let root_e = MessageId::at_time_ms(at(-20));
        let e1 = reply(&root_e, at(7), "e one");
        seed(&fake, &e1);
        offer(
            &cache,
            &key,
            listing(
                CacheScope::Thread(root_e.as_str().to_owned()),
                vec![(e1, CacheScope::Thread(root_e.as_str().to_owned()))],
                listed,
            ),
        );
        let root_f = root(at(6), "root f", Some(0));
        seed(&fake, &root_f);
        main_rows.push((root_f, CacheScope::Main));
    }
    main_rows.push((message(at(10), "plain ten"), CacheScope::Main));
    seed(&fake, &message(at(10), "plain ten"));
    offer(&cache, &key, listing(CacheScope::Main, main_rows, now));
    if fixture.new_reply {
        seed(&fake, &reply(&root_a.id, at(11), "a three"));
    }
    Deployment {
        state,
        _fake: fake,
        chat,
        counting,
        _dir: dir,
    }
}

#[tokio::test]
async fn discord_all_answers_from_the_copy_while_upstream_is_held() {
    let d = deployment(
        "discord-all-held",
        Fixture {
            short: true,
            outside: true,
            new_reply: true,
            ..Fixture::default()
        },
    )
    .await;
    let mut subscription = d.state.live.subscribe(&chan(), None);
    while subscription.receiver.try_recv().is_ok() {}

    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll".to_owned(),
    );
    // The answer completes while the upstream read is still held: it did not wait for it.
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the All read answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        texts(&body),
        [
            "plain zero",
            "root a",
            "root b",
            "a one",
            "a two",
            "b one",
            "plain ten"
        ],
        "the copy's Main rows with their held replies; the outside thread's reply and \
         the unheld new reply are not in it: {body}"
    );
    // Dated, and the shortfall named in the pill's reason line — never shown as complete.
    let refresh_failed = body["refresh_failed"].as_str().expect("dated as the copy");
    assert!(
        refresh_failed
            .contains("1 thread here counts more replies than this server holds (1 of 3 read)"),
        "{refresh_failed}"
    );
    assert!(
        refresh_failed.contains("rooted before this page"),
        "{refresh_failed}"
    );
    assert!(body["as_of"].is_string(), "dated: {body}");
    // Nothing failed: Main was read to its newest end, and only replies may be missing. The page is
    // told when that was, so it need not call seconds-old messages a failed refresh.
    assert!(
        body["newest_read_ms"]
            .as_i64()
            .is_some_and(|read| read > at(0)),
        "when the newest end was read: {body}"
    );
    assert_eq!(
        body["settled_below_ms"],
        Value::Null,
        "absence proves nothing"
    );

    // Exactly one upstream All read started, behind the answer.
    held.entered
        .await
        .expect("the behind read reached upstream");
    assert_eq!(d.flat_reads(), 1, "one behind read");

    // A second read inside the schedule period answers from the copy again and starts
    // no second upstream read: page reads never set the upstream rate.
    let again = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
    )
    .await;
    assert_eq!(texts(&again), texts(&body));
    assert_eq!(d.flat_reads(), 1, "the schedule held");

    // Release: the behind read's new reply reaches the page by live event.
    held.release.send(()).expect("the behind read is waiting");
    let collect = async {
        loop {
            let live = subscription.receiver.recv().await.expect("a live event");
            if live.message.content == "a three" {
                return live.kind;
            }
        }
    };
    let kind = tokio::time::timeout(WAIT, collect)
        .await
        .expect("the behind read published its new reply");
    assert_eq!(kind, LiveKind::Create);

    // The next read takes what landed: at once, while any refresh behind it
    // is still held upstream. Which of the landed answer and the copy
    // answers it is real time's business (the kept answer's window, the
    // schedule's period), not this test's verdict.
    let refresh_held = d.chat.hold_next_timeline();
    let landed = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
        ),
    )
    .await
    .expect("the landed read answered while upstream was held");
    assert!(
        texts(&landed).contains(&"a three".to_owned()),
        "the landed page carries the new reply: {landed}"
    );
    // Wait out the behind read's claim by condition, spend the kept answer,
    // and age the schedule due: the next poll starts its refresh, holds it
    // upstream, and still answers with the new reply at once.
    tokio::time::timeout(WAIT, async {
        while d
            .state
            .message_cache
            .claim_refresh(RefreshKey::timeline(chan(), TimelineView::Flat, None, 4))
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind read finished");
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let again = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
        ),
    )
    .await
    .expect("the second poll answered while its refresh was held");
    assert!(
        texts(&again).contains(&"a three".to_owned()),
        "the copy carries the new reply: {again}"
    );
    refresh_held
        .entered
        .await
        .expect("the aged schedule's refresh reached upstream");
    assert_eq!(d.flat_reads(), 2, "the aged schedule refreshed");
    let _ = refresh_held.release.send(());
}

#[tokio::test]
async fn the_reply_cap_alone_is_bounded_wording_not_incompleteness() {
    let d = deployment(
        "discord-all-capped",
        Fixture {
            capped: true,
            ..Fixture::default()
        },
    )
    .await;
    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&reason=enter".to_owned(),
    );
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the All read answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    let shown = texts(&body);
    assert_eq!(
        shown
            .iter()
            .filter(|text| text.starts_with("d reply"))
            .count(),
        20,
        "the newest twenty of the capped thread: {shown:?}"
    );
    assert!(shown.contains(&"d reply 25".to_owned()));
    assert!(!shown.contains(&"d reply 5".to_owned()));
    let notice = body["notice"].as_str().expect("the bounded notice");
    assert!(
        notice.starts_with("Some threads' replies are not in All:"),
        "{notice}"
    );
    // The cap is the page's normal bound: the page is the copy's, dated, and not
    // marked incomplete for it.
    assert_eq!(
        body["refresh_failed"].as_str(),
        Some("Answered from this server's copy while the chat service is read."),
        "{body}"
    );
    held.entered
        .await
        .expect("the behind read reached upstream");
    assert_eq!(d.flat_reads(), 1);
    held.release.send(()).expect("the behind read is waiting");
}

#[tokio::test]
async fn discord_threads_answers_from_records_and_older_threads_waits_for_a_way_back() {
    let d = deployment(
        "discord-threads-held",
        Fixture {
            unlisted: true,
            ..Fixture::default()
        },
    )
    .await;
    // "Older threads…" first: the copy's list carries no way back and no upstream list
    // is kept, so `#2848` answers it dated and incomplete at once — the being-read
    // notice stands, no way back is claimed — and the read behind it brings the
    // upstream list's way back for the next read.
    let mut held = d.chat.hold_next_timeline();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=threads",
        ),
    )
    .await
    .expect("the list answered while upstream was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["notice"].as_str(),
        Some("Older threads are being read."),
        "{body}"
    );
    assert!(body["next_before"].is_null(), "no way back claimed: {body}");
    assert!(
        body["refresh_failed"]
            .as_str()
            .is_some_and(|why| why.contains("may be missing threads")),
        "the unlisted thread is named, not hidden: {body}"
    );
    tokio::time::timeout(WAIT, &mut held.entered)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the upstream list read started (threads reads: {})",
                d.threads_reads()
            )
        })
        .expect("the upstream list read started");
    held.release.send(()).expect("the upstream read is waiting");
    tokio::time::timeout(WAIT, d.state.landed.kept_notified())
        .await
        .expect("the behind list read kept its answer");
    // The next read answers with the way back: at once, while any refresh
    // behind it is still held upstream. Which of the landed answer and the
    // copy answers it is real time's business (the kept answer's window,
    // the schedule's period), not this test's verdict.
    let refresh_held = d.chat.hold_next_timeline();
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=threads",
        ),
    )
    .await
    .expect("the landed list answered while upstream was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["next_before"].is_string(),
        "the upstream list brought its way back: {body}"
    );
    // Wait out the behind read's claim by condition, spend the kept answer,
    // and age the schedule due: the next poll starts its refresh, holds it
    // upstream, and still answers with the way back at once.
    tokio::time::timeout(WAIT, async {
        while d
            .state
            .message_cache
            .claim_refresh(RefreshKey::timeline(chan(), TimelineView::Threads, None, 2))
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the behind list read finished");
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    let (status, body) = tokio::time::timeout(
        WAIT,
        call(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=threads",
        ),
    )
    .await
    .expect("the second poll answered while its refresh was held");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["next_before"].is_string(),
        "the way back rides the copy's answer: {body}"
    );
    refresh_held
        .entered
        .await
        .expect("the aged schedule's refresh reached upstream");
    assert_eq!(d.threads_reads(), 2, "the aged schedule refreshed");

    // Now the side list answers from the records at once, merged with the kept upstream
    // list, while the refresh is still held upstream: its claim stands, so
    // the side answer starts no read of its own.
    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=threads&limit=2&reason=side".to_owned(),
    );
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the side list answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(thread_ids(&body).len(), 2, "{body}");
    assert!(
        body["next_before"].is_string(),
        "the kept upstream list's way back rides the merged answer: {body}"
    );
    let refresh_failed = body["refresh_failed"].as_str().expect("dated as the copy");
    assert!(
        refresh_failed.contains("may be missing threads"),
        "the rootless and zero-reply records are named, not hidden: {refresh_failed}"
    );
    assert_eq!(
        d.threads_reads(),
        2,
        "the side answer began no read beyond the held refresh"
    );
    let _ = held.release.send(());
    let _ = refresh_held.release.send(());
}

#[tokio::test]
async fn a_fresh_main_listing_suppresses_the_behind_read_unless_a_thread_is_short() {
    // Live-fed, Main listed at the clock's instant, every thread whole: no behind read.
    let whole = deployment(
        "discord-all-suppressed",
        Fixture {
            live_poll: true,
            ..Fixture::default()
        },
    )
    .await;
    let body = ok(
        &whole.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
    )
    .await;
    assert!(texts(&body).contains(&"a two".to_owned()), "{body}");
    assert_eq!(
        whole.flat_reads(),
        0,
        "a fresh listing with whole threads starts no behind All read"
    );

    // The same, with one short thread: the behind read runs, because a Main listing
    // does not bring a short thread's replies.
    let short = deployment(
        "discord-all-short-behind",
        Fixture {
            live_poll: true,
            short: true,
            ..Fixture::default()
        },
    )
    .await;
    let held = short.chat.hold_next_timeline();
    let answer = short.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll".to_owned(),
    );
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the All read answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    held.entered
        .await
        .expect("the short thread started the behind read");
    assert_eq!(short.flat_reads(), 1);
    held.release.send(()).expect("the behind read is waiting");
}

/// After a restart a catch-up answers from this copy. One that is known to lack a thread's replies
/// is never the ground for "no unread messages", however recently the channel was listed: the news
/// may be in the thread.
#[tokio::test]
async fn a_copy_that_lacks_replies_is_not_nothing_unread() {
    for short in [false, true] {
        let d = deployment(
            if short {
                "discord-unread-short"
            } else {
                "discord-unread-whole"
            },
            Fixture {
                live_poll: true,
                short,
                ..Fixture::default()
            },
        )
        .await;
        let _held = d.chat.hold_next_timeline();
        let ask = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "recent_activity",
                "arguments": { "channel_id": READ_CHANNEL, "unread_only": true } },
        });
        let answer =
            vibe_talk::mcp::protocol::dispatch(&d.state, vibe_talk::auth::Scope::Read, &ask);
        let Ok(vibe_talk::mcp::protocol::Outcome::Reply(reply)) =
            tokio::time::timeout(WAIT, answer).await
        else {
            panic!("a catch-up answers from the copy");
        };
        let text = reply.result.expect("a result")["content"][0]["text"]
            .as_str()
            .expect("text")
            .to_owned();
        assert!(text.contains("message cache"), "not from the copy: {text}");
        assert_eq!(
            text.contains("COULD NOT CHECK for unread messages"),
            short,
            "{text}"
        );
        assert_eq!(text.contains("no unread messages in"), !short, "{text}");
    }
}

#[tokio::test]
async fn a_step_back_from_a_synthesised_all_page_answers_from_the_file() {
    let d = deployment(
        "discord-all-step-back",
        Fixture {
            outside: true,
            full_history: true,
            ..Fixture::default()
        },
    )
    .await;
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=enter".to_owned(),
    );
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the All read answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    held.entered
        .await
        .expect("the behind read reached upstream");
    held.release.send(()).expect("the behind read is waiting");
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the behind read landed before the step");
    // The step is taken from the cache-answered page's own cursor.
    let cursor = body["next_before"]
        .as_str()
        .expect("the synthesised page has older history")
        .to_owned();
    let reads_before = d.flat_reads();

    let held = d.chat.hold_next_timeline();
    let answer = d.spawn_call(format!(
        "/api/v1/channels/1111111111/timeline?view=flat&limit=50&before={}&reason=older",
        urlencoding(&cursor)
    ));
    let (status, body) = tokio::time::timeout(WAIT, answer)
        .await
        .expect("the step answered while upstream was held")
        .expect("the request ran");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        texts(&body),
        ["root c"],
        "the step is Main's older rows from the file, below the page's oldest row: {body}"
    );
    assert_eq!(
        d.flat_reads(),
        reads_before,
        "the proven step started no upstream read"
    );
    drop(held);
}

#[tokio::test]
async fn an_access_refusal_behind_a_copy_answer_reaches_the_next_read() {
    let d = deployment("discord-all-refused", Fixture::default()).await;
    d.counting.fail_next(
        "fetch_timeline",
        Some(TimelineView::Flat),
        ChatError::Status {
            status: 403,
            body: "forbidden".to_owned(),
        },
    );
    // Taken before the read that starts the behind read: the keep cannot slip past.
    let kept = d.state.landed.kept_notified();
    tokio::pin!(kept);
    let body = ok(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
    )
    .await;
    assert!(texts(&body).contains(&"a two".to_owned()), "{body}");

    // The refusal is kept for the next read: it answers with the refusal, never hides
    // behind the copy for good. The wait is the keep's own event, backstopped; check the
    // spawned behind-read count only after `kept` proves the behind read has actually run.
    tokio::time::timeout(WAIT, &mut kept)
        .await
        .expect("the refused behind read was kept for the next read");
    assert_eq!(d.flat_reads(), 1, "the behind read was the refused one");
    let (status, body) = call(
        &d.state,
        "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["detail"].as_str().is_some_and(|d| d.contains("403")),
        "the refusal is the provider's 403, said: {body}"
    );
    assert_eq!(d.flat_reads(), 1, "no second upstream read was started");
    // The refusal was delivered once, as the read that would have made it would have
    // delivered it; the schedule backs off, and the copy answers again behind it.
    // The refused read's claim is waited out first, so a later poll can claim
    // its own refresh.
    tokio::time::timeout(WAIT, async {
        while d
            .state
            .message_cache
            .claim_refresh(RefreshKey::timeline(chan(), TimelineView::Flat, None, 4))
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the refused read finished");
    let view_key = RefreshKey::view(chan(), TimelineView::Flat, None);
    let refresh_held = d.chat.hold_next_timeline();
    let again = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
        ),
    )
    .await
    .expect("the copy answered while upstream was held");
    assert!(texts(&again).contains(&"a two".to_owned()), "{again}");
    // Aged past the back-off, the next poll refreshes again — held upstream,
    // with the copy answering at once meanwhile. Whether the back-off had
    // already run out by the poll above is real time's business: either way
    // exactly one refresh stands held by the end.
    d.state.refresh_schedule.age(Duration::from_secs(3600));
    assert!(d.state.refresh_schedule.is_due(&view_key));
    let again = tokio::time::timeout(
        WAIT,
        ok(
            &d.state,
            "/api/v1/channels/1111111111/timeline?view=flat&limit=4&reason=poll",
        ),
    )
    .await
    .expect("the copy answered while its refresh was held");
    assert!(texts(&again).contains(&"a two".to_owned()), "{again}");
    refresh_held
        .entered
        .await
        .expect("the refresh after the back-off reached upstream");
    assert_eq!(
        d.flat_reads(),
        2,
        "one refused read, one after the back-off"
    );
    let _ = refresh_held.release.send(());
}

/// Percent-encode a cursor for a query string (the served cursor is base64url, but
/// encode anything outside the unreserved set rather than assume).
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
