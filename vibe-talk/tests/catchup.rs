//! `POST /api/v1/channels/{id}/catchup`: one Discuss read. `catchup-side-agent`, slice 1;
//! `#1348 discuss-cache-only` for the fetch.
//!
//! The window fetch is asserted at [`ops::catchup_fetch`] over a channel the message cache
//! really holds, with the chat fake's sent-request count frozen: a catch-up must make and
//! begin ZERO provider calls (owner reply 414). The endpoint is asserted for its shape, its
//! one recorded model call (system = the shipped default), its cache-miss answer, and its
//! refusals. What the builder puts in the prompt — labels, fences, the unread set it
//! reports — is the builder's own test file's business.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use vibe_talk::auth::Scope;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::ops::{
    CatchupFetch, CatchupFill, CatchupPeriod, CatchupTruncationReason, CatchupWindowRequest,
};
use vibe_talk::store::StateStore as _;
use vibe_talk::testing::{self, CountingChat, READ_TOKEN, WRITE_CHANNEL, WRITE_TOKEN};
use vibe_talk::threads::{TimelinePage, TimelineRequest, TimelineView};

const THREAD_A: &str = "thread-A";

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

/// One fixture message `seq` seconds after the base, so ids and times agree in order.
fn message(seq: i64, thread: Option<(&str, bool)>, noise: bool) -> Message {
    let ms = base_ms() + seq * 1_000;
    let numeric = MessageId::at_time_ms(ms).numeric().expect("snowflake");
    Message {
        system: None,
        edited_timestamp: None,
        id: MessageId(numeric.to_string()),
        channel_id: ChannelId(WRITE_CHANNEL.to_owned()),
        author: format!("author-{seq}"),
        author_id: UserId("7".to_owned()),
        author_is_bot: false,
        timestamp: vibe_talk::clock::iso_from_ms(ms),
        spoken_time: String::new(),
        reply_to: None,
        // A noise fixture carries the default rule's own text: every read re-marks noise
        // from the rules, so the flag alone would not survive the fetch.
        content: if noise {
            "Working…".to_owned()
        } else {
            format!("message {seq}")
        },
        spoken_content: String::new(),
        content_html: String::new(),
        noise,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        thread: thread.map(|(thread_id, is_root)| vibe_talk::threads::MessageThread {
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

/// The upstream stand-in: serves timeline pages from a Vec and counts every timeline read,
/// so a test can prove a catch-up sent nothing upstream.
#[derive(Default)]
struct Backend {
    messages: Mutex<Vec<Message>>,
    timeline_reads: Mutex<usize>,
    /// Names this provider holds apart from a thread's root, by thread id
    /// (`#3467`): a Discord forum thread carries its name on the thread
    /// object itself, so a thread detail's summary names the thread
    /// whatever its first message says.
    thread_names: Mutex<Vec<(String, String)>>,
}

impl Backend {
    fn reads(&self) -> usize {
        *self.timeline_reads.lock().expect("reads")
    }

    /// Hold `name` for `thread`, as a forum channel would.
    fn name_thread(&self, thread: &str, name: &str) {
        self.thread_names
            .lock()
            .expect("names")
            .push((thread.to_owned(), name.to_owned()));
    }
}

#[async_trait::async_trait]
impl ChatClient for Backend {
    fn provider_name(&self) -> &str {
        "Catchup Test"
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
        *self.timeline_reads.lock().expect("reads") += 1;
        let all = self.messages.lock().expect("messages").clone();
        let source: Vec<Message> = match request.view {
            TimelineView::Flat => all,
            TimelineView::Main => all
                .into_iter()
                .filter(|held| held.thread.as_ref().is_none_or(|held| held.is_root))
                .collect(),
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
        // A thread detail for a thread this provider names carries the
        // summary Discord's own read carries (`#3467`): the held name as
        // its title, the root it read beside it, and the same summary in
        // `counted_threads`, since that thread is all the read counted.
        // No stamp rides along, because classing is this server's work.
        let summary = (request.view == TimelineView::Thread)
            .then(|| {
                let thread = request.thread_id.as_deref()?;
                let name = self
                    .thread_names
                    .lock()
                    .expect("names")
                    .iter()
                    .find(|(held, _)| held == thread)
                    .map(|(_, name)| name.clone())?;
                let root = source
                    .iter()
                    .find(|held| held.thread.as_ref().is_some_and(|held| held.is_root))
                    .cloned();
                let updated_at = source
                    .last()
                    .map(|held| held.timestamp.clone())
                    .unwrap_or_default();
                Some(vibe_talk::threads::ThreadSummary {
                    class: None,
                    system: None,
                    id: thread.to_owned(),
                    root,
                    title: name,
                    reply_count: Some(u64::try_from(source.len().saturating_sub(1)).unwrap_or(0)),
                    reply_count_exact: false,
                    updated_at,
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
            })
            .flatten();
        Ok(TimelinePage {
            messages: page.clone(),
            thread: summary.clone(),
            counted_threads: summary.map(|summary| vec![summary]),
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

fn backend_with(messages: Vec<Message>) -> Arc<Backend> {
    let backend = Arc::new(Backend::default());
    *backend.messages.lock().expect("messages") = messages;
    backend
}

/// A summarizer state whose chat is `backend` and whose message cache is installed: fill it
/// with ordinary timeline reads (which offer what they read), then count from there — a
/// catch-up must not move the count.
async fn cached_state(
    text: &str,
    backend: Arc<Backend>,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::store::fake::FakeStore>,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    let (mut state, _discord, store, summarizer) = testing::state_with_summarizer(text);
    state.replace_chat(backend);
    let dir = testing::TempDir::new("catchup-cache");
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    (state, store, summarizer, dir)
}

/// Fill the cache with `request`'s read, as a page's ordinary read would, and wait for the
/// cache writer to hold it.
async fn fill(state: &vibe_talk::state::AppState, view: TimelineView, thread_id: Option<&str>) {
    // `#3235`: background refresh is hourly now, so a second fill ages the
    // schedule as the hour would, or the copy answers and nothing new lands.
    state
        .refresh_schedule
        .age(vibe_talk::cache_first::REFRESH_EVERY);
    let mut before: Option<String> = None;
    loop {
        let request = TimelineRequest {
            view,
            thread_id: thread_id.map(str::to_owned),
            before: before.clone(),
            after: None,
            limit: 99,
        };
        let (_, page) = vibe_talk::ops::timeline(state, Scope::Write, WRITE_CHANNEL, &request)
            .await
            .expect("fill read");
        if !page.has_more {
            break;
        }
        before = page.next_before;
        assert!(before.is_some(), "a page with more names its way back");
    }
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(std::time::Duration::from_secs(20)));
}

#[tokio::test]
async fn fetch_windows_to_the_newest_k_and_partitions_read() {
    // 120 messages: more than one 99-message page, so the cache walk really steps back.
    let messages: Vec<Message> = (0..120).map(|seq| message(seq, None, seq == 119)).collect();
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    store
        .dismiss(
            &channel,
            &[
                messages[0].id.clone(),   // outside the window below
                messages[118].id.clone(), // inside it
            ],
        )
        .await
        .expect("dismiss");

    let reads = backend.reads();
    let fetched = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 3),
    )
    .await
    .expect("fetch");
    assert_eq!(backend.reads(), reads, "a catch-up read upstream");
    // The newest message is noise: hidden and counted, so the window is the three newest
    // visible messages the cache held.
    assert_eq!(fetched.noise_hidden, 1);
    let ids: Vec<&str> = fetched
        .messages
        .iter()
        .map(|held| held.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            messages[116].id.as_str(),
            messages[117].id.as_str(),
            messages[118].id.as_str(),
        ],
        "newest three visible, oldest first"
    );
    assert_eq!(
        fetched.read,
        std::collections::HashSet::from([messages[118].id.clone()]),
        "exactly the dismissed id inside the window is read"
    );
    // Reaching the limit isn't truncation without a period: the newest
    // three were what was asked for.
    assert!(!fetched.truncated());
}

#[tokio::test]
async fn fetch_of_a_thread_covers_it_whole_from_the_cache() {
    let mut messages: Vec<Message> = (0..10).map(|seq| message(seq, None, false)).collect();
    let threaded: Vec<Message> = (20..25)
        .map(|seq| message(seq, Some((THREAD_A, seq == 20)), false))
        .collect();
    messages.extend(threaded.clone());
    let backend = backend_with(messages);
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Thread, Some(THREAD_A)).await;

    let reads = backend.reads();
    let fetched = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 2),
    )
    .await
    .expect("fetch");
    assert_eq!(backend.reads(), reads, "a thread catch-up read upstream");
    let ids: Vec<&str> = fetched
        .messages
        .iter()
        .map(|held| held.id.as_str())
        .collect();
    let want: Vec<&str> = threaded.iter().map(|held| held.id.as_str()).collect();
    assert_eq!(ids, want, "the whole thread, though the window asked for 2");
    assert!(!fetched.truncated());
}

/// `#1761`: fill only the newest 99-message page of a 211-message thread, as a
/// page that was opened but never scrolled back leaves the cache.
async fn fill_newest_page(
    state: &vibe_talk::state::AppState,
    view: TimelineView,
    thread_id: Option<&str>,
) {
    let request = TimelineRequest {
        view,
        thread_id: thread_id.map(str::to_owned),
        before: None,
        after: None,
        limit: 99,
    };
    let (_, page) = vibe_talk::ops::timeline(state, Scope::Write, WRITE_CHANNEL, &request)
        .await
        .expect("newest page read");
    assert!(page.has_more, "the fixture thread has older pages");
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(std::time::Duration::from_secs(20)));
}

#[tokio::test]
async fn thread_fill_walks_past_the_newest_page_to_the_whole_thread() {
    // Two seconds apart, so the oldest held row lies below the copy's
    // unsettled band and a chained listing can claim up to it.
    // `#1761`: the cache-only walk stops at the newest page (99 of 211).
    // `#3202`: a Step answers that at once and fetches one page behind it,
    // so the next Step holds 198; explicit All still walks to the start.
    let messages: Vec<Message> = (0..211)
        .map(|seq| message(seq * 2, Some((THREAD_A, seq == 0)), false))
        .collect();
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill_newest_page(&state, TimelineView::Thread, Some(THREAD_A)).await;

    let held_only = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 150),
    )
    .await
    .expect("held fetch");
    assert_eq!(held_only.messages.len(), 99, "the held walk's first page");
    assert_eq!(
        held_only.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkUnproven]
    );

    let mut ended = state.live.subscribe_older();
    let step = |state: vibe_talk::state::AppState| async move {
        vibe_talk::ops::catchup_fetch(
            &state,
            Scope::Write,
            CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 150).with_fill(CatchupFill::Step),
        )
        .await
        .expect("step fetch")
    };
    let stepped = step(state.clone()).await;
    assert_eq!(stepped.messages.len(), 99, "what is held, at once");
    assert!(stepped.truncated() && stepped.fetch_pending && !stepped.fetch_blocked);
    assert!(
        stepped
            .truncation
            .contains(CatchupTruncationReason::ThreadFillIncomplete),
        "a Step says the fill hasn't reached the start: {:?}",
        stepped.truncation
    );
    assert!(older_ended(&mut ended).await.ok);
    let stepped = step(state.clone()).await;
    assert_eq!(stepped.messages.len(), 198, "one fetched page further back");
    assert!(stepped.truncated() && stepped.fetch_pending);
    assert!(older_ended(&mut ended).await.ok);

    let filled = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 150).with_fill(CatchupFill::All),
    )
    .await
    .expect("filled fetch");
    assert_eq!(filled.messages.len(), 211, "the whole thread");
    // Reaching the start settles the walk's reason along with the fill's.
    assert!(!filled.truncated());
    assert!(!filled.fetch_blocked);
    let ids: Vec<&str> = filled
        .messages
        .iter()
        .map(|held| held.id.as_str())
        .collect();
    let want: Vec<&str> = messages.iter().map(|held| held.id.as_str()).collect();
    assert_eq!(ids, want, "every message, oldest first");
}

/// The ids one fetch held, in the order it held them.
fn fetched_ids(fetched: &CatchupFetch) -> Vec<&str> {
    fetched
        .messages
        .iter()
        .map(|held| held.id.as_str())
        .collect()
}

/// One flat channel fetch over `[from, until)`, both in fixture seconds.
async fn period_fetch(
    state: &vibe_talk::state::AppState,
    limit: usize,
    from: i64,
    until: i64,
) -> CatchupFetch {
    vibe_talk::ops::catchup_fetch(
        state,
        Scope::Read,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, limit).in_period(
            CatchupPeriod {
                from_ms: base_ms() + from * 1_000,
                until_ms: base_ms() + until * 1_000,
            },
        ),
    )
    .await
    .expect("period fetch")
}

#[tokio::test]
async fn a_period_fetch_keeps_the_half_open_period_and_counts_its_noise() {
    // `#3451 summary-shared-homes`: Daily's period belongs to the fetch.
    // Noise stands before, inside and after the period, so the whole walk's
    // count and the period's can't be confused for each other.
    let messages = vec![
        message(0, None, false),
        message(5, None, true),
        message(9, None, false),
        message(10, None, false),
        message(12, None, true),
        message(15, None, false),
        message(19, None, false),
        message(20, None, false),
        message(22, None, true),
        message(25, None, false),
    ];
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    store
        .dismiss(
            &ChannelId(WRITE_CHANNEL.to_owned()),
            &[messages[0].id.clone(), messages[5].id.clone()],
        )
        .await
        .expect("dismiss");

    let reads = backend.reads();
    let fetched = period_fetch(&state, 50, 10, 20).await;
    assert_eq!(backend.reads(), reads, "a period fetch read upstream");
    assert_eq!(
        fetched_ids(&fetched),
        vec![
            messages[3].id.as_str(),
            messages[5].id.as_str(),
            messages[6].id.as_str(),
        ],
        "the boundary at 10 stands, the one at 20 doesn't, and nothing outside does"
    );
    assert_eq!(
        fetched.read,
        std::collections::HashSet::from([messages[5].id.clone()]),
        "the read set answers for the period, not for what it dropped"
    );
    // The walk asked past everything the fixture cache holds, and the file
    // can't prove what stands below its oldest row. That's the only reason
    // here: a limit the window didn't fill cuts no period.
    assert_eq!(
        fetched.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkUnproven]
    );
    // A saved daily window carries the whole walk's noise. Its metric
    // carries the period's, which is why the fetch returns both.
    assert_eq!(fetched.noise_hidden, 3);
    let period = fetched.period.expect("period facts");
    assert_eq!(period.noise_hidden, 1, "only the noise at 12");
    assert_eq!(period.coverage.scope, "main");
}

#[tokio::test]
async fn a_full_period_fetch_carries_the_limit_reason_under_dailys_old_rule() {
    let messages: Vec<Message> = [0, 10, 20, 30, 40]
        .into_iter()
        .map(|seq| message(seq, None, false))
        .collect();
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) = cached_state(&testing::config_toml(), backend).await;
    fill(&state, TimelineView::Flat, None).await;
    let in_period = vec![
        messages[2].id.as_str(),
        messages[3].id.as_str(),
        messages[4].id.as_str(),
    ];

    // The limit really did stop short of the period's start.
    let cut = period_fetch(&state, 3, 15, 45).await;
    assert_eq!(fetched_ids(&cut), in_period);
    assert_eq!(
        cut.truncation.reasons(),
        [CatchupTruncationReason::PeriodMessageLimit]
    );
    // Messages after the period eat slots in the limit first, because the
    // limit caps the newest window and the period cuts what stands. A
    // period fetch never reaches further back to make up for them.
    let eaten = period_fetch(&state, 2, 15, 35).await;
    assert_eq!(fetched_ids(&eaten), vec![messages[3].id.as_str()]);
    assert!(eaten
        .truncation
        .contains(CatchupTruncationReason::PeriodMessageLimit));

    // The possible false positive this slice preserves rather than fixes.
    // The unperioded fetch proves the capped window held messages at 0 and
    // 10, comfortably before the period, yet a full limit whose first
    // in-period message stands after 15 still reads as truncated. Daily's
    // rule never asked whether the fetch reached back before the period.
    let whole = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Read,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 5),
    )
    .await
    .expect("whole fetch");
    assert_eq!(whole.messages.len(), 5);
    let covered = period_fetch(&state, 5, 15, 45).await;
    assert_eq!(fetched_ids(&covered), in_period);
    assert_eq!(
        covered.truncation.reasons(),
        [CatchupTruncationReason::PeriodMessageLimit],
        "behaviour stays identical, false positive included"
    );

    // A message exactly on the boundary settles it. A limit the window
    // didn't fill adds no period reason either, though asking past what
    // the fixture cache holds leaves the walk itself unproven.
    assert!(!period_fetch(&state, 5, 20, 45).await.truncated());
    let roomy = period_fetch(&state, 6, 15, 45).await;
    assert_eq!(
        roomy.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkUnproven]
    );
    // An empty period earns no limit reason however full the fetch stood.
    // That's what lets Daily's quiet path read the fetch's answer whole.
    let quiet = period_fetch(&state, 5, 50, 60).await;
    assert!(quiet.messages.is_empty());
    assert!(!quiet.truncated());

    // Daily's chunk cap joins the fetch's reasons instead of patching its
    // boolean, and adding it twice still names it once.
    let mut truncation = cut.truncation.clone();
    truncation.add(CatchupTruncationReason::ChunkCap);
    truncation.add(CatchupTruncationReason::ChunkCap);
    assert_eq!(
        truncation.reasons(),
        [
            CatchupTruncationReason::PeriodMessageLimit,
            CatchupTruncationReason::ChunkCap,
        ]
    );
    assert!(truncation.is_truncated());
}

#[tokio::test]
async fn a_message_with_no_readable_time_leaves_the_period_but_survives_since() {
    // The cache never holds a timeless row, so an explicit thread fill is
    // the one path that can hand one to the fetch. The control below proves
    // it really arrived, which keeps the period assertion from passing on
    // a message the cache had already dropped.
    let mut timeless = message(15, Some((THREAD_A, false)), false);
    timeless.id = MessageId("no-readable-time".to_owned());
    timeless.timestamp = "not a time".to_owned();
    let messages = vec![
        message(10, Some((THREAD_A, true)), false),
        timeless.clone(),
        message(20, Some((THREAD_A, false)), false),
        message(30, Some((THREAD_A, false)), false),
    ];

    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) = cached_state(&testing::config_toml(), backend).await;
    let since = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 50)
            .with_fill(CatchupFill::All)
            .bounded(Some(base_ms() + 15_000), None),
    )
    .await
    .expect("since fetch");
    assert!(
        fetched_ids(&since).contains(&timeless.id.as_str()),
        "the panel's bound keeps what it can't place: {:?}",
        fetched_ids(&since)
    );
    assert!(!fetched_ids(&since).contains(&messages[0].id.as_str()));

    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) = cached_state(&testing::config_toml(), backend).await;
    let fetched = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, THREAD_A, 50)
            .with_fill(CatchupFill::All)
            .in_period(CatchupPeriod {
                from_ms: base_ms() + 10_000,
                until_ms: base_ms() + 30_000,
            }),
    )
    .await
    .expect("period fetch");
    assert_eq!(
        fetched_ids(&fetched),
        vec![messages[0].id.as_str(), messages[2].id.as_str()],
        "a period can't claim a message it can't place in it"
    );
    // A thread's limit capped nothing, so it earns no period-limit reason.
    assert!(!fetched.truncated());
}

#[tokio::test]
async fn the_panels_bounds_apply_in_the_fetch() {
    let messages: Vec<Message> = (0..6).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;

    let reads = backend.reads();
    let named = vec![
        messages[1].id.clone(),
        messages[3].id.clone(),
        messages[5].id.clone(),
    ];
    let fetched = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 6)
            .bounded(Some(base_ms() + 2_000), Some(&named)),
    )
    .await
    .expect("bounded fetch");
    assert_eq!(backend.reads(), reads, "a bounded fetch read upstream");
    assert_eq!(
        fetched_ids(&fetched),
        vec![messages[3].id.as_str(), messages[5].id.as_str()],
        "since drops the named message before it, and the rest weren't named"
    );
    // A bound is what the reader chose, not a window cut short.
    assert!(!fetched.truncated());
    assert!(fetched.period.is_none());
}

/// `#3202 vibe-talk-discuss-preview-cache-only`: one preview through the
/// real router while a scripted upstream hold is in place. The hold must
/// be entered (a behind read really began) and the request must finish
/// before it is released; 20s is a hang backstop, never a latency claim.
async fn preview_while_held(
    app: &axum::Router,
    held: &mut testing::HeldRead,
) -> (StatusCode, Value) {
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/preview?thread_id={THREAD_A}");
    let app = app.clone();
    let task = tokio::spawn(async move { get(&app, &path, WRITE_TOKEN).await });
    tokio::time::timeout(std::time::Duration::from_secs(20), &mut held.entered)
        .await
        .expect("a behind read began")
        .expect("the hold was entered");
    tokio::time::timeout(std::time::Duration::from_secs(20), task)
        .await
        .expect("the preview answered before upstream was released")
        .expect("the preview task ran")
}

async fn older_ended(
    ended: &mut tokio::sync::broadcast::Receiver<vibe_talk::contract::LiveOlderEvent>,
) -> vibe_talk::contract::LiveOlderEvent {
    tokio::time::timeout(std::time::Duration::from_secs(20), ended.recv())
        .await
        .expect("the behind page said it ended")
        .expect("an older event")
}

/// As [`cached_state`], with the backend counted from the start: wrapping
/// it after the cache was installed would re-route the channel unverified.
async fn cached_counting_state(
    backend: Arc<Backend>,
) -> (
    vibe_talk::state::AppState,
    Arc<CountingChat>,
    testing::TempDir,
) {
    let (mut state, _discord, _store, _summarizer) =
        testing::state_with_summarizer(&testing::config_toml());
    let counting = Arc::new(CountingChat::new(backend));
    state.replace_chat(counting.clone());
    let dir = testing::TempDir::new("catchup-counting-cache");
    let clock = testing::ManualClock::at(base_ms() + 3_600_000);
    let state = testing::with_message_cache(state, dir.path(), clock).await;
    (state, counting, dir)
}

#[tokio::test]
async fn a_truncated_thread_preview_answers_held_at_once_and_grows_one_durable_page_at_a_time() {
    // `#3202`: the held 99 answer at once while the one behind page is
    // held upstream; a repeat starts no second read; each released page
    // is chained into the copy, so the next preview really holds 198,
    // then the whole 211 (a bare rows-only offer would fall back to 99).
    let messages: Vec<Message> = (0..211)
        .map(|seq| message(seq * 2, Some((THREAD_A, seq == 0)), false))
        .collect();
    let backend = backend_with(messages);
    let (state, counting, _dir) = cached_counting_state(backend).await;
    fill_newest_page(&state, TimelineView::Thread, Some(THREAD_A)).await;
    let base = counting.count("fetch_timeline");
    let mut ended = state.live.subscribe_older();
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/preview?thread_id={THREAD_A}");

    let mut held = counting.hold_next("fetch_timeline");
    let (status, body) = preview_while_held(&app, &mut held).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(99), "{body}");
    assert_eq!(body["window"]["truncated"], json!(true), "{body}");
    assert_eq!(body["fetch_pending"], json!(true), "{body}");
    assert!(body["window"].get("fetch_blocked").is_none(), "{body}");
    assert_eq!(counting.count("fetch_timeline"), base + 1);

    let (status, again) = get(&app, &path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["window"]["count"], json!(99), "{again}");
    assert_eq!(again["fetch_pending"], json!(true), "{again}");
    assert_eq!(
        counting.count("fetch_timeline"),
        base + 1,
        "a repeat while the claim is held started a second read"
    );

    let _ = held.release.send(());
    assert!(older_ended(&mut ended).await.ok);
    let mut held = counting.hold_next("fetch_timeline");
    let (status, body) = preview_while_held(&app, &mut held).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(198), "{body}");
    assert_eq!(body["fetch_pending"], json!(true), "{body}");
    assert_eq!(counting.count("fetch_timeline"), base + 2);
    let _ = held.release.send(());
    assert!(older_ended(&mut ended).await.ok);

    let (status, body) = get(&app, &path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(211), "{body}");
    assert_eq!(body["window"]["truncated"], json!(false), "{body}");
    assert!(
        body.get("fetch_pending").is_none(),
        "omitted when false: {body}"
    );
    assert_eq!(
        counting.count("fetch_timeline"),
        base + 2,
        "a whole thread read on"
    );
}

#[tokio::test]
async fn a_failed_preview_page_blocks_the_next_preview_without_a_new_read() {
    // `#3202`: the behind page's failure backs the view off, so the next
    // preview says fetch_blocked over what is held and begins nothing.
    let messages: Vec<Message> = (0..211)
        .map(|seq| message(seq, Some((THREAD_A, seq == 0)), false))
        .collect();
    let backend = backend_with(messages);
    let (state, counting, _dir) = cached_counting_state(backend).await;
    fill_newest_page(&state, TimelineView::Thread, Some(THREAD_A)).await;
    let base = counting.count("fetch_timeline");
    let mut ended = state.live.subscribe_older();
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/preview?thread_id={THREAD_A}");
    counting.fail_next(
        "fetch_timeline",
        Some(TimelineView::Thread),
        ChatError::Transport("the provider is down".to_owned()),
    );
    let (status, body) = get(&app, &path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetch_pending"], json!(true), "{body}");
    assert!(
        !older_ended(&mut ended).await.ok,
        "the failure said it ended"
    );
    let (status, body) = get(&app, &path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(99), "{body}");
    assert_eq!(body["window"]["fetch_blocked"], json!(true), "{body}");
    assert!(body.get("fetch_pending").is_none(), "{body}");
    assert_eq!(
        counting.count("fetch_timeline"),
        base + 1,
        "backoff began a read"
    );
}

#[tokio::test]
async fn an_empty_held_thread_preview_is_pending_at_once_then_holds_the_newest_page() {
    // `#3202`: nothing held is an empty pending answer, never the newest
    // provider page awaited in the request.
    let messages: Vec<Message> = (0..211)
        .map(|seq| message(seq, Some((THREAD_A, seq == 0)), false))
        .collect();
    let backend = backend_with(messages);
    let (state, counting, _dir) = cached_counting_state(backend).await;
    let base = counting.count("fetch_timeline");
    let mut ended = state.live.subscribe_older();
    let app = vibe_talk::http::router(state);
    let mut held = counting.hold_next("fetch_timeline");
    let (status, body) = preview_while_held(&app, &mut held).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(0), "{body}");
    assert_eq!(body["fetch_pending"], json!(true), "{body}");
    assert_eq!(counting.count("fetch_timeline"), base + 1);
    let _ = held.release.send(());
    assert!(older_ended(&mut ended).await.ok);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/preview?thread_id={THREAD_A}");
    let (status, body) = get(&app, &path, WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(99), "{body}");
    assert_eq!(body["fetch_pending"], json!(true), "{body}");
    // Let the step that preview began finish, so nothing outlives the case.
    let _ = older_ended(&mut ended).await;
}

#[tokio::test]
async fn a_211_message_thread_is_filled_chunked_and_counted() {
    // `#1761`: only the newest page is held; the read fills the rest, then a
    // window over one call's body budget is summarized in ordered chunks and
    // merged, its coverage in the window rather than the briefing (`#3232`).
    let messages: Vec<Message> = (0..211)
        .map(|seq| {
            let mut held = message(seq, Some((THREAD_A, seq == 0)), false);
            held.content = format!("message {seq} {}", "detail ".repeat(50));
            held
        })
        .collect();
    let backend = backend_with(messages.clone());
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill_newest_page(&state, TimelineView::Thread, Some(THREAD_A)).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    summarizer.answer_with("one point worth knowing");
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    let (status, body) = post(
        &app,
        &path,
        Some(WRITE_TOKEN),
        &json!({ "thread_id": THREAD_A }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(211), "{body}");
    assert_eq!(body["window"]["truncated"], json!(false), "{body}");
    let text = body["text"].as_str().expect("text");
    // `#3232`: coverage lives in the window, where the page prints one
    // labelled line; the briefing itself states no count.
    assert!(!text.contains("Covers all"), "{text}");
    // Chunks plus one merge; the chunk prompts together name every message.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 3, "two chunks and a merge: {calls:?}");
    let cited = |prompt: &str| -> std::collections::HashSet<String> {
        prompt
            .split("[m:")
            .skip(1)
            .filter_map(|rest| rest.split(&[' ', '|', ']'][..]).next().map(str::to_owned))
            .filter(|id| id != "<full-id>")
            .collect()
    };
    let covered: std::collections::HashSet<String> = cited(&calls[0].1)
        .union(&cited(&calls[1].1))
        .cloned()
        .collect();
    let want: std::collections::HashSet<String> = messages
        .iter()
        .map(|held| held.id.as_str().to_owned())
        .collect();
    assert_eq!(covered, want, "every message in exactly one chunk");
    assert!(calls[2].1.contains("211"), "the merge names the count");
}

#[tokio::test]
async fn fetch_from_an_empty_cache_holds_nothing_and_reads_nothing() {
    let backend = backend_with(vec![message(0, None, false)]);
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    // Nothing filled: the provider has a message, the cache holds none of the channel.
    let fetched = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 150),
    )
    .await
    .expect("fetch");
    assert!(fetched.messages.is_empty(), "the cache holds nothing here");
    assert_eq!(backend.reads(), 0, "a cache miss went upstream to fill it");
}

async fn get(app: &axum::Router, path: &str, token: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("GET")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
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

async fn post(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: &Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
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

#[tokio::test]
async fn the_endpoint_answers_with_the_fake_text_and_the_contract_shape() {
    let text = testing::config_toml() + "\n[summaries]\ncatchup_window_messages = 2\n";
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages.clone());
    let (state, _store, summarizer, _dir) = cached_state(&text, backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    summarizer.answer_with("one point worth knowing");
    // The winner names the model now, never the configured one
    // (`#3457`), so the fake says who answered as a backend would.
    summarizer.script_prompt_winners(vec![vibe_talk::summarize::CallWinner {
        backend: vibe_talk::summarize::agent::BACKEND.to_owned(),
        dialect: None,
        model: Some("fake-model".to_owned()),
    }]);
    let app = vibe_talk::http::router(state);
    // The page learns before any click that Discuss can answer here.
    let (status, config) = get(&app, "/api/v1/client-config", READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert_eq!(config["discuss_available"], json!(true), "{config}");
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    let reads = backend.reads();
    let (status, body) = post(&app, &path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "the endpoint read upstream");
    assert_eq!(body["text"], json!("one point worth knowing"), "{body}");
    assert_eq!(body["backend"], json!(vibe_talk::summarize::agent::BACKEND));
    assert_eq!(body["model"], json!("fake-model"));
    assert_eq!(body["thread_id"], Value::Null);
    assert_eq!(body["view"], json!("flat"));
    assert_eq!(
        body["window"]["count"],
        json!(2),
        "the configured window: {body}"
    );
    assert_eq!(
        body["window"]["from_id"],
        json!(messages[3].id.as_str()),
        "{body}"
    );
    assert_eq!(
        body["window"]["through_id"],
        json!(messages[4].id.as_str()),
        "{body}"
    );
    assert_eq!(body["window"]["truncated"], json!(false));
    assert!(body["unread_ids"].is_array() && body["markable_ids"].is_array());
    assert!(body["footer_links"].is_array());
    // The stamp: cache and model apart, fields present and typed, nothing timed.
    for field in ["context_ms", "model_ms", "total_ms", "input_chars"] {
        assert!(body["stamp"][field].is_number(), "stamp.{field}: {body}");
    }
    assert_eq!(body["stamp"]["output_chars"], json!(23));
    for field in ["first_token_ms", "input_tokens", "output_tokens"] {
        assert_eq!(body["stamp"][field], Value::Null, "stamp.{field}: {body}");
    }
    // Exactly one model call, under the shipped default instruction.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, vibe_talk::catchup::DEFAULT_SYSTEM_PROMPT);

    // Write scope only, and a view this route does not serve is refused by name.
    assert_eq!(
        post(&app, &path, Some(READ_TOKEN), &json!({})).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&app, &path, None, &json!({})).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&app, &path, Some(WRITE_TOKEN), &json!({"view": "threads"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_cache_resolved_cite_outside_the_window_links_out_with_no_upstream_read() {
    // `#1395 discuss-scope-binding` (Slack 017): the window holds the
    // newest two; the model also cites an older cached message in another
    // thread and one id that resolves to nothing. The cached one stays a
    // link with the out-of-scope mark; the hallucinated one is dropped;
    // no provider read happens (the fake's count is frozen).
    let text = testing::config_toml() + "\n[summaries]\ncatchup_window_messages = 2\n";
    let mut messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    messages[0] = message(0, Some((THREAD_A, false)), false);
    let in_id = messages[4].id.as_str().to_owned();
    let out_id = messages[0].id.as_str().to_owned();
    let backend = backend_with(messages.clone());
    let (state, _store, summarizer, _dir) = cached_state(&text, backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    summarizer.answer_with(&format!(
        "- newest [m:{in_id}]\n- older thread [m:{out_id}]\n- invented [m:hallucinated-1]"
    ));
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    let reads = backend.reads();
    let (status, body) = post(&app, &path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "resolving cites read upstream");
    let shaped = body["text"].as_str().unwrap_or_default();
    assert!(
        shaped.contains("↩"),
        "in-window cite lost its arrow: {shaped}"
    );
    assert!(
        shaped.contains("↗"),
        "out-of-window cite has no mark: {shaped}"
    );
    assert!(
        shaped.contains("scope=out"),
        "out-of-window cite has no flag: {shaped}"
    );
    assert!(
        shaped.contains("v=thread"),
        "out cite does not open its thread: {shaped}"
    );
    assert!(
        !shaped.contains("hallucinated-1"),
        "hallucinated cite survived: {shaped}"
    );
    assert!(!shaped.contains("[m:"), "a raw citation survived: {shaped}");
    assert_eq!(body["cited_ids"], json!([in_id, out_id]), "{body}");
    // Main is the same global scope: same window as All.
    summarizer.answer_with("same window again");
    let (status, main) = post(&app, &path, Some(WRITE_TOKEN), &json!({"view": "main"})).await;
    assert_eq!(status, StatusCode::OK, "{main}");
    assert_eq!(
        main["window"], body["window"],
        "Main window differs from All: {main}"
    );
    assert_eq!(backend.reads(), reads, "the Main read went upstream");
}

#[tokio::test]
async fn the_endpoint_answers_a_cache_miss_without_a_model_call() {
    let backend = backend_with(vec![message(0, None, false)]);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let (status, body) = post(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/catchup"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), 0, "a cache miss went upstream");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "a cache miss spent a model call"
    );
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("cache holds nothing"),
        "the answer says what is held: {body}"
    );
    assert_eq!(body["window"]["count"], json!(0));
    assert_eq!(body["stamp"]["model_ms"], json!(0));
    // No provider stands beside words the server wrote itself
    // (`#3457` review): `active_backend` used to name whichever
    // entry happened to be standing.
    assert_eq!(body["backend"], json!(""), "{body}");
    assert!(body.get("dialect").is_none(), "{body}");
    assert_eq!(body["model"], json!(""), "{body}");
}

#[tokio::test]
async fn the_preview_names_the_unread_set_and_the_since_bound_trims_the_read() {
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages.clone());
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    summarizer.answer_with("bounded point");
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    // The preview: the whole unread set with its times, no model call, no new upstream read.
    let reads = backend.reads();
    let (status, preview) = get(
        &app,
        &format!("{channel_path}/preview?view=flat"),
        WRITE_TOKEN,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(backend.reads(), reads, "the preview read upstream");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "the preview asked the model"
    );
    assert_eq!(preview["window"]["count"], json!(5), "{preview}");
    assert_eq!(preview["window"]["unread_count"], json!(5), "{preview}");
    let unread = preview["unread"].as_array().expect("unread list");
    assert_eq!(unread.len(), 5);
    assert_eq!(unread[0]["id"], json!(messages[0].id.as_str()));
    let since = unread[3]["at_ms"].as_i64().expect("a creation time");

    // The bounded read covers exactly the unread at/after the bound.
    let (status, body) = post(
        &app,
        &channel_path,
        Some(WRITE_TOKEN),
        &json!({"since_ms": since}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["window"]["count"], json!(2), "{body}");
    assert_eq!(
        body["unread_ids"],
        json!([messages[3].id.as_str(), messages[4].id.as_str()]),
        "{body}"
    );
    assert_eq!(summarizer.prompt_calls().len(), 1);
}

#[tokio::test]
async fn a_summary_is_saved_and_a_second_supersedes_it() {
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["exists"], json!(true), "{record}");
    assert_eq!(record["current_summary"]["text"], json!("first point"));
    assert_eq!(
        record["current_summary"]["covered_ids"]
            .as_array()
            .map(Vec::len),
        Some(5)
    );
    assert_eq!(record["timeline"], json!([]));

    summarizer.answer_with("second point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["current_summary"]["text"], json!("second point"));
    let timeline = record["timeline"].as_array().expect("timeline");
    assert_eq!(timeline.len(), 1, "{record}");
    assert_eq!(timeline[0]["kind"], json!("summary"));
    assert_eq!(timeline[0]["summary"]["text"], json!("first point"));
    // Two model calls total; the record reads spent none.
    assert_eq!(summarizer.prompt_calls().len(), 2);
}

#[tokio::test]
async fn a_followup_appends_both_turns_and_carries_the_transcript() {
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    // Before any summary there is nothing to continue.
    let (status, _body) = post(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        &json!({"text": "and the deploy?"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    summarizer.answer_with("it shipped at noon");
    let (status, body) = post(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        &json!({"text": "and the deploy?"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["you"]["text"], json!("and the deploy?"));
    assert_eq!(body["agent"]["text"], json!("it shipped at noon"));
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].1.contains("and the deploy?") && calls[1].1.contains("first point"),
        "the follow-up carried the transcript: {}",
        calls[1].1
    );
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    let timeline = record["timeline"].as_array().expect("timeline");
    assert_eq!(timeline.len(), 2, "{record}");
    assert_eq!(timeline[0]["turn"]["speaker"], json!("you"));
    assert_eq!(timeline[1]["turn"]["speaker"], json!("agent"));
}

#[tokio::test]
async fn a_followup_uses_the_followup_prompt_not_the_briefing_prompt() {
    // `#2137 vibe-talk-discuss-followup-prompt-and-labels`: through the real
    // router (only the model upstream is the fake), the first summary uses
    // the briefing prompt and the follow-up uses the follow-up prompt.
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    summarizer.answer_with("it shipped at noon");
    let (status, body) = post(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        &json!({"text": "and the deploy?"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, vibe_talk::catchup::DEFAULT_SYSTEM_PROMPT);
    assert_eq!(calls[1].0, vibe_talk::catchup::FOLLOWUP_SYSTEM_PROMPT);
    assert_ne!(calls[1].0, vibe_talk::catchup::DEFAULT_SYSTEM_PROMPT);
    assert!(
        calls[1].0.contains("never restate the question"),
        "the follow-up prompt must forbid restating the question: {}",
        calls[1].0
    );
    assert!(
        calls[1].0.contains("no '## <workstream>' headings"),
        "the follow-up prompt must forbid workstream sections: {}",
        calls[1].0
    );
    assert!(
        calls[1].0.contains("[m:<full-id>]"),
        "the follow-up prompt must keep the citation rule: {}",
        calls[1].0
    );
}

#[tokio::test]
async fn on_an_elevenlabs_only_deployment_discuss_refuses_by_backend_name() {
    // The test configuration names an [elevenlabs] agent and no [summaries.llm]: summaries
    // are fully configured (through the agent), so Discuss must refuse saying it is not
    // available on that backend — never as a bare summariser-not-configured.
    let (mut state, _discord, _store, _summarizer) =
        testing::state_with_summarizer(&testing::config_toml());
    state.replace_chat(backend_with(vec![message(0, None, false)]));
    assert!(state.catchup_summarizer.is_none());
    let app = vibe_talk::http::router(state);
    // And the page learns so at startup: the capability is absent, so its Discuss button is
    // drawn disabled rather than offered and refused on click.
    let (status, config) = get(&app, "/api/v1/client-config", READ_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{config}");
    assert!(
        config.get("discuss_available").is_none(),
        "absent means unavailable: {config}"
    );

    let (status, body) = post(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/catchup"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body["error"],
        json!("discuss_not_available_on_this_backend"),
        "{body}"
    );
    let detail = body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("[summaries.llm]") && detail.contains("ElevenLabs agent"),
        "the refusal names what Discuss needs and the backend in use: {body}"
    );
    // An unknown channel is still a 404 first: the allowlist answers before the backend.
    let (status, _body) = post(
        &app,
        "/api/v1/channels/9999999999/catchup",
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_update_covers_only_the_new_ids_and_merges() {
    // `#1388` landing 2: Update spends one cache-only call over only the
    // unread ids the saved summary did not cover, with the old text as
    // context; the record keeps the old text, appends the new sections and
    // names their cites fresh. No timeline entry is made.
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let new_id = message(6, None, false).id.clone();
    let backend = backend_with(messages.clone());
    let (state, store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state.clone());
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("## Old\n- first point worth knowing");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);

    // Two messages arrive; one is read in the channel before the Update.
    {
        let mut held = backend.messages.lock().expect("messages");
        held.push(message(5, None, false));
        held.push(message(6, None, false));
    }
    fill(&state, TimelineView::Flat, None).await;
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    store
        .dismiss(&channel, &[message(5, None, false).id])
        .await
        .expect("dismiss");

    summarizer.answer_with(&format!("## New\n- second point [m:{}]", new_id.as_str()));
    let reads = backend.reads();
    let (status, body) = post(
        &app,
        &format!("{channel_path}/update"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "the Update read upstream");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2, "the Update spent another call");
    assert!(
        calls[1].1.contains("message 6") && !calls[1].1.contains("message 5"),
        "the delta prompt held more than the new unread: {}",
        calls[1].1
    );
    assert!(
        calls[1].1.contains("first point worth knowing"),
        "the Update lacked the old summary as context: {}",
        calls[1].1
    );
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.starts_with("## Old") && text.contains("second point"),
        "the merged text lost a side: {body}"
    );
    assert_eq!(body["fresh_ids"], json!([new_id.as_str()]), "{body}");
    assert_eq!(
        body["unread_ids"].as_array().map(Vec::len),
        Some(6),
        "covered is the old five plus the one new unread: {body}"
    );
    // Round-trip: a reopen shows the merged summary, timeline untouched.
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["current_summary"]["text"], body["text"], "{record}");
    assert_eq!(
        record["current_summary"]["fresh_ids"],
        json!([new_id.as_str()]),
        "{record}"
    );
    assert_eq!(record["timeline"], json!([]), "{record}");
}

#[tokio::test]
async fn a_nothing_new_update_keeps_whoever_wrote_the_standing_text() {
    // `#3457` review: the delta call answered on a fallback and
    // found nothing new, and the handler stamped the standing text
    // with that fallback anyway. One provider's words read as
    // another's after a quota switch; New-summary already got this
    // right under the same condition.
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    let app = vibe_talk::http::router(state.clone());
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    let winner =
        |backend: &str, dialect: Option<&str>, model: &str| vibe_talk::summarize::CallWinner {
            backend: backend.to_owned(),
            dialect: dialect.map(str::to_owned),
            model: Some(model.to_owned()),
        };

    summarizer.answer_with("## Old\n- first point worth knowing");
    summarizer.script_prompt_winners(vec![winner("messages_api", Some("vertex"), "model-a")]);
    let (status, first) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    // The dialect travels, so the panel can't call this Anthropic.
    assert_eq!(first["backend"], json!("messages_api"), "{first}");
    assert_eq!(first["dialect"], json!("vertex"), "{first}");
    assert_eq!(first["model"], json!("model-a"), "{first}");

    backend
        .messages
        .lock()
        .expect("messages")
        .push(message(5, None, false));
    fill(&state, TimelineView::Flat, None).await;
    summarizer.answer_with("Nothing new since you last read this.");
    summarizer.script_prompt_winners(vec![winner("gemini_api", None, "model-b")]);
    let (status, body) = post(
        &app,
        &format!("{channel_path}/update"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(summarizer.prompt_calls().len(), 2, "the delta call ran");
    assert_eq!(body["text"], first["text"], "{body}");
    assert_eq!(
        (
            body["backend"].clone(),
            body["dialect"].clone(),
            body["model"].clone()
        ),
        (json!("messages_api"), json!("vertex"), json!("model-a")),
        "the response stamped the fallback over the standing text: {body}"
    );
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    let saved = &record["current_summary"];
    assert_eq!(
        (
            saved["backend"].clone(),
            saved["dialect"].clone(),
            saved["model"].clone()
        ),
        (json!("messages_api"), json!("vertex"), json!("model-a")),
        "the saved summary lost its writer: {record}"
    );
}

#[tokio::test]
async fn an_update_without_a_summary_refuses_and_without_news_spends_nothing() {
    let messages: Vec<Message> = (0..3).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    let (status, _body) = post(
        &app,
        &format!("{channel_path}/update"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(summarizer.prompt_calls().is_empty());

    summarizer.answer_with("only point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = post(
        &app,
        &format!("{channel_path}/update"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["text"], json!("only point"), "{body}");
    assert!(
        body["fresh_ids"].as_array().is_none_or(Vec::is_empty),
        "a no-news Update kept green: {body}"
    );
    assert_eq!(
        summarizer.prompt_calls().len(),
        1,
        "a no-news Update spent a model call"
    );
}

#[tokio::test]
async fn a_new_summary_covers_only_the_new_ids_and_archives_the_old() {
    // `#2073 vibe-talk-new-summary-button`: New summary spends one
    // cache-only call over only the unread ids the saved summary did not
    // cover, with no old summary text as context; the fresh summary
    // becomes the record's top and the old one joins the timeline.
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let new_id = message(6, None, false).id.clone();
    let backend = backend_with(messages.clone());
    let (state, store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state.clone());
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    // No summary yet: New summary refuses, spending nothing.
    let (status, _body) = post(
        &app,
        &format!("{channel_path}/new-summary"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(summarizer.prompt_calls().is_empty());

    summarizer.answer_with("## Old\n- first point worth knowing");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);

    // Nothing new yet: New summary refuses, spending nothing.
    let (status, body) = post(
        &app,
        &format!("{channel_path}/new-summary"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        summarizer.prompt_calls().len(),
        1,
        "a no-news New summary spent a call"
    );

    // Two messages arrive; one is read in the channel before the press.
    {
        let mut held = backend.messages.lock().expect("messages");
        held.push(message(5, None, false));
        held.push(message(6, None, false));
    }
    fill(&state, TimelineView::Flat, None).await;
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    store
        .dismiss(&channel, &[message(5, None, false).id])
        .await
        .expect("dismiss");

    summarizer.answer_with(&format!("## Fresh\n- second point [m:{}]", new_id.as_str()));
    let reads = backend.reads();
    let (status, body) = post(
        &app,
        &format!("{channel_path}/new-summary"),
        Some(WRITE_TOKEN),
        &json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "the New summary read upstream");
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2, "the New summary spent another call");
    assert!(
        calls[1].1.contains("message 6") && !calls[1].1.contains("message 5"),
        "the fresh prompt held more than the new unread: {}",
        calls[1].1
    );
    assert!(
        !calls[1].1.contains("first point worth knowing"),
        "the fresh prompt carried the old summary as context: {}",
        calls[1].1
    );
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("second point") && !text.contains("first point"),
        "the fresh text is not fresh alone: {body}"
    );
    assert_eq!(
        body["unread_ids"],
        json!([new_id.as_str()]),
        "covered is only the new unread: {body}"
    );
    // Round-trip (reload persistence): a reopen shows the fresh summary on
    // top and the old one in the timeline under it.
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    assert_eq!(record["current_summary"]["text"], body["text"], "{record}");
    let timeline = record["timeline"].as_array().expect("timeline");
    assert_eq!(
        timeline.len(),
        1,
        "the old summary left the timeline: {record}"
    );
    assert_eq!(timeline[0]["kind"], json!("summary"), "{record}");
    assert!(
        timeline[0]["summary"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("first point worth knowing"),
        "the archived summary lost its text: {record}"
    );
    assert_eq!(
        timeline[0]["summary"]["covered_ids"]
            .as_array()
            .map(Vec::len),
        Some(5),
        "the archived summary lost its covered range: {record}"
    );
}

#[test]
fn a_record_saved_before_fresh_ids_still_loads() {
    // Backward compatibility (`#1388` landing 2): records written before
    // `fresh_ids` existed deserialize with none, and resave without it.
    let text = r#"{
        "current_summary": {
            "view": "flat", "since_ms": null,
            "window": {"count": 1, "unread_count": 1, "read_count": 0,
                       "from_id": "1", "through_id": "1",
                       "truncated": false, "noise_hidden": 0},
            "covered_ids": ["1"], "cited_ids": [], "markable_ids": [],
            "footer_links": [], "text": "old point", "text_html": "",
            "unknown_terms": [], "backend": "fake", "model": "fake-model",
            "stamp": {"context_ms": 1, "model_ms": 2, "first_token_ms": null,
                      "total_ms": 3, "input_tokens": null, "output_tokens": null,
                      "input_chars": 4, "output_chars": 9, "unknown_term_count": 0},
            "created_ms": 1
        },
        "timeline": []
    }"#;
    let record: vibe_talk::contract::DiscussRecord =
        serde_json::from_str(text).expect("an old record still loads");
    let summary = record.current_summary.as_ref().expect("the saved summary");
    assert!(summary.fresh_ids.is_empty());
    let saved = serde_json::to_string(&record).expect("resave");
    assert!(
        !saved.contains("fresh_ids"),
        "an empty fresh set resaved: {saved}"
    );
}

#[tokio::test]
async fn a_followup_may_read_the_cache_with_a_tool_and_never_goes_upstream() {
    // `#1356 discuss-readonly-tools`: the follow-up's model asks for a cached
    // message, the in-process executor serves it from the cache, and the chat
    // upstream's read count never moves. The first summary stays one
    // tool-free call.
    let messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    let wanted = messages[2].id.clone();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        summarizer.prompt_calls().len(),
        1,
        "first summary: one call"
    );
    assert_eq!(
        summarizer.discuss_steps(),
        0,
        "first summary: no tool steps"
    );

    let reads_before = backend.reads();
    summarizer.script_discuss(vec![
        vibe_talk::summarize::discuss::ModelStep::Calls(vec![
            vibe_talk::summarize::discuss::ToolCall {
                id: "call-1".to_owned(),
                name: "read_message".to_owned(),
                arguments: json!({
                    "channel_id": WRITE_CHANNEL,
                    "message_id": wanted.as_str(),
                })
                .to_string(),
            },
        ]),
        vibe_talk::summarize::discuss::ModelStep::Text("message 2, as cached".to_owned()),
    ]);
    let (status, body) = post(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        &json!({"text": "what did message 2 say?"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["agent"]["text"], json!("message 2, as cached"));
    assert_eq!(
        summarizer.discuss_steps(),
        2,
        "one tool step, one answer step"
    );
    assert_eq!(
        backend.reads(),
        reads_before,
        "a Discuss tool must read only the cache, never the chat upstream"
    );
}

#[tokio::test]
async fn a_followup_write_shaped_tool_call_changes_nothing() {
    // `#1356 discuss-readonly-tools`: a model that asks to post is refused as
    // its tool result; nothing is posted and the follow-up still answers.
    let messages: Vec<Message> = (0..3).map(|seq| message(seq, None, false)).collect();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    summarizer.script_discuss(vec![
        vibe_talk::summarize::discuss::ModelStep::Calls(vec![
            vibe_talk::summarize::discuss::ToolCall {
                id: "call-1".to_owned(),
                name: "post_reply".to_owned(),
                arguments: json!({
                    "channel_id": WRITE_CHANNEL,
                    "text": "hello from the model",
                })
                .to_string(),
            },
        ]),
        vibe_talk::summarize::discuss::ModelStep::Text("I cannot post that.".to_owned()),
    ]);
    let (status, body) = post(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        &json!({"text": "post hello for me"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["agent"]["text"], json!("I cannot post that."));
}

/// One POST with the body bytes exactly as given: status, content type, raw body.
/// `#1844 vibe-talk-discuss-followup-422`: the wire shape is the point, so no
/// `Value` round-trip may normalise it first.
async fn post_raw(
    app: &axum::Router,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (StatusCode, String, String) {
    let mut request = Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn a_followup_with_the_pages_exact_request_answers_and_cites_the_found_message() {
    // `#1844`: the page's `deps.api` wrapper serialises the body itself, so the
    // wire bytes are one JSON object — `{"thread_id":null,"text":"..."}` for a
    // channel scope. This test sends those exact bytes through the real router
    // (only the model backend is the fake) and asks the owner's own question:
    // find the message about the transitive provenance closure.
    let mut messages: Vec<Message> = (0..5).map(|seq| message(seq, None, false)).collect();
    messages[3].content =
        "what is the upshot of the transitive provenance closure work?".to_owned();
    let found_id = messages[3].id.as_str().to_owned();
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, _body) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);

    summarizer.answer_with(&format!(
        "That is the message asking about the closure work [m:{found_id}]. The binary TCB is the closure itself."
    ));
    let wire = "{\"thread_id\":null,\"text\":\"Find the message where I ask about upshot of the transitive provenance closure work.  What's the binary TCB\"}";
    let (status, content_type, raw) = post_raw(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        wire,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(content_type.contains("application/json"), "{content_type}");
    let body: Value = serde_json::from_str(&raw).expect("json answer");
    assert_eq!(
        body["you"]["text"],
        json!("Find the message where I ask about upshot of the transitive provenance closure work.  What's the binary TCB"),
        "{body}"
    );
    let answer = body["agent"]["text"].as_str().expect("agent text");
    assert!(
        answer.contains(&format!("m=discord:{WRITE_CHANNEL}:{found_id}")),
        "the answer links the found message: {answer}"
    );
    assert!(
        !answer.contains("[m:"),
        "no raw citation token is printed: {answer}"
    );
    let agent_html = body["agent"]["text_html"].as_str().expect("agent html");
    assert!(
        agent_html.contains("href=") && agent_html.contains(&found_id),
        "the found message is not linked in the rendered answer: {agent_html}"
    );
    // Both turns joined the record, and exactly one extra model call was spent.
    let (status, record) = get(&app, &format!("{channel_path}/record"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{record}");
    let timeline = record["timeline"].as_array().expect("timeline");
    assert_eq!(timeline.len(), 2, "{record}");
    assert_eq!(summarizer.prompt_calls().len(), 2);
}

#[tokio::test]
async fn a_malformed_followup_body_answers_json_never_plain_text() {
    // `#1844`: whatever is wrong with the body — double-encoded (what the page
    // sent while the wrapper serialised twice), unparseable, or the wrong
    // shape — the answer is the JSON error contract, so the page can show the
    // real reason instead of "returned non-JSON".
    let backend = backend_with(vec![message(0, None, false)]);
    let (state, _store, summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/messages");

    let double_encoded =
        serde_json::to_string(&json!({"thread_id": null, "text": "hi"}).to_string())
            .expect("double-encoded");
    for wire in [double_encoded.as_str(), "{not json", "{\"text\":123}"] {
        let (status, content_type, raw) = post_raw(&app, &path, Some(WRITE_TOKEN), wire).await;
        assert!(status.is_client_error(), "{wire} -> {status}: {raw}");
        assert!(
            content_type.contains("application/json"),
            "{wire} -> {content_type}: {raw}"
        );
        let body: Value =
            serde_json::from_str(&raw).unwrap_or_else(|_| panic!("{wire} -> not JSON: {raw}"));
        assert!(
            body["error"].as_str().is_some_and(|code| !code.is_empty()),
            "{wire} -> {body}"
        );
        assert!(
            body["detail"].as_str().is_some_and(|why| !why.is_empty()),
            "{wire} -> {body}"
        );
    }
}

#[tokio::test]
async fn a_followup_find_reaches_the_askers_message_after_the_summary_window() {
    // `#1858`: the summary is saved over the first three messages with a
    // two-message window; the owner's "where I ask" message lands after the
    // summary's through_id, followed by newer chat that pushes it out of
    // the newest window. The follow-up must still be shown that message
    // (cache-only), be told the find rule, and cite it.
    let text = testing::config_toml() + "\n[summaries]\ncatchup_window_messages = 2\n";
    let mut messages: Vec<Message> = (0..3).map(|seq| message(seq, None, false)).collect();
    let mut target = message(4, None, false);
    target.content = "what is the upshot of the transitive provenance closure work?".to_owned();
    let target_id = target.id.as_str().to_owned();
    messages.push(message(3, None, false));
    messages.push(target);
    messages.push(message(5, None, false));
    messages.push(message(6, None, false));
    let through_id = messages[2].id.as_str().to_owned();
    let later: Vec<Message> = messages.split_off(3);
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) = cached_state(&text, backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state.clone());
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, summary) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(
        summary["window"]["through_id"],
        json!(through_id),
        "the summary window ends before the target: {summary}"
    );

    // The rest of the channel lands, the target among it; the cache holds it.
    backend
        .messages
        .lock()
        .expect("messages")
        .extend(later.iter().cloned());
    fill(&state, TimelineView::Flat, None).await;

    summarizer.answer_with(&format!("You asked that here [m:{target_id}]."));
    let reads = backend.reads();
    let wire = "{\"thread_id\":null,\"text\":\"Find the message where I ask about upshot of the transitive provenance closure work.  What's the binary TCB\"}";
    let (status, _content_type, raw) = post_raw(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        wire,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert_eq!(backend.reads(), reads, "the follow-up read upstream");
    let body: Value = serde_json::from_str(&raw).expect("json answer");
    let answer = body["agent"]["text"].as_str().expect("agent text");
    assert!(
        answer.contains(&format!("m=discord:{WRITE_CHANNEL}:{target_id}")),
        "the answer does not link the asker's message: {answer}"
    );
    let calls = summarizer.prompt_calls();
    let prompt = &calls.last().expect("a follow-up call").1;
    let target_line = prompt
        .lines()
        .find(|line| line.contains(&target_id))
        .expect("the target message in the prompt");
    assert!(
        target_line.contains("transitive provenance closure"),
        "the target line is not the asker's message: {target_line}"
    );
    assert!(
        prompt.contains("answer SHORT") && prompt.contains("[OWNER]"),
        "the find rule is missing from the prompt: {prompt}"
    );
    assert!(
        prompt.contains("answer that part in one short line, citing the message it"),
        "the rule does not require answering the rest in one cited line: {prompt}"
    );
}

#[tokio::test]
async fn a_followup_find_over_a_long_gap_stays_bounded_and_still_reaches_the_asker() {
    // `#1865`: hundreds of held messages between the summary window and the
    // newest; the step-back is bounded in count and each gap message trimmed,
    // so the context stays under a cap — and the asker's message, inside the
    // bounded reach, is still shown and cited.
    let text = testing::config_toml() + "\n[summaries]\ncatchup_window_messages = 2\n";
    let mut target = message(250, None, false);
    target.content = "what is the upshot of the transitive provenance closure work?".to_owned();
    let target_id = target.id.as_str().to_owned();
    let mut messages: Vec<Message> = (0..3).map(|seq| message(seq, None, false)).collect();
    let mut later: Vec<Message> = (3..303)
        .map(|seq| {
            let mut held = message(seq, None, false);
            held.content = format!("gap message {seq} {}", "detail ".repeat(60));
            held
        })
        .collect();
    later[247] = target;
    messages.extend(later);
    let later: Vec<Message> = messages.split_off(3);
    let backend = backend_with(messages);
    let (state, _store, summarizer, _dir) = cached_state(&text, backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state.clone());
    let channel_path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");

    summarizer.answer_with("first point");
    let (status, _summary) = post(&app, &channel_path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    backend
        .messages
        .lock()
        .expect("messages")
        .extend(later.iter().cloned());
    fill(&state, TimelineView::Flat, None).await;

    summarizer.answer_with(&format!("You asked that here [m:{target_id}]."));
    let reads = backend.reads();
    let wire = "{\"thread_id\":null,\"text\":\"Find the message where I ask about upshot of the transitive provenance closure work.  What's the binary TCB\"}";
    let (status, _content_type, raw) = post_raw(
        &app,
        &format!("{channel_path}/messages"),
        Some(WRITE_TOKEN),
        wire,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert_eq!(backend.reads(), reads, "the follow-up read upstream");
    let calls = summarizer.prompt_calls();
    let prompt = &calls.last().expect("a follow-up call").1;
    let context_lines = prompt.matches("\n[m:").count();
    assert!(
        context_lines <= 194,
        "the widened context is unbounded: {context_lines} message lines"
    );
    assert!(
        prompt.chars().count() < 90_000,
        "the widened context is untrimmed: {} chars",
        prompt.chars().count()
    );
    assert!(
        prompt.contains("transitive provenance closure"),
        "the asker's message never reached the model"
    );
    let body: Value = serde_json::from_str(&raw).expect("json answer");
    let answer = body["agent"]["text"].as_str().expect("agent text");
    assert!(
        answer.contains(&format!("m=discord:{WRITE_CHANNEL}:{target_id}")),
        "the answer does not link the asker's message: {answer}"
    );
}

#[tokio::test]
async fn a_discuss_tool_calls_a_bridge_warning_read() {
    // `#3401`: Discuss tools bypass the context builder, so the fetch's own read set has to
    // carry the warning or read_page and find_message call it unread.
    let mut warning = message(0, None, false);
    warning.author = "bridge".to_owned();
    warning.author_is_bot = true;
    warning.content = "[agentctl chat bridge] WARNING: _1 of your messages to coord5 has not \
                       reached it, the oldest sent 5 min ago (20:40 ET, \"message a\"). \
                       Why: request remains pending. This notice is updated in place in 5 \
                       min unless they are delivered; `agentctl chat alarm ack` silences it \
                       until the held messages or the reason change._"
        .to_owned();
    let id = warning.id.clone();
    let backend = backend_with(vec![warning]);
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Flat, None).await;
    for (name, arguments) in [
        ("read_page", json!({ "channel_id": WRITE_CHANNEL })),
        (
            "find_message",
            json!({ "channel_id": WRITE_CHANNEL, "query": "messages to coord5 has not reached" }),
        ),
        (
            "read_message",
            json!({ "channel_id": WRITE_CHANNEL, "message_id": id.as_str() }),
        ),
    ] {
        let text = vibe_talk::mcp::protocol::execute_discuss_tool(&state, name, &arguments)
            .await
            .expect(name);
        assert!(
            text.contains(id.as_str()) && text.contains("| read") && !text.contains("| unread"),
            "{name}: {text}"
        );
    }
}

// --- `#3467`: Discuss never ingests infrastructure ---------------------------
//
// Every classification below comes from a real path. The cache fills through
// `ops::timeline`, which records nothing, and the store is asserted empty
// wherever a title alone has to carry the proof, so no fixture hand-builds
// an exclusion for the fetch to agree with. The one store record here is the
// poster's own, written through `record_system_thread` exactly as the
// request loop will write it. Accounts stay distinct throughout: vibe-talk's
// bot (the backend's identity) opens the weekly thread and asks, a configured
// coding agent answers, Ada does the ordinary work, and the owner is the
// owner.

const SYSTEM_BOT: &str = "7";
const SYSTEM_AGENT: &str = "8";
const SYSTEM_ADA: &str = "9";
const SYSTEM_OWNER: &str = "1000000000000000001";
const WEEKLY: &str = "weekly-definitions";
const ORDINARY_THREAD: &str = "ordinary-thread";
const TRACE_THREAD: &str = "liaison-trace";

/// The test configuration with the coding agent named where the legacy
/// Discord provider reads it and an owner beside it. Appending either one
/// wouldn't do: `coding_agent_user_ids` after `[[channels]]` belongs to no
/// provider at all.
fn system_config() -> String {
    testing::config_toml().replacen(
        "[discord]\n",
        &format!("[discord]\ncoding_agent_user_ids = [\"{SYSTEM_AGENT}\"]\n"),
        1,
    ) + &format!("\n[owner]\nuser_ids = [\"{SYSTEM_OWNER}\"]\n")
}

/// One fixture message from `author_id`, saying `content`.
fn said(seq: i64, author_id: &str, content: &str) -> Message {
    let mut held = message(seq, None, false);
    held.author = match author_id {
        SYSTEM_BOT => "vibe-talk".to_owned(),
        SYSTEM_AGENT => "coding agent".to_owned(),
        SYSTEM_OWNER => "Reader".to_owned(),
        _ => "Ada".to_owned(),
    };
    held.author_id = UserId(author_id.to_owned());
    held.author_is_bot = matches!(author_id, SYSTEM_BOT | SYSTEM_AGENT);
    held.content = content.to_owned();
    held
}

/// `held` standing in `thread`, naming `root` as its root the way both
/// providers' replies do. The root carries its own id there too.
fn in_thread(mut held: Message, thread: &str, is_root: bool, root: &MessageId) -> Message {
    held.thread = message(0, Some((thread, is_root)), false).thread;
    if let Some(record) = held.thread.as_mut() {
        record.root_message_id = Some(root.clone());
    }
    held
}

/// The weekly thread at `root_seq`, `envelope_seq` and `answer_seq`: the bot
/// opens it under the fixed title and asks, the coding agent answers.
fn weekly_thread(root_seq: i64, envelope_seq: i64, answer_seq: i64) -> Vec<Message> {
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let root = said(root_seq, SYSTEM_BOT, &title);
    let root_id = root.id.clone();
    vec![
        in_thread(root, WEEKLY, true, &root_id),
        in_thread(
            said(
                envelope_seq,
                SYSTEM_BOT,
                "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
        in_thread(
            said(
                answer_seq,
                SYSTEM_AGENT,
                "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
    ]
}

/// Fill Main and each named thread, as page reads would. The internal read
/// classes nothing, so whatever the fetch leaves out afterwards it derived
/// itself.
async fn fill_system(state: &vibe_talk::state::AppState, threads: &[&str]) {
    fill(state, TimelineView::Main, None).await;
    for thread in threads {
        fill(state, TimelineView::Thread, Some(thread)).await;
    }
}

/// The store holds no system row at all: the fill recorded nothing, which is
/// what makes a title-only case a proof rather than a memory.
async fn assert_no_system_rows(store: &vibe_talk::store::fake::FakeStore) {
    let rows = store
        .system_threads(&ChannelId(WRITE_CHANNEL.to_owned()))
        .await
        .expect("system rows");
    assert!(rows.is_empty(), "the fill classed something: {rows:?}");
}

/// Every one of `messages` really reached the copy, words and all. Without
/// this control an empty window could mean a fill that never landed.
async fn assert_held(state: &vibe_talk::state::AppState, messages: &[Message]) {
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    for wanted in messages {
        let held = state
            .message_cache
            .held_message(&channel, &wanted.id)
            .await
            .unwrap_or_else(|| panic!("the copy doesn't hold {:?}: {}", wanted.id, wanted.content));
        assert_eq!(held.content, wanted.content);
    }
}

/// One cache-only fetch, with the provider's read count frozen around it.
async fn system_fetch(
    state: &vibe_talk::state::AppState,
    backend: &Backend,
    request: CatchupWindowRequest<'_>,
) -> CatchupFetch {
    let reads = backend.reads();
    let fetched = vibe_talk::ops::catchup_fetch(state, Scope::Write, request)
        .await
        .expect("fetch");
    assert_eq!(backend.reads(), reads, "a catch-up read upstream");
    fetched
}

#[tokio::test]
async fn flat_main_a_thread_scope_and_named_ids_all_leave_the_weekly_thread_out() {
    // `#3467`. Transcripts were never excluded here — Main brings a trace
    // root and Flat its whole day — so system needed its own gate, and the
    // trace standing beside the weekly thread is what says the gate knows
    // which class it's for. The trace earns its class from its root's whole
    // text through the same fill, never from a stamp this fixture wrote.
    let before = said(0, SYSTEM_ADA, "ordinary before the weekly thread");
    let ordinary_root = said(10, SYSTEM_ADA, "ordinary root about the cache");
    let ordinary_root_id = ordinary_root.id.clone();
    let ordinary_root = in_thread(ordinary_root, ORDINARY_THREAD, true, &ordinary_root_id);
    let ordinary_reply = in_thread(
        said(12, SYSTEM_AGENT, "ordinary reply: the cache proof is done"),
        ORDINARY_THREAD,
        false,
        &ordinary_root_id,
    );
    let trace_root = said(
        20,
        SYSTEM_AGENT,
        "liaison main session trace, 2026-09-20 ET",
    );
    let trace_root_id = trace_root.id.clone();
    let trace_root = in_thread(trace_root, TRACE_THREAD, true, &trace_root_id);
    let trace_entry = in_thread(
        said(22, SYSTEM_AGENT, "thinking about the cache sweep"),
        TRACE_THREAD,
        false,
        &trace_root_id,
    );
    let weekly = weekly_thread(30, 32, 34);
    let after = said(40, SYSTEM_ADA, "ordinary after the weekly thread");
    let owners = said(45, SYSTEM_OWNER, "Thanks, the cache work is what I wanted.");
    let mut messages = vec![
        before.clone(),
        ordinary_root.clone(),
        ordinary_reply.clone(),
        trace_root.clone(),
        trace_entry.clone(),
    ];
    messages.extend(weekly.clone());
    messages.push(after.clone());
    messages.push(owners.clone());
    let backend = backend_with(messages);
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[ORDINARY_THREAD, TRACE_THREAD, WEEKLY]).await;
    assert_held(&state, &weekly).await;
    assert_no_system_rows(&store).await;

    let flat = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50),
    )
    .await;
    assert_eq!(
        fetched_ids(&flat),
        vec![
            before.id.as_str(),
            ordinary_root.id.as_str(),
            ordinary_reply.id.as_str(),
            trace_root.id.as_str(),
            trace_entry.id.as_str(),
            after.id.as_str(),
            owners.id.as_str(),
        ],
        "Flat kept the conversation and the trace, and left the exchange out"
    );
    assert_eq!(flat.system_hidden, 3, "root, envelope and answer");
    assert_eq!(flat.noise_hidden, 0);
    // The trace really is one. A carried class this fixture wrote itself
    // wouldn't say that, so the stamp has to come from the fetch's own
    // classification of the title the copy holds.
    let stamped = flat
        .messages
        .iter()
        .find(|held| held.id == trace_root.id)
        .expect("the trace root stands");
    assert_eq!(
        stamped
            .thread
            .as_ref()
            .and_then(|thread| thread.class.as_ref())
            .map(|class| (class.agent.as_str(), class.day.as_str())),
        Some(("liaison", "2026-09-20")),
        "the trace wasn't classed, so its standing proves nothing: {stamped:?}"
    );

    let main = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Main, 50),
    )
    .await;
    assert_eq!(
        fetched_ids(&main),
        vec![
            before.id.as_str(),
            ordinary_root.id.as_str(),
            trace_root.id.as_str(),
            after.id.as_str(),
            owners.id.as_str(),
        ],
        "Main left the weekly root out and nothing else"
    );
    // One, not three: a Main walk holds roots, and coverage never claims
    // traffic the walk didn't reach.
    assert_eq!(main.system_hidden, 1);

    // Naming the thread isn't an exception, and neither is naming its
    // envelope by id. No request field can ask for system traffic, so
    // both asks arrive at the same gate and both leave.
    let thread = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::thread(WRITE_CHANNEL, WEEKLY, 50),
    )
    .await;
    assert!(
        thread.messages.is_empty(),
        "a thread scope read the exchange: {:?}",
        fetched_ids(&thread)
    );
    assert_eq!(thread.system_hidden, 3);

    let named_ids = vec![weekly[1].id.clone(), ordinary_reply.id.clone()];
    let named = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50)
            .bounded(None, Some(&named_ids)),
    )
    .await;
    assert_eq!(
        fetched_ids(&named),
        vec![ordinary_reply.id.as_str()],
        "a named envelope came back"
    );
    assert_eq!(
        named.system_hidden, 1,
        "only the named envelope counts, not the week around it"
    );
}

#[tokio::test]
async fn system_coverage_follows_the_period_and_the_since_bound() {
    // `#3467`. Copying `noise_hidden` would let Daily claim an exchange
    // from outside its day, so system coverage counts inside the request's
    // bounds while noise still counts the whole walk. Both kinds stand
    // before, inside and after the period here, which is the only shape
    // that tells the two rules apart.
    let weekly = weekly_thread(5, 12, 25);
    let mut messages = vec![
        said(0, SYSTEM_ADA, "ordinary before the period"),
        message(2, None, true),
        weekly[0].clone(),
        said(10, SYSTEM_ADA, "ordinary on the period's first boundary"),
        weekly[1].clone(),
        message(13, None, true),
        said(15, SYSTEM_AGENT, "ordinary work inside the period"),
        said(19, SYSTEM_ADA, "ordinary before the period ends"),
        said(
            20,
            SYSTEM_ADA,
            "ordinary on the boundary the period excludes",
        ),
        weekly[2].clone(),
        message(27, None, true),
        said(28, SYSTEM_ADA, "ordinary after the period"),
    ];
    // The placeholders come from `message`, whose author is the bot, and
    // they stand in the channel rather than in infrastructure: a
    // "Working…" inside the weekly thread takes no noise kind at all.
    messages.sort_by_key(|held| held.created_ms().unwrap_or(0));
    let inside = [
        messages[3].id.clone(),
        messages[6].id.clone(),
        messages[7].id.clone(),
    ];
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;

    let fetched = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50).in_period(
            CatchupPeriod {
                from_ms: base_ms() + 10_000,
                until_ms: base_ms() + 20_000,
            },
        ),
    )
    .await;
    assert_eq!(
        fetched_ids(&fetched),
        inside.iter().map(MessageId::as_str).collect::<Vec<_>>(),
        "the period holds its ordinary work alone"
    );
    assert_eq!(
        fetched.system_hidden, 1,
        "only the envelope fell inside the period"
    );
    assert_eq!(fetched.noise_hidden, 3, "noise still counts the whole walk");
    assert_eq!(
        fetched.period.expect("period facts").noise_hidden,
        1,
        "the period's own noise is the placeholder at 13"
    );

    // `since_ms` narrows the count the same way, boundary included: from
    // the envelope on, the answer is the only other system message.
    let since = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50)
            .bounded(Some(base_ms() + 12_000), None),
    )
    .await;
    assert_eq!(since.system_hidden, 2, "envelope and answer, not the root");
    assert!(
        !fetched_ids(&since).contains(&weekly[1].id.as_str())
            && !fetched_ids(&since).contains(&weekly[2].id.as_str()),
        "system traffic stood in a since window: {:?}",
        fetched_ids(&since)
    );
    assert!(
        fetched_ids(&since).contains(&messages[11].id.as_str()),
        "the ordinary traffic after the bound didn't stand either"
    );
}

#[tokio::test]
async fn the_newest_system_traffic_doesnt_eat_the_message_limit() {
    // `#3467`. The gate stands before the cap, so a week that just answered
    // can't spend the window the reader asked for. Everything system is
    // newest here and the limit is smaller than the week, which is the
    // shape a filter after the cap would answer with nothing at all.
    let ordinary: Vec<Message> = [0, 10, 20, 30]
        .into_iter()
        .map(|seq| said(seq, SYSTEM_ADA, &format!("ordinary work at {seq}")))
        .collect();
    let weekly = weekly_thread(40, 41, 42);
    let mut messages = ordinary.clone();
    messages.extend(weekly.clone());
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;

    let capped = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 2),
    )
    .await;
    assert_eq!(
        fetched_ids(&capped),
        vec![ordinary[2].id.as_str(), ordinary[3].id.as_str()],
        "older ordinary work still fills the window"
    );
    assert_eq!(
        capped.system_hidden, 3,
        "coverage counted before the cap, past what the limit left room for"
    );

    let whole = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 4),
    )
    .await;
    assert_eq!(
        fetched_ids(&whole),
        ordinary
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(whole.system_hidden, 3);
}

#[tokio::test]
async fn a_threadless_discord_root_and_its_replies_leave_until_the_owner_joins() {
    // `#3467`, in the shape `#3470` proved on the raw surfaces. Discord
    // gives a top-level message no thread record until a thread exists, and
    // the copy can still hold it that way beside replies naming both their
    // thread and their root. The shape is proven from the copy rather than
    // assumed, because a root that quietly gained a record in the fill
    // would make this the ordinary case above wearing another name.
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let before = said(0, SYSTEM_ADA, "ordinary before the weekly thread");
    let ordinary_root = said(10, SYSTEM_ADA, "ordinary root about the cache");
    let ordinary_root_id = ordinary_root.id.clone();
    let ordinary_root = in_thread(ordinary_root, ORDINARY_THREAD, true, &ordinary_root_id);
    let ordinary_reply = in_thread(
        said(12, SYSTEM_AGENT, "ordinary reply: the cache proof is done"),
        ORDINARY_THREAD,
        false,
        &ordinary_root_id,
    );
    let root = said(30, SYSTEM_BOT, &title);
    let root_id = root.id.clone();
    let envelope = in_thread(
        said(
            32,
            SYSTEM_BOT,
            "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let answer = in_thread(
        said(
            34,
            SYSTEM_AGENT,
            "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let after = said(40, SYSTEM_ADA, "ordinary after the weekly thread");
    let messages = vec![
        before.clone(),
        ordinary_root.clone(),
        ordinary_reply.clone(),
        root.clone(),
        envelope.clone(),
        answer.clone(),
        after.clone(),
    ];
    let backend = backend_with(messages);
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[ORDINARY_THREAD, WEEKLY]).await;
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let held_root = state
        .message_cache
        .held_message(&channel, &root.id)
        .await
        .expect("the copy holds the root");
    assert!(
        held_root.thread.is_none(),
        "the fixture's root gained a thread: {held_root:?}"
    );
    assert_eq!(held_root.content, title);
    let held_answer = state
        .message_cache
        .held_message(&channel, &answer.id)
        .await
        .expect("the copy holds the answer");
    assert_eq!(
        held_answer.thread.as_ref().map(|thread| (
            thread.id.as_str(),
            thread.root_message_id.clone(),
            thread.is_root
        )),
        Some((WEEKLY, Some(root.id.clone()), false)),
        "{held_answer:?}"
    );
    assert_no_system_rows(&store).await;

    // Flat composes the replies of threads rooted in its Main walk, and a
    // threadless root roots nothing there, so the channel walk meets the
    // root alone. The thread scope is where the replies have to leave.
    for view in [TimelineView::Flat, TimelineView::Main] {
        let fetched = system_fetch(
            &state,
            &backend,
            CatchupWindowRequest::channel(WRITE_CHANNEL, view, 50),
        )
        .await;
        assert!(
            !fetched_ids(&fetched).contains(&root.id.as_str()),
            "{view:?} kept the threadless root: {:?}",
            fetched_ids(&fetched)
        );
        assert!(
            fetched_ids(&fetched).contains(&before.id.as_str())
                && fetched_ids(&fetched).contains(&ordinary_root.id.as_str())
                && fetched_ids(&fetched).contains(&after.id.as_str()),
            "{view:?} lost ordinary work too: {:?}",
            fetched_ids(&fetched)
        );
        assert_eq!(fetched.system_hidden, 1, "{view:?}");
    }
    let thread = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::thread(WRITE_CHANNEL, WEEKLY, 50),
    )
    .await;
    assert!(
        thread.messages.is_empty(),
        "the replies read as ordinary work: {:?}",
        fetched_ids(&thread)
    );
    assert_eq!(thread.system_hidden, 2, "envelope and answer");

    // The owner joins it. A thread with no system row couldn't surface at
    // all before the join, so this half is the one that says the row the
    // fetch derived is a real thread rather than a label on a root.
    let thanks = in_thread(
        said(50, SYSTEM_OWNER, "Thanks, that definition works for me."),
        WEEKLY,
        false,
        &root_id,
    );
    backend
        .messages
        .lock()
        .expect("messages")
        .push(thanks.clone());
    fill(&state, TimelineView::Thread, Some(WEEKLY)).await;
    assert_held(&state, std::slice::from_ref(&thanks)).await;

    let thread = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::thread(WRITE_CHANNEL, WEEKLY, 50),
    )
    .await;
    assert_eq!(
        fetched_ids(&thread),
        vec![envelope.id.as_str(), answer.id.as_str(), thanks.id.as_str()],
        "the joined thread stands whole in its own scope"
    );
    assert_eq!(thread.system_hidden, 0);
    let flat = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50),
    )
    .await;
    assert!(
        fetched_ids(&flat).contains(&root.id.as_str()),
        "the root stayed hidden beside its surfaced thread: {:?}",
        fetched_ids(&flat)
    );
    assert_eq!(flat.system_hidden, 0);
}

/// One explicit whole-thread fill, the Summarize press that may read past
/// the copy.
async fn filled_thread(state: &vibe_talk::state::AppState, thread: &str) -> CatchupFetch {
    vibe_talk::ops::catchup_fetch(
        state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, thread, 50).with_fill(CatchupFill::All),
    )
    .await
    .expect("filled fetch")
}

/// Wait for the cache writer, as [`fill`] does after its reads.
fn quiesce(state: &vibe_talk::state::AppState) {
    let cache = state.message_cache.cache().expect("installed");
    assert!(cache.quiesce_blocking(std::time::Duration::from_secs(20)));
}

#[tokio::test]
async fn a_cold_thread_fill_classes_the_page_it_had_to_fetch() {
    // `#3467`. Nothing is filled first, so the provider page is the only
    // evidence there is: the copy holds no candidate, the store no row, and
    // a gate that asked only what the cache knew would read the whole
    // exchange as conversation. An ordinary thread filled the same way
    // beside it proves the fill itself still works.
    let weekly = weekly_thread(30, 32, 34);
    let ordinary_root = said(10, SYSTEM_ADA, "ordinary root about the cache");
    let ordinary_root_id = ordinary_root.id.clone();
    let ordinary = vec![
        in_thread(ordinary_root, ORDINARY_THREAD, true, &ordinary_root_id),
        in_thread(
            said(12, SYSTEM_AGENT, "ordinary reply: the cache proof is done"),
            ORDINARY_THREAD,
            false,
            &ordinary_root_id,
        ),
    ];
    let mut messages = ordinary.clone();
    messages.extend(weekly.clone());
    let backend = backend_with(messages);
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    assert_no_system_rows(&store).await;
    assert_eq!(backend.reads(), 0, "the copy wasn't cold");

    let fetched = filled_thread(&state, WEEKLY).await;
    assert!(backend.reads() > 0, "the fill never asked the provider");
    assert!(
        fetched.messages.is_empty(),
        "a cold fill read the exchange: {:?}",
        fetched_ids(&fetched)
    );
    assert_eq!(fetched.system_hidden, 3);
    // The page really landed, so the empty window is the gate's doing.
    quiesce(&state);
    assert_held(&state, &weekly).await;

    let ordinary_fetched = filled_thread(&state, ORDINARY_THREAD).await;
    assert_eq!(
        fetched_ids(&ordinary_fetched),
        ordinary
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "a cold ordinary thread still fills whole"
    );
    assert_eq!(ordinary_fetched.system_hidden, 0);
}

#[tokio::test]
async fn a_cold_forum_fill_classes_the_name_only_its_summary_holds() {
    // `#3467`. A forum thread's name stands on the thread object, and its
    // first message says something else entirely, so the fill page's
    // summary is the one place the weekly title exists. Dropping summaries
    // from the fill was how such a thread could arrive whole and still read
    // as conversation. The ordinary forum thread beside it carries a held
    // name of its own, because a gate that hid every named thread would
    // pass the first half alone.
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let root = said(30, SYSTEM_BOT, "Definitions the daily summary needs.");
    let root_id = root.id.clone();
    let weekly = vec![
        in_thread(root, WEEKLY, true, &root_id),
        in_thread(
            said(
                32,
                SYSTEM_BOT,
                "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
        in_thread(
            said(
                34,
                SYSTEM_AGENT,
                "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
    ];
    assert_ne!(weekly[0].content, title, "the root mustn't class itself");
    let ordinary_root = said(10, SYSTEM_ADA, "What shipped this week, and what didn't.");
    let ordinary_root_id = ordinary_root.id.clone();
    let ordinary = vec![
        in_thread(ordinary_root, ORDINARY_THREAD, true, &ordinary_root_id),
        in_thread(
            said(12, SYSTEM_AGENT, "ordinary reply: the cache proof shipped"),
            ORDINARY_THREAD,
            false,
            &ordinary_root_id,
        ),
    ];
    let mut messages = ordinary.clone();
    messages.extend(weekly.clone());
    let backend = backend_with(messages);
    backend.name_thread(WEEKLY, &title);
    backend.name_thread(ORDINARY_THREAD, "Release notes");
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    assert_no_system_rows(&store).await;
    assert_eq!(backend.reads(), 0, "the copy wasn't cold");

    let fetched = filled_thread(&state, WEEKLY).await;
    assert!(backend.reads() > 0, "the fill never asked the provider");
    assert!(
        fetched.messages.is_empty(),
        "the held name didn't reach classification: {:?}",
        fetched_ids(&fetched)
    );
    assert_eq!(fetched.system_hidden, 3);
    quiesce(&state);
    assert_held(&state, &weekly).await;

    let ordinary_fetched = filled_thread(&state, ORDINARY_THREAD).await;
    assert_eq!(
        fetched_ids(&ordinary_fetched),
        ordinary
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "a named ordinary forum thread stands"
    );
    assert_eq!(ordinary_fetched.system_hidden, 0);
}

#[tokio::test]
async fn the_posters_own_record_classes_a_thread_renamed_past_recognition() {
    // `#3467`. Somebody renamed the root by hand, so no title evidence
    // stands anywhere in the copy and the store's record is the whole
    // proof. That record is the legitimate producer shape — the poster
    // writes it when it opens the thread — rather than a classification
    // this fixture assembled for the fetch to find.
    let root = said(30, SYSTEM_BOT, "Weekly definitions, renamed by hand");
    let root_id = root.id.clone();
    let weekly = vec![
        in_thread(root, WEEKLY, true, &root_id),
        in_thread(
            said(
                32,
                SYSTEM_BOT,
                "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
        in_thread(
            said(
                34,
                SYSTEM_AGENT,
                "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
    ];
    let before = said(0, SYSTEM_ADA, "ordinary before the weekly thread");
    let after = said(40, SYSTEM_ADA, "ordinary after the weekly thread");
    let mut messages = vec![before.clone()];
    messages.extend(weekly.clone());
    messages.push(after.clone());
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;
    // Nothing in the copy classes it on its own, which the window says
    // plainly before any record stands.
    let unrecorded = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50),
    )
    .await;
    assert_eq!(unrecorded.system_hidden, 0);
    assert!(
        fetched_ids(&unrecorded).contains(&weekly[1].id.as_str()),
        "the renamed thread wasn't ordinary to begin with"
    );

    store
        .record_system_thread(
            &ChannelId(WRITE_CHANNEL.to_owned()),
            &vibe_talk::store::SystemThreadRecord {
                thread_id: WEEKLY.to_owned(),
                system: vibe_talk::system_threads::SystemThread {
                    kind: vibe_talk::system_threads::GLOSSARY_DEFINITIONS.to_owned(),
                    source: vibe_talk::system_threads::SOURCE_OWN_RECORD.to_owned(),
                },
                week: Some("2026-09-20".to_owned()),
                root_message_id: Some(root_id),
            },
        )
        .await
        .expect("the poster records its thread");

    let flat = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50),
    )
    .await;
    assert_eq!(
        fetched_ids(&flat),
        vec![before.id.as_str(), after.id.as_str()],
        "the own record didn't reach the fetch"
    );
    assert_eq!(flat.system_hidden, 3);
    let thread = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::thread(WRITE_CHANNEL, WEEKLY, 50),
    )
    .await;
    assert!(thread.messages.is_empty(), "{:?}", fetched_ids(&thread));
    assert_eq!(thread.system_hidden, 3);
}

#[tokio::test]
async fn a_cited_envelope_outside_the_window_doesnt_resolve_and_preview_counts_it() {
    // `#3467`. The fetch's gate cleans the window, but a model can still
    // name an id the window never carried — from a summary an Update keeps
    // as background, say — and the cache lookup behind an outside citation
    // passes no thread and asks no class of its own. An ordinary message
    // outside the window resolves in the same answer, so this can't pass
    // by the lookup simply being broken.
    let text = system_config() + "\n[summaries]\ncatchup_window_messages = 2\n";
    let older = said(0, SYSTEM_ADA, "ordinary work outside the window");
    let weekly = weekly_thread(10, 12, 14);
    let newest = vec![
        said(20, SYSTEM_AGENT, "the cache proof landed"),
        said(30, SYSTEM_AGENT, "search now finds bookmarked passages"),
    ];
    let mut messages = vec![older.clone()];
    messages.extend(weekly.clone());
    messages.extend(newest.clone());
    let backend = backend_with(messages.clone());
    let (state, store, summarizer, _dir) = cached_state(&text, backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    // The cache really can resolve the envelope by id, which is exactly
    // why the packet needs the fetch's classification rather than luck.
    assert!(
        state
            .message_cache
            .held_messages(
                &ChannelId(WRITE_CHANNEL.to_owned()),
                None,
                &[weekly[1].id.as_str().to_owned()],
            )
            .await
            .contains_key(weekly[1].id.as_str()),
        "the envelope wasn't resolvable to begin with"
    );
    summarizer.answer_with(&format!(
        "- newest [m:{}]\n- older ordinary [m:{}]\n- the definition request [m:{}]",
        newest[1].id, older.id, weekly[1].id
    ));
    let app = vibe_talk::http::router(state);
    let path = format!("/api/v1/channels/{WRITE_CHANNEL}/catchup");
    let reads = backend.reads();

    let (status, preview) = get(&app, &format!("{path}/preview?view=flat"), WRITE_TOKEN).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["window"]["count"], json!(2), "{preview}");
    assert_eq!(
        preview["window"]["system_hidden"],
        json!(3),
        "the preview doesn't name what it left out: {preview}"
    );
    assert!(
        summarizer.prompt_calls().is_empty(),
        "the preview asked the model"
    );

    let (status, body) = post(&app, &path, Some(WRITE_TOKEN), &json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(backend.reads(), reads, "resolving cites read upstream");
    assert_eq!(body["window"]["count"], json!(2), "{body}");
    assert_eq!(body["window"]["system_hidden"], json!(3), "{body}");
    assert_eq!(
        body["cited_ids"],
        json!([newest[1].id.as_str(), older.id.as_str()]),
        "the envelope reached the citations: {body}"
    );
    let shaped = body["text"].as_str().unwrap_or_default();
    assert!(
        shaped.contains("↗"),
        "the ordinary outside cite lost its mark: {shaped}"
    );
    assert!(!shaped.contains("[m:"), "a raw citation survived: {shaped}");
    assert!(
        !body.to_string().contains(weekly[1].id.as_str()),
        "the envelope's id stands somewhere in the packet: {body}"
    );
    // The model never saw the exchange either. Its citation came from this
    // fixture's script, which is the only way one can arrive now.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 1);
    let prompt = &calls[0].1;
    for marker in [
        "ENVELOPE-MARKER",
        "ANSWER-MARKER",
        "glossary definitions, week of",
    ] {
        assert!(!prompt.contains(marker), "{marker} reached the prompt");
    }
    assert!(prompt.contains("the cache proof landed"), "{prompt}");
}

#[tokio::test]
async fn a_discuss_read_of_only_system_traffic_says_so_without_a_model_call() {
    // `#3467`. "The cache holds nothing" would be a lie here, and it's the
    // lie that sends somebody to debug ingest. The coverage count names
    // the exchange instead.
    let weekly = weekly_thread(10, 12, 14);
    let backend = backend_with(weekly.clone());
    let (state, store, summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &weekly).await;
    assert_no_system_rows(&store).await;
    let mut state = state;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    let app = vibe_talk::http::router(state);

    let (status, body) = post(
        &app,
        &format!("/api/v1/channels/{WRITE_CHANNEL}/catchup"),
        Some(WRITE_TOKEN),
        &json!({ "thread_id": WEEKLY }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        summarizer.prompt_calls().is_empty(),
        "an empty window spent a model call"
    );
    assert_eq!(body["window"]["count"], json!(0), "{body}");
    assert_eq!(body["window"]["system_hidden"], json!(3), "{body}");
    let text = body["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("system traffic"),
        "the answer doesn't say what stood there: {text}"
    );
    assert!(
        !text.contains("holds nothing"),
        "the answer blames an empty cache: {text}"
    );
}

// --- `#3467` cold review: the gate stands before the walk's cap too ------
//
// The author's cap fixture fit in one walk page, which is exactly why it
// couldn't see the walk spending the window on raw rows. These corpora
// all pass `MAX_PAGE`, and each one pins a different way the first page
// used to decide the answer: one weekly thread at the boundary, fifty
// weekly roots crowding out a root whose reply is newest, placeholders
// doing the same work without any classification at all, and a bound
// that stops the walk with ordinary work still standing below it.

#[tokio::test]
async fn a_walk_steps_back_until_the_clean_window_reaches_its_limit() {
    // 120 ordinary messages with the weekly thread newest, so Main's
    // first page holds 98 of them and the root. A limit of 99 used to
    // answer the same 98 as a limit of 98, and the period form dropped
    // 22 messages the copy held while saying it wasn't truncated.
    // Five placeholders stand oldest, which is what says how far each
    // walk actually read: `noise_hidden` counts the whole walk, so a
    // small read that walked everything would name them.
    let placeholders: Vec<Message> = (0..5).map(|seq| message(seq, None, true)).collect();
    let ordinary: Vec<Message> = (0..120)
        .map(|i| said(10 + i, SYSTEM_ADA, &format!("ordinary {i}")))
        .collect();
    let weekly = weekly_thread(200, 201, 202);
    let mut messages = placeholders.clone();
    messages.extend(ordinary.clone());
    messages.extend(weekly.clone());
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;

    let ids = |range: std::ops::Range<usize>| -> Vec<&str> {
        ordinary[range]
            .iter()
            .map(|held| held.id.as_str())
            .collect()
    };
    // Exactly what the first page cleans to, and no step back is owed.
    let exact = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 98),
    )
    .await;
    assert_eq!(fetched_ids(&exact), ids(22..120));
    assert_eq!(exact.system_hidden, 3);
    assert_eq!(
        exact.noise_hidden, 0,
        "a window its first page filled still walked to the oldest rows"
    );
    assert!(!exact.truncated(), "{:?}", exact.truncation);

    for (view, hidden) in [(TimelineView::Flat, 3), (TimelineView::Main, 1)] {
        let filled = system_fetch(
            &state,
            &backend,
            CatchupWindowRequest::channel(WRITE_CHANNEL, view, 99),
        )
        .await;
        assert_eq!(
            fetched_ids(&filled),
            ids(21..120),
            "{view:?} stopped at its first page's raw rows"
        );
        assert_eq!(filled.system_hidden, hidden, "{view:?}");
        assert_eq!(filled.noise_hidden, 5, "{view:?} didn't step back");
        assert!(!filled.truncated(), "{view:?}: {:?}", filled.truncation);
    }

    // Daily's form. The limit really did stop short of the period's
    // start now that the window filled, so the reason the period rule
    // couldn't reach before stands.
    let period = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 99).in_period(
            CatchupPeriod {
                from_ms: base_ms(),
                until_ms: base_ms() + 300_000,
            },
        ),
    )
    .await;
    assert_eq!(fetched_ids(&period), ids(21..120));
    assert_eq!(
        period.truncation.reasons(),
        [CatchupTruncationReason::PeriodMessageLimit]
    );

    // A small read pays for one page. Walking 2,000 rows under it would
    // be correct and far too dear, and the placeholders say it didn't.
    let small = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 2),
    )
    .await;
    assert_eq!(fetched_ids(&small), ids(118..120));
    assert_eq!(small.noise_hidden, 0);
    assert_eq!(small.system_hidden, 3);
}

#[tokio::test]
async fn fifty_weekly_roots_cant_crowd_an_ordinary_root_or_its_newest_reply_out() {
    // The crowding without leaning on the exact page size, plus Flat's
    // second version of the loss. An ordinary root stands oldest and
    // its reply newest; fifty weekly roots between them push that root
    // out of Main's first page, so the old walk never opened its thread
    // and limits of 50, 80 and 99 all answered the same 49 messages.
    let root = said(0, SYSTEM_ADA, "ordinary root about the cache");
    let root_id = root.id.clone();
    let root = in_thread(root, ORDINARY_THREAD, true, &root_id);
    let plain: Vec<Message> = (0..79)
        .map(|i| said(1 + i, SYSTEM_ADA, &format!("ordinary {}", i + 1)))
        .collect();
    let mut messages = vec![root.clone()];
    messages.extend(plain.clone());
    for i in 0..50i64 {
        let title = vibe_talk::system_threads::glossary_definition_title(&format!(
            "2025-{:02}-{:02}",
            1 + i / 28,
            1 + i % 28
        ));
        let weekly = said(100 + i, SYSTEM_BOT, &title);
        let weekly_id = weekly.id.clone();
        messages.push(in_thread(weekly, &format!("weekly-{i}"), true, &weekly_id));
    }
    let reply = in_thread(
        said(500, SYSTEM_AGENT, "ordinary reply, newest of everything"),
        ORDINARY_THREAD,
        false,
        &root_id,
    );
    messages.push(reply.clone());
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    fill_system(&state, &[ORDINARY_THREAD]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;

    let capped = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 50),
    )
    .await;
    let mut want: Vec<&str> = plain[30..].iter().map(|held| held.id.as_str()).collect();
    want.push(reply.id.as_str());
    assert_eq!(
        fetched_ids(&capped),
        want,
        "fifty weekly roots spent the window, or the reply never arrived"
    );
    assert_eq!(capped.system_hidden, 50);

    let whole = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 99),
    )
    .await;
    let mut want = vec![root.id.as_str()];
    want.extend(plain.iter().map(|held| held.id.as_str()));
    want.push(reply.id.as_str());
    assert_eq!(fetched_ids(&whole), want, "the copy held 81 clean");
    assert_eq!(whole.system_hidden, 50);

    // Main has no reply to rescue, so this is the page arithmetic alone.
    // At 99 the walk goes looking for clean work the copy doesn't hold,
    // and the file can't prove what stands below its oldest row: an
    // unproven walk, not a bound and not a whole window.
    for (limit, count, reasons) in [
        (50, 50, &[][..]),
        (80, 80, &[][..]),
        (99, 80, &[CatchupTruncationReason::CacheWalkUnproven][..]),
    ] {
        let main = system_fetch(
            &state,
            &backend,
            CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Main, limit),
        )
        .await;
        assert_eq!(main.messages.len(), count, "Main at {limit}");
        assert_eq!(main.system_hidden, 50, "Main at {limit}");
        assert_eq!(main.truncation.reasons(), reasons, "Main at {limit}");
    }
}

#[tokio::test]
async fn placeholders_spend_no_more_of_the_window_than_infrastructure_does() {
    // The clean count has to know both kinds. No classification is in
    // play here at all, so a walk that only discounted system traffic
    // would stop at the first page's 89 ordinary messages and call a
    // limit of 99 answered.
    let ordinary: Vec<Message> = (0..120)
        .map(|i| said(i, SYSTEM_ADA, &format!("ordinary {i}")))
        .collect();
    let mut messages = ordinary.clone();
    messages.extend((200..210).map(|seq| message(seq, None, true)));
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Main, None).await;
    assert_held(&state, &messages).await;

    let filled = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 99),
    )
    .await;
    assert_eq!(
        fetched_ids(&filled),
        ordinary[21..]
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(filled.noise_hidden, 10);
    assert!(!filled.truncated(), "{:?}", filled.truncation);
}

#[tokio::test]
async fn a_bound_that_stops_the_walk_says_so_instead_of_calling_the_window_whole() {
    // Ordinary work stands below more placeholders than the walk may
    // read. The bound is a real one and the walk keeps it, but the
    // answer has to name it: the period rule only fires where the
    // cleaned fetch filled its limit, and an empty period earns no
    // reason there at all, so without its own reason this read as a
    // quiet channel nobody had finished reading.
    let ordinary: Vec<Message> = (0..10)
        .map(|i| said(i, SYSTEM_ADA, &format!("ordinary {i}")))
        .collect();
    let mut messages = ordinary.clone();
    messages.extend((20..2220).map(|seq| message(seq, None, true)));
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill(&state, TimelineView::Main, None).await;
    assert_held(&state, &ordinary).await;

    let fetched = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 10),
    )
    .await;
    assert!(
        fetched.messages.is_empty(),
        "the bound didn't hold: {:?}",
        fetched_ids(&fetched)
    );
    assert_eq!(
        fetched.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkBound]
    );
    assert!(
        (2_000..2_200).contains(&fetched.noise_hidden),
        "the walk read {} placeholders",
        fetched.noise_hidden
    );

    let period = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::channel(WRITE_CHANNEL, TimelineView::Flat, 10).in_period(
            CatchupPeriod {
                from_ms: base_ms(),
                until_ms: base_ms() + 3_000_000,
            },
        ),
    )
    .await;
    assert!(period.messages.is_empty());
    assert_eq!(
        period.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkBound],
        "an empty period the bound emptied read as quiet"
    );
}

/// One ordinary thread of `total` rows, with the rows in `placeholders`
/// standing as placeholders. The root is ordinary in every corpus below,
/// so a window that doesn't hold it really did stop short of the start.
fn thread_at_the_ceiling(placeholders: std::ops::Range<i64>, total: i64) -> Vec<Message> {
    let root = said(0, SYSTEM_ADA, "ordinary root about the cache");
    let root_id = root.id.clone();
    let mut messages = vec![in_thread(root, ORDINARY_THREAD, true, &root_id)];
    messages.extend((1..total).map(|seq| {
        let held = if placeholders.contains(&seq) {
            message(seq, None, true)
        } else {
            said(seq, SYSTEM_ADA, &format!("reply {seq}"))
        };
        in_thread(held, ORDINARY_THREAD, false, &root_id)
    }));
    messages
}

#[tokio::test]
async fn a_thread_ceiling_that_cuts_a_whole_thread_names_the_bound() {
    // `#3467` delta review. A channel that reaches its target wasn't cut,
    // because the target is the limit somebody asked for. A thread scope
    // ignores the caller's limit precisely because it was asked for whole,
    // so its 2,000-message ceiling is a bound rather than a target it
    // filled: the walk used to break on the clean count before it looked
    // at its own end, and the final cap split the excess off without a
    // word.
    //
    // Past the ceiling, the cap itself holds the excess and can say so.
    // Exactly on it — 21 pages of 99 make 2,079 raw rows, here 2,000
    // clean beside 79 placeholders, with 21 ordinary rows still standing
    // below — the cap sees no excess at all, so the loop has to name the
    // bound from the walk having more below it, since nothing there read
    // those rows and nothing knows they're only placeholders. A thread
    // exhausted at exactly 2,000 is the control beside these, in its own
    // fixture below, because exhaustion has to be proven rather than
    // merely held.
    for (name, messages, want_from, noise) in [
        (
            "past the ceiling",
            thread_at_the_ceiling(0..0, 2_201),
            201,
            0,
        ),
        (
            "exactly 2,000 with more below",
            thread_at_the_ceiling(21..100, 2_100),
            100,
            79,
        ),
    ] {
        let backend = backend_with(messages.clone());
        let (state, _store, _summarizer, _dir) =
            cached_state(&testing::config_toml(), backend.clone()).await;
        fill_system(&state, &[ORDINARY_THREAD]).await;
        assert_held(&state, &messages[..1]).await;

        // A `Step` answers the same window and starts no provider fill:
        // the ceiling is the walk's own limit on local work, and a fill
        // past it would make it a suggestion.
        for fill in [CatchupFill::CacheOnly, CatchupFill::Step] {
            let fetched = system_fetch(
                &state,
                &backend,
                CatchupWindowRequest::thread(WRITE_CHANNEL, ORDINARY_THREAD, 50).with_fill(fill),
            )
            .await;
            assert_eq!(
                fetched_ids(&fetched),
                messages[want_from..]
                    .iter()
                    .map(|held| held.id.as_str())
                    .collect::<Vec<_>>(),
                "{name} ({fill:?}): the window itself moved"
            );
            assert_eq!(fetched.noise_hidden, noise, "{name} ({fill:?})");
            assert_eq!(
                fetched.truncation.reasons(),
                [CatchupTruncationReason::CacheWalkBound],
                "{name} ({fill:?}): the ceiling's own answer"
            );
            assert!(fetched.truncated(), "{name} ({fill:?})");
            assert!(
                !fetched.fetch_pending && !fetched.fetch_blocked,
                "{name} ({fill:?}): a fill started past the ceiling"
            );
        }
    }
}

#[tokio::test]
async fn a_thread_ceiling_doesnt_claim_a_thread_exhausted_at_exactly_two_thousand() {
    // The control for the boundary above (`#3467` delta review): a thread
    // the copy exhausted at exactly 2,000 really is whole, and a bound
    // there would be an overclaim nobody needed.
    //
    // Exhaustion has to be proven, which is why this doesn't reuse the
    // paged fill above. Ordinary `before` pages land as rows only —
    // nothing joins them to the page above — so a copy holding all 2,000
    // rows still can't prove that nothing stands below the oldest, and an
    // unproven step says there is more rather than claiming a row is
    // absent. The preview's own steps are the real path that proves it,
    // since each page is offered chained to the one above it, as the
    // full-history walk offers its own. Stepping to the root therefore
    // leaves a walk that ends exhausted at the ceiling, not one that
    // merely ran out of rows to read.
    let messages = thread_at_the_ceiling(0..0, 2_000);
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill_newest_page(&state, TimelineView::Thread, Some(ORDINARY_THREAD)).await;

    let mut ended = state.live.subscribe_older();
    let mut pages = 0;
    loop {
        let stepped = vibe_talk::ops::catchup_fetch(
            &state,
            Scope::Write,
            CatchupWindowRequest::thread(WRITE_CHANNEL, ORDINARY_THREAD, 50)
                .with_fill(CatchupFill::Step),
        )
        .await
        .expect("step fetch");
        assert!(!stepped.fetch_blocked, "a preview page was refused");
        if !stepped.fetch_pending {
            break;
        }
        assert!(
            stepped.truncated(),
            "a preview still filling claimed the whole thread"
        );
        assert!(older_ended(&mut ended).await.ok, "a preview page failed");
        pages += 1;
        assert!(pages <= 25, "the preview never reached the root");
    }
    // The newest 99, nineteen more pages of 99, and the root's own 20.
    assert_eq!(pages, 20, "the preview didn't step to the start");
    assert_held(&state, &messages[..1]).await;

    for fill in [CatchupFill::CacheOnly, CatchupFill::Step] {
        let fetched = system_fetch(
            &state,
            &backend,
            CatchupWindowRequest::thread(WRITE_CHANNEL, ORDINARY_THREAD, 50).with_fill(fill),
        )
        .await;
        assert_eq!(
            fetched_ids(&fetched),
            messages
                .iter()
                .map(|held| held.id.as_str())
                .collect::<Vec<_>>(),
            "({fill:?}): the whole thread, root included"
        );
        assert_eq!(
            fetched.truncation.reasons(),
            &[] as &[CatchupTruncationReason],
            "({fill:?}): nothing cut a thread exhausted at the ceiling"
        );
        assert!(!fetched.truncated(), "({fill:?})");
        assert!(
            !fetched.fetch_pending && !fetched.fetch_blocked,
            "({fill:?})"
        );
    }
}

#[tokio::test]
async fn a_thread_ceiling_names_the_bound_after_an_all_fill_cleared_the_rest() {
    // The reason the cap is the place that closes this, rather than the
    // loop alone (`#3467` delta review). An explicit `All` fill that
    // reaches the start rightly clears every reason the walk and the fill
    // had — and then the cap cuts the thread it just filled whole. Naming
    // the bound only in the cache walk would leave this one silent.
    let messages = thread_at_the_ceiling(0..0, 2_101);
    let backend = backend_with(messages.clone());
    let (state, _store, _summarizer, _dir) =
        cached_state(&testing::config_toml(), backend.clone()).await;
    fill_newest_page(&state, TimelineView::Thread, Some(ORDINARY_THREAD)).await;

    let held_only = system_fetch(
        &state,
        &backend,
        CatchupWindowRequest::thread(WRITE_CHANNEL, ORDINARY_THREAD, 50),
    )
    .await;
    assert_eq!(held_only.messages.len(), 99, "the held walk's first page");
    assert_eq!(
        held_only.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkUnproven],
        "the copy can't prove what stands below its newest page"
    );

    let reads = backend.reads();
    let filled = vibe_talk::ops::catchup_fetch(
        &state,
        Scope::Write,
        CatchupWindowRequest::thread(WRITE_CHANNEL, ORDINARY_THREAD, 50)
            .with_fill(CatchupFill::All),
    )
    .await
    .expect("filled fetch");
    assert!(backend.reads() > reads, "the fill read nothing upstream");
    assert_eq!(
        fetched_ids(&filled),
        messages[101..]
            .iter()
            .map(|held| held.id.as_str())
            .collect::<Vec<_>>(),
        "2,000 of the 2,101 the fill brought, the root among the cut"
    );
    // The bound alone, which is what says the fill really did reach the
    // start before the cap cut it: an incomplete fill would still carry
    // its own reason beside this one.
    assert_eq!(
        filled.truncation.reasons(),
        [CatchupTruncationReason::CacheWalkBound]
    );
    assert!(filled.truncated());
    assert!(!filled.fetch_pending && !filled.fetch_blocked);
}

// --- `#3468`: an invented `include_system` doesn't reopen Discuss ------------

/// One fetched document, whatever key the reader asks it for.
struct DiscussDocSource;

#[async_trait::async_trait]
impl vibe_talk::documents::Fetcher for DiscussDocSource {
    async fn fetch(
        &self,
        _entry: &vibe_talk::documents::Entry,
    ) -> Result<vibe_talk::documents::FetchedRaw, vibe_talk::documents::FetchError> {
        Ok(vibe_talk::documents::FetchedRaw {
            content: "# Moonbase Report\n\nthe sweep measured the cache twice\n".to_owned(),
            version: Some("v1".to_owned()),
            moved_to: None,
        })
    }

    async fn current_version(
        &self,
        _entry: &vibe_talk::documents::Entry,
    ) -> Result<Option<String>, vibe_talk::documents::FetchError> {
        Ok(Some("v1".to_owned()))
    }
}

#[tokio::test]
async fn discuss_strips_an_invented_include_system_from_every_follow_up_tool() {
    // `#3468`. The schemas don't offer the flag — `discuss.rs` pins that —
    // but a model can invent a field nobody offered, and `search` shares
    // its runner with the MCP tool that now honours one. Every name gets
    // the invented argument here, not just search, because stripping by
    // name at the door is what keeps a later runner that starts reading
    // the flag from reopening it. The two explicit asks stay explicit
    // underneath: a message named by id comes back marked system, and a
    // document named by key comes back even though only the definition
    // answer linked it.
    let ordinary = said(0, SYSTEM_ADA, "the moonbase deploy finished");
    let trace_root = said(
        10,
        SYSTEM_AGENT,
        "liaison main session trace, 2026-09-20 ET",
    );
    let trace_root_id = trace_root.id.clone();
    let trace_root = in_thread(trace_root, TRACE_THREAD, true, &trace_root_id);
    let trace_entry = in_thread(
        said(12, SYSTEM_AGENT, "thinking about the build"),
        TRACE_THREAD,
        false,
        &trace_root_id,
    );
    let mut weekly = weekly_thread(30, 32, 34);
    let doc_url = "https://github.com/octo/widgets/blob/main/docs/moonbase.md";
    let doc_key = "github:octo/widgets@main:docs/moonbase.md";
    weekly[2].content = format!("{} {doc_url}", weekly[2].content);
    let after = said(40, SYSTEM_ADA, "ordinary work after the weekly thread");
    let mut messages = vec![
        ordinary.clone(),
        trace_root.clone(),
        trace_entry.clone(),
        message(20, None, true),
    ];
    messages.extend(weekly.clone());
    messages.push(after.clone());
    let backend = backend_with(messages.clone());
    let (state, store, _summarizer, _dir) = cached_state(&system_config(), backend.clone()).await;
    // A legacy mark, written before anything classed the thread. It must
    // not give the envelope a read state when the explicit ask returns it.
    store
        .dismiss(
            &ChannelId(WRITE_CHANNEL.to_owned()),
            std::slice::from_ref(&weekly[1].id),
        )
        .await
        .expect("legacy dismissal");
    fill_system(&state, &[TRACE_THREAD, WEEKLY]).await;
    assert_held(&state, &messages).await;
    assert_no_system_rows(&store).await;
    let mut state = state;
    let index = Arc::new(vibe_talk::documents::Index::new(Vec::new()));
    index.apply_message(
        WRITE_CHANNEL,
        weekly[2].id.as_str(),
        weekly[2].created_ms(),
        "coding agent",
        Some(WEEKLY),
        &weekly[2].content,
    );
    let service = Arc::new(vibe_talk::documents::Service::new(
        index,
        Arc::new(DiscussDocSource),
        100,
        1 << 20,
    ));
    service.fetch_one(doc_key).await.expect("reader fetched it");
    state.documents = service;

    let reads = backend.reads();
    let mut answers: Vec<(&str, String)> = Vec::new();
    for (name, arguments) in [
        (
            "find_message",
            json!({ "channel_id": WRITE_CHANNEL, "query": "moonbase nightly cache sweep", "include_system": true }),
        ),
        (
            "read_page",
            json!({ "channel_id": WRITE_CHANNEL, "include_system": true }),
        ),
        (
            "read_message",
            json!({ "channel_id": WRITE_CHANNEL, "message_id": weekly[1].id.as_str(), "include_system": true }),
        ),
        (
            "digest_channel",
            json!({ "channel_id": WRITE_CHANNEL, "include_system": true }),
        ),
        (
            "fetch_document",
            json!({ "document_key": doc_key, "include_system": true }),
        ),
        (
            "search",
            json!({ "channel_id": WRITE_CHANNEL, "query": "moonbase", "limit": 1, "include_system": true }),
        ),
    ] {
        let text = vibe_talk::mcp::protocol::execute_discuss_tool(&state, name, &arguments)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        answers.push((name, text));
    }
    assert_eq!(backend.reads(), reads, "a Discuss tool read upstream");
    let mut exercised: Vec<&str> = answers.iter().map(|(name, _)| *name).collect();
    let mut offered = vibe_talk::summarize::discuss::DISCUSS_TOOL_NAMES.to_vec();
    offered.sort_unstable();
    exercised.sort_unstable();
    assert_eq!(exercised, offered, "every follow-up tool was exercised");
    let answer = |name: &str| -> &str {
        &answers
            .iter()
            .find(|(held, _)| *held == name)
            .expect("an answer")
            .1
    };

    // The listing tools all answer with the same four visible rows: the
    // conversation and the trace whole, the placeholder dropped as noise.
    // A count beside the absent ids is what says the exchange didn't
    // simply fall off the end of a limit.
    for name in ["read_page", "digest_channel"] {
        let text = answer(name);
        assert!(text.contains("4 message(s)"), "{name}: {text}");
        for held in [&ordinary, &trace_root, &trace_entry, &after] {
            assert!(text.contains(held.id.as_str()), "{name} lost a row: {text}");
        }
        for held in &weekly {
            assert!(
                !text.contains(held.id.as_str()),
                "{name} leaked {}: {text}",
                held.id
            );
        }
        assert!(!text.contains("ENVELOPE-MARKER"), "{name}: {text}");
        assert!(!text.contains("Working…"), "{name}: {text}");
    }

    // The envelope and the answer are the exact answer to this query, so
    // find has to settle for the ordinary deploy and offer nothing else.
    let found = answer("find_message");
    assert!(found.contains(ordinary.id.as_str()), "{found}");
    assert!(found.contains("the moonbase deploy finished"), "{found}");
    for held in &weekly {
        assert!(
            !found.contains(held.id.as_str()),
            "find leaked a row: {found}"
        );
    }

    // Search at a limit of one, newest first: the two newer weekly hits
    // don't spend the slot the ordinary deploy needs.
    let searched = answer("search");
    assert!(
        searched.contains("Search for \"moonbase\": 1 hit(s)"),
        "{searched}"
    );
    assert!(searched.contains(ordinary.id.as_str()), "{searched}");
    assert!(!searched.contains("| system"), "{searched}");
    for held in &weekly {
        assert!(
            !searched.contains(held.id.as_str()),
            "search honoured the invented flag: {searched}"
        );
    }

    // Explicit is explicit. The envelope comes back in full, marked
    // system where a read state would otherwise stand, and the legacy
    // mark doesn't label it read.
    let explicit = answer("read_message");
    assert!(explicit.contains(weekly[1].id.as_str()), "{explicit}");
    assert!(
        explicit.contains("| system] Definition request ENVELOPE-MARKER"),
        "{explicit}"
    );
    assert!(!explicit.contains("| unread]"), "{explicit}");
    assert!(!explicit.contains("| read]"), "{explicit}");

    let document = answer("fetch_document");
    assert!(document.contains("Moonbase Report"), "{document}");
    assert!(
        document.contains("the sweep measured the cache twice"),
        "{document}"
    );
    assert!(
        !document.contains("ENVELOPE-MARKER") && !document.contains(weekly[2].id.as_str()),
        "the fetch revealed where infrastructure linked it: {document}"
    );

    // The control, and it's the whole point of the strip: the very same
    // search arguments through MCP do honour the flag, so the newest hit
    // is the definition answer, marked. Without this the Discuss answer
    // above could just mean search never learned the flag at all.
    let outcome = vibe_talk::mcp::protocol::dispatch(
        &state,
        Scope::Write,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "search",
                "arguments": { "channel_id": WRITE_CHANNEL, "query": "moonbase", "limit": 1, "include_system": true },
            },
        }),
    )
    .await;
    let vibe_talk::mcp::protocol::Outcome::Reply(response) = outcome else {
        panic!("search: no reply");
    };
    let flagged = response.result.as_ref().expect("a result")["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_owned();
    assert!(flagged.contains("1 hit(s)"), "{flagged}");
    assert!(
        flagged.contains(weekly[2].id.as_str()) && flagged.contains("| system |"),
        "MCP didn't honour the flag either, so the strip proves nothing: {flagged}"
    );
    assert!(!flagged.contains(ordinary.id.as_str()), "{flagged}");
}
