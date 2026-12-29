//! Daily Discuss summaries over a real message cache and store, with only
//! the model and chat provider stubbed. `#3233
//! vibe-talk-glossary-calibration`.
//!
//! The fixture day looks like a coding channel rather than a unit test: a
//! feature lands, a gate fails on disk and passes again, and the reports use
//! one term older history defines plus one nobody has defined. The model is
//! scripted, so this file proves the server's half — the prompt it sends,
//! the shape it refuses to file without, the timeline, the attempt bound,
//! and the glossary cycle — not a live model's judgement.
//!
//! A few items are `pub(crate)` for `definition_loop`, which runs
//! these same passes and records what the provider received. The
//! alternative was a second fake backend and a second cache
//! assembly, free to drift from the ones the daily tests prove.

use std::sync::{Arc, Mutex};

use vibe_talk::auth::Scope;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::http::daily::{
    load_state, run_pass, save_state, ChannelState, DailyState, PendingQuestion, DAILY_INTERVAL_MS,
};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::testing::{self, WRITE_CHANNEL};
use vibe_talk::threads::{TimelinePage, TimelineRequest, TimelineView};

/// One daily interval, for `definition_loop` too.
pub(crate) const DAY: i64 = DAILY_INTERVAL_MS;

/// The fixtures' first instant: 2026-09-20T00:00:00Z, a Sunday.
pub(crate) fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

/// One fixture message in the write channel at `ms`.
pub(crate) fn message_at(ms: i64, author_id: &str, content: &str) -> Message {
    let numeric = MessageId::at_time_ms(ms).numeric().expect("snowflake");
    Message {
        system: None,
        edited_timestamp: None,
        id: MessageId(numeric.to_string()),
        channel_id: ChannelId(WRITE_CHANNEL.to_owned()),
        author: if author_id == "owner" {
            "Reader".to_owned()
        } else {
            "coding agent".to_owned()
        },
        author_id: UserId(author_id.to_owned()),
        author_is_bot: author_id != "owner",
        timestamp: vibe_talk::clock::iso_from_ms(ms),
        spoken_time: String::new(),
        reply_to: None,
        content: content.to_owned(),
        spoken_content: String::new(),
        content_html: String::new(),
        noise: false,
        bridge_warning: false,
        labels: Vec::new(),
        plain_labels: Vec::new(),
        manual_labels: Vec::new(),
        thread: None,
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

/// The Discord-shaped provider the daily fixtures post to. It records
/// every post exactly as it landed, which is what lets
/// `definition_loop` transcribe real envelopes instead of rendering
/// them again.
#[derive(Default)]
pub(crate) struct Backend {
    messages: Mutex<Vec<Message>>,
    posts: Mutex<Vec<String>>,
    /// The provider's clock: `run_day` sets it to the run's instant,
    /// and each post lands a second after the one before.
    next_ms: Mutex<i64>,
    /// The account posts land as, where a fixture needs a real
    /// snowflake. Unset keeps `bot`, which these fixtures name
    /// throughout; `definition_loop` sets one, because a bridge
    /// plugin may refuse a sender that isn't an account id.
    pub(crate) posting_account: Mutex<Option<String>>,
    /// Daily state file a fixture wants read inside each post, so it can
    /// prove what a crash around the post would find on disk.
    watch_state: Mutex<Option<std::path::PathBuf>>,
    states_at_post: Mutex<Vec<DailyState>>,
    /// Every post as it landed, thread membership included.
    pub(crate) posted: Mutex<Vec<Message>>,
    /// The provider's post cap in characters, where a fixture narrows it.
    pub(crate) post_chars: Mutex<Option<usize>>,
    /// Thread posts that may land before the provider starts refusing
    /// them, where a fixture stages a partial batch or an outage.
    /// Roots still post, since the root isn't a thread post.
    pub(crate) fail_thread_posts_after: Mutex<Option<usize>>,
    /// The provider refuses thread posts outright rather than losing
    /// the answer, where a fixture tells a certain refusal apart
    /// from a failure that may have landed.
    refuse_thread_posts: Mutex<bool>,
}

impl Backend {
    /// The account this provider posts as.
    fn account(&self) -> String {
        self.posting_account
            .lock()
            .expect("account")
            .clone()
            .unwrap_or_else(|| "bot".to_owned())
    }
    fn add(&self, messages: Vec<Message>) {
        let mut held = self.messages.lock().expect("messages");
        held.extend(messages);
        held.sort_by_key(|message| message.created_ms().unwrap_or(0));
    }
    fn post(&self, content: &str, thread: Option<&str>) -> Message {
        if let Some(path) = self.watch_state.lock().expect("watch").clone() {
            self.states_at_post
                .lock()
                .expect("states")
                .push(load_state(&path).expect("state at post"));
        }
        self.posts.lock().expect("posts").push(content.to_owned());
        let mut next = self.next_ms.lock().expect("next");
        *next += 1_000;
        let mut posted = message_at(*next, &self.account(), content);
        if let Some(thread) = thread {
            posted = in_thread(posted, thread, false, &MessageId(thread.to_owned()));
            // A native thread's root gains its membership when the
            // first reply opens the thread, as Discord reports it.
            let mut held = self.messages.lock().expect("messages");
            if let Some(root) = held.iter_mut().find(|held| held.id.as_str() == thread) {
                let root_id = root.id.clone();
                *root = in_thread(root.clone(), thread, true, &root_id);
            }
        }
        self.messages.lock().expect("messages").push(posted.clone());
        self.posted.lock().expect("posted").push(posted.clone());
        posted
    }
}

#[async_trait::async_trait]
impl ChatClient for Backend {
    fn provider_name(&self) -> &str {
        "Daily Test"
    }
    fn supports_threading(&self) -> bool {
        true
    }
    fn self_author_id(&self) -> Option<String> {
        // The account posts land as. Reconciliation judges a copy by
        // it, so a fake that named none would let a foreign copy of
        // exact bytes pass for the request.
        Some(self.account())
    }
    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: self.account(),
            username: "Reader bot".to_owned(),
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
        channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        // Channel-aware too: another channel's messages only reach a
        // read of that channel, which is what lets a fixture prove
        // retrieval saw an excerpt the envelope didn't carry.
        let all: Vec<Message> = self
            .messages
            .lock()
            .expect("messages")
            .iter()
            .filter(|held| held.channel_id == *channel)
            .cloned()
            .collect();
        // The view decides what a read holds (`#3467`), as the catchup
        // fixture's provider already had it. Answering every scope with
        // everything put thread replies in Main, which no provider does
        // and which would let a system fixture pass on a shape production
        // never files.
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
        content: &str,
        _reply: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        Ok(self.post(content, None))
    }
    async fn post_in_thread(
        &self,
        _channel: &ChannelId,
        thread_id: &str,
        content: &str,
        _reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        if let Some(after) = *self.fail_thread_posts_after.lock().expect("failures") {
            let landed = self
                .posted
                .lock()
                .expect("posted")
                .iter()
                .filter(|held| held.thread.is_some())
                .count();
            if landed >= after {
                return Err(if *self.refuse_thread_posts.lock().expect("refusals") {
                    ChatError::Refused("the provider took nothing".to_owned())
                } else {
                    ChatError::Transport("the provider is down".to_owned())
                });
            }
        }
        Ok(self.post(content, Some(thread_id)))
    }
    fn post_limit(&self, _channel: &ChannelId) -> vibe_talk::chat::PostLimit {
        vibe_talk::chat::PostLimit::chars(self.post_chars.lock().expect("cap").unwrap_or(2000))
    }
}

/// The fake model, reading Daily's state file inside every prompt call.
/// A crash during a model call would find exactly that file, so a
/// fixture can prove which receipts had already reached disk.
struct RecordingModel {
    fake: Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    path: std::path::PathBuf,
    states: Mutex<Vec<DailyState>>,
}

#[async_trait::async_trait]
impl vibe_talk::summarize::Summarizer for RecordingModel {
    fn describe(&self) -> &'static str {
        self.fake.describe()
    }
    fn backend(&self) -> &'static str {
        self.fake.backend()
    }
    fn policy_input(&self) -> &str {
        self.fake.policy_input()
    }
    async fn complete_prompt(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<String, vibe_talk::summarize::SummaryError> {
        self.states
            .lock()
            .expect("states")
            .push(load_state(&self.path).expect("state at model call"));
        self.fake.complete_prompt(system, prompt).await
    }
    async fn summarize(
        &self,
        request: &vibe_talk::summarize::SummaryRequest<'_>,
    ) -> Result<vibe_talk::summarize::Summary, vibe_talk::summarize::SummaryError> {
        self.fake.summarize(request).await
    }
}

async fn cached_state(
    backend: Arc<Backend>,
    extra: &str,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    cached_state_at(backend, extra, base_ms() + 2 * DAY).await
}
/// A cached deployment over `backend`, with the cache's clock at
/// `clock_ms`.
pub(crate) async fn cached_state_at(
    backend: Arc<Backend>,
    extra: &str,
    clock_ms: i64,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    cached_state_from(backend, &testing::config_toml(), extra, clock_ms).await
}

/// As [`cached_state_at`], over a base configuration the caller already
/// edited (`#3467`): `coding_agent_user_ids` belongs in the legacy
/// `[discord]` section, so a fixture naming the agents can't append it the
/// way `extra` appends `[summaries]`.
async fn cached_state_from(
    backend: Arc<Backend>,
    base_config: &str,
    extra: &str,
    clock_ms: i64,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
) {
    let dir = testing::TempDir::new("daily-summaries");
    let text = format!(
        "{}\n[owner]\nuser_ids = [\"owner\"]\n[storage]\npath = \"{}\"\n{extra}",
        base_config,
        dir.path().join("store.db").display()
    );
    let (mut state, _discord, _store, summarizer) = testing::state_with_summarizer(&text);
    state.replace_chat(backend);
    let clock = testing::ManualClock::at(clock_ms);
    let mut state = testing::with_message_cache(state, dir.path(), clock).await;
    state.catchup_summarizer = Some(summarizer.clone());
    state.catchup_model = Some(Arc::from("fake-model"));
    (state, summarizer, dir)
}

async fn fill(state: &vibe_talk::state::AppState) {
    fill_view(state, TimelineView::Flat, None).await;
}

/// Fill one scope through the internal read, as a page's ordinary read
/// would (`#3467`). That read records nothing, so whatever Daily leaves
/// out afterwards it classified itself. A thread's replies need their own
/// fill beside Main, exactly as a reader opening the thread files them.
async fn fill_view(
    state: &vibe_talk::state::AppState,
    view: TimelineView,
    thread_id: Option<&str>,
) {
    fill_channel(state, WRITE_CHANNEL, view, thread_id).await;
}

/// Fill one channel's scope through the internal read, as a page's
/// ordinary read would. `definition_loop` fills its Slack channel
/// this way, so the real client does the converting.
pub(crate) async fn fill_channel(
    state: &vibe_talk::state::AppState,
    channel: &str,
    view: TimelineView,
    thread_id: Option<&str>,
) {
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
        let (_, page) = vibe_talk::ops::timeline(state, Scope::Read, channel, &request)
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

fn daily_config(ask: bool) -> String {
    format!(
        "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 50\n\
         daily_glossary_terms = 2\ndaily_ask_coding_agent = {ask}\n\
         daily_definition_request_channels = [\"lead team\"]\n"
    )
}

#[tokio::test]
async fn a_day_separates_product_from_churn_and_learns_its_terms() {
    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - 3_600_000,
        "agent",
        "Quiesce means waiting until the cache writer has filed everything it was handed.",
    );
    let product = message_at(
        base + 3_600_000,
        "agent",
        "Discuss bookmarks landed and deployed. A reader can now save a place in a long \
         summary and return to it after a reload, which closes the last route that lost \
         their position. The lane used quiesce before calling the cache proof done.",
    );
    let ops = message_at(
        base + 7_200_000,
        "agent",
        "The gate host filled its disk, so three checks failed before they started. We \
         deleted build output, reran the same gate, and it passed. Moonbase still owns \
         the nightly cache sweep.",
    );
    let owner = message_at(
        base + 10_800_000,
        "owner",
        "Bookmarks were the point; I don't need the disk story mixed into that.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![defining.clone(), product.clone(), ops.clone(), owner]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(true)).await;
    fill(&state).await;
    // A manual summary already stands, so the daily one has a timeline to
    // push it into.
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    state
        .store
        .put_discuss_record(
            &channel,
            "",
            &vibe_talk::contract::DiscussRecord {
                current_summary: Some(vibe_talk::contract::DiscussSummary {
                    view: "flat".to_owned(),
                    text: "An earlier manual summary.".to_owned(),
                    created_ms: base,
                    ..Default::default()
                }),
                timeline: Vec::new(),
            },
        )
        .await
        .expect("file the manual summary");
    // The product report is already read. A daily summary covers the day
    // anyway, and it mustn't move any other read state.
    state
        .store
        .dismiss(&channel, std::slice::from_ref(&product.id))
        .await
        .expect("read the product report");

    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\nDiscuss bookmarks now survive a reload, so a reader can \
             leave a long summary and come back to the place they saved. That was the last \
             route known to lose their position [m:{}].\n\n## Ops and infrastructure\n\nA full \
             disk stopped three gate checks before they started, and deleting build output \
             was enough for the same gate to pass. Nothing in that detour changed what a \
             reader can do [m:{}].\n\n## Terms I didn't understand\n- quiesce\n- Moonbase",
            product.id, ops.id
        ),
        format!(
            "{{\"term\":\"quiesce\",\"definition\":\"waiting until the cache writer has filed \
             everything it was handed\",\"source_kind\":\"message\",\"source_id\":\"{}\"}}",
            defining.id
        ),
        "{\"term\": null}".to_owned(),
    ]);
    let dismissals_before = state.store.dismissals(&channel).await.expect("dismissals");
    assert_eq!(
        dismissals_before,
        vec![product.id.clone()],
        "the owner's message stands undecided, because the fill took the read scope"
    );
    let report = run_pass(&state, until).await.expect("daily pass");
    // The job moves no read state that stood before it ran: the owner's
    // undecided message, the unread ops report, and the defining message all
    // keep their bits, which is the half a write-scope retrieval would break.
    // Its own weekly root and envelope take no read state either
    // (`#3453 vibe-talk-system-messages`). A system post skips own-read
    // settling entirely, since a weekly root isn't recorded as a system
    // thread until after it returns and a Done written then would grey
    // the thread the day the owner joins it. Both posts are named from
    // the provider's side, so the pass can't pass here by posting nothing.
    let posted = backend.posted.lock().expect("posted").clone();
    assert_eq!(
        posted.len(),
        2,
        "the weekly root, then the day's batch: {posted:?}"
    );
    assert_eq!(
        posted[0].content,
        vibe_talk::system_threads::glossary_definition_title("2026-09-21"),
        "the run lands on Monday, so its batch opens that week's thread"
    );
    assert!(posted[0].thread.is_none(), "the root stands in the channel");
    let envelope = &posted[1];
    assert_eq!(envelope.author_id.as_str(), "bot");
    assert_eq!(
        envelope.thread.as_ref().map(|thread| thread.id.as_str()),
        Some(posted[0].id.as_str()),
        "the batch stands in the weekly thread"
    );
    assert!(envelope.content.contains("vibe-talk-definition-request/v1"));
    assert!(envelope.content.contains("Moonbase"));
    assert!(
        !envelope
            .content
            .lines()
            .next()
            .expect("human line")
            .contains("Moonbase"),
        "the human line names a count, never a term"
    );
    // The store knows the thread as this server's own, which is what
    // hides the exchange from every ordinary surface.
    let row = state
        .store
        .definition_thread(&channel, "2026-09-21")
        .await
        .expect("store")
        .expect("the weekly thread is recorded");
    assert_eq!(row.thread_id, posted[0].id.as_str());
    assert_eq!(row.system.source, "own_record");
    let expected: std::collections::BTreeSet<MessageId> = dismissals_before.into_iter().collect();
    assert_eq!(
        state
            .store
            .dismissals(&channel)
            .await
            .expect("dismissals")
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        expected,
        "the unattended job moved read state that stood before it ran"
    );
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));

    let calls = summarizer.prompt_calls();
    assert!(calls[0].0.contains("coding agents' own reports"));
    assert!(calls[0]
        .0
        .contains("never repeat a claim or present churn as product progress"));
    assert!(calls[0].1.contains("[MESSAGE]"), "{}", calls[0].1);
    assert!(!calls[0].1.contains("[UNREAD]"));
    assert!(calls[0].1.contains("Discuss bookmarks landed"));
    let record = state
        .store
        .discuss_record(&channel, "")
        .await
        .expect("record")
        .expect("a record stands");
    let summary = record.current_summary.expect("daily summary is current");
    assert_eq!(summary.view, "daily");
    assert_eq!(summary.since_ms, Some(base));
    assert_eq!(summary.created_ms, until);
    assert!(summary.markable_ids.is_empty());
    let (product_text, ops_text) =
        vibe_talk::catchup::product_ops_sections(&summary.text).expect("both sections stand");
    assert!(product_text.contains("bookmarks now survive"));
    assert!(!product_text.contains("full disk"));
    assert!(ops_text.contains("full disk"));
    assert_eq!(
        record.timeline.len(),
        1,
        "the manual summary kept its place"
    );

    // One deeper search learned quiesce. Moonbase had no definition, so
    // the day's batch names only it, with the message that used it.
    let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &daily.channels[WRITE_CHANNEL];
    assert_eq!(held.learned_terms, vec!["quiesce".to_owned()]);
    assert!(held.pending_question.is_none());
    assert_eq!(held.pending_requests.len(), 1);
    let batch = &held.pending_requests[0];
    assert_eq!(batch.week, "2026-09-21");
    assert!(batch.posted());
    assert_eq!(batch.terms.len(), 1);
    assert_eq!(batch.terms[0].term, "Moonbase");
    assert_eq!(batch.terms[0].attempt, 1);
    assert!(
        batch.terms[0]
            .sources
            .iter()
            .any(|source| source.excerpt.contains("Moonbase")),
        "{:?}",
        batch.terms[0].sources
    );
    assert_eq!(
        batch.posts[0].envelope.thread_id,
        format!(
            "{WRITE_CHANNEL}/threads/{}",
            batch.thread_id.as_deref().expect("thread")
        ),
        "the envelope names the thread the post stands in, in the bridge's form"
    );
    let correlation = batch.terms[0].correlation_id.clone();
    let weekly = batch.thread_id.clone().expect("weekly thread");
    assert_eq!(backend.posts.lock().expect("posts").len(), 2);
    // The receipt names what the cycle spent (`#3461`): no standing
    // question to read, a warm-up with nothing known in it yet, and two
    // terms looked up for two model calls, one question posted from them.
    let calibration = &held.calibration;
    assert_eq!(calibration.term_cap, 2);
    assert_eq!(calibration.pending.term_budget_used, 0);
    assert_eq!(calibration.pending.extractions, 0);
    let warmup = calibration.warmup.as_ref().expect("a warm-up ran");
    assert!(warmup.kept.is_empty() && warmup.chars == 0, "{warmup:?}");
    let learning = calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.term_budget_used, 2);
    assert_eq!(learning.spend.model_calls, 2, "{learning:?}");
    assert!(learning.spend.retrieval_searches > 0, "{learning:?}");
    assert!(learning.unattempted.is_empty(), "{learning:?}");
    assert_eq!(learning.question_terms, vec!["Moonbase".to_owned()]);
    assert!(learning.question_posted);
    assert_eq!(learning.requests_posted, 1);
    assert_eq!(learning.weekly_thread.as_deref(), Some(weekly.as_str()));
    assert!(learning.unknowns_reported);
    assert_eq!(learning.outcomes.len(), 2);

    // The run recorded what Discuss understood, with the day it came from
    // (`#3447 daily-understanding-metric`). Quiesce was learned afterwards,
    // so it doesn't flatter a summary written without it.
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 1);
    let metric = &records[0];
    assert_eq!(metric.channel, WRITE_CHANNEL);
    assert_eq!(metric.outcome, "summarised");
    assert_eq!(metric.denominators.period_messages_held, 3);
    assert_eq!(metric.denominators.shown_messages, 3);
    assert_eq!(
        (
            metric.denominators.shown_unread,
            metric.denominators.shown_settled,
            metric.denominators.shown_configured_owner
        ),
        (1, 1, 1),
        "the split partitions what was shown"
    );
    assert!(metric.denominators.shown_words > 0);
    assert_eq!(metric.views.unknown_terms, 2);
    assert_eq!(metric.denominators.candidates, 2);
    assert_eq!(metric.views.grounded, 0);
    assert_eq!(
        metric.views.dangling.get("no_definition_at_summary"),
        Some(&1)
    );
    assert_eq!(metric.views.dangling.get("no_definition"), Some(&1));
    assert!(metric.unknowns_reported);
    assert_eq!(metric.views.capped, 0, "the cap covered both terms");
    assert_eq!(metric.views.newly_learned, 1);
    assert_eq!(metric.views.cited_messages, 2);
    assert!(metric.rates.unknown_per_100_shown_messages.is_some());

    // `#3456`: the window's uses are their own record, for the term
    // Daily learned and for the one it couldn't define alike, since a
    // term's dates aren't its definition's. The defining message stands
    // before the window, so quiesce's first seen is the use inside it
    // rather than the site the lookup found.
    let history = vibe_talk::glossary_history::load_history(dir.path());
    let quiesce = history.uses_of(WRITE_CHANNEL, "quiesce");
    assert_eq!(quiesce.len(), 1, "{quiesce:?}");
    assert_eq!(quiesce[0].at_ms, base + 3_600_000);
    let moonbase = history.uses_of(WRITE_CHANNEL, "moonbase");
    assert_eq!(moonbase.len(), 1, "{moonbase:?}");
    assert_eq!(moonbase[0].at_ms, base + 7_200_000);
    assert!(
        history
            .standing_id(Some(WRITE_CHANNEL), "moonbase")
            .is_none(),
        "a use isn't a meaning"
    );
    let learned = history
        .for_channel(WRITE_CHANNEL)
        .into_iter()
        .find(|term| term.norm == "quiesce")
        .expect("quiesce history");
    assert_eq!(
        learned.meanings[0].from_ms,
        Some(base - 3_600_000),
        "the meaning starts at its definition site, not at the lookup"
    );
    assert!(learned.meanings[0].start_known);

    // The same day can't spend again, however often the scheduler looks.
    let calls_before = summarizer.prompt_calls().len();
    assert_eq!(
        run_pass(&state, until + 3_600_000)
            .await
            .expect("again")
            .due,
        0
    );
    assert_eq!(summarizer.prompt_calls().len(), calls_before);

    // The coding agent answers in the weekly thread, in prose with the
    // response fence beside it, and the next day also uses quiesce. The
    // fence needs no model at all, which is the point of asking for one:
    // the only prompt the next day spends is its summary, whose warm-up
    // carries both learned definitions.
    let answer = in_thread(
        message_at(
            until + 3_600_000,
            "agent",
            &format!(
                "Moonbase is the nightly job that sweeps regenerable caches from idle slots.\n\n\
                 ```vibe-talk-definition-response\n\
                 {{\"schema\":\"vibe-talk-definition-response/v1\",\"correlation_id\":\"{correlation}\",\
                 \"term\":\"Moonbase\",\"verdict\":\"defined\",\
                 \"definition\":\"the nightly job that sweeps regenerable caches from idle slots\",\
                 \"definition_site\":{{\"kind\":\"link\",\"href\":\"https://example.test/moonbase#L12\",\"label\":\"moonbase.rs\"}},\
                 \"dependencies\":[\"quiesce\"],\"scope\":{{\"channel_id\":\"{WRITE_CHANNEL}\"}},\
                 \"date\":\"2026-09-18\"}}\n```"
            ),
        ),
        &weekly,
        false,
        &MessageId(weekly.clone()),
    );
    backend.add(vec![
        answer,
        message_at(
            until + 7_200_000,
            "agent",
            "Search now finds bookmarked passages by their words. Moonbase ran cleanly and \
             the lane used quiesce before the final cache check.",
        ),
    ]);
    fill(&state).await;
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    let calls_before = summarizer.prompt_calls().len();
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch can now find a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly cache sweep ran cleanly, and no build or \
         disk work blocked the feature.\n\n## Terms I didn't understand\n- None"
            .to_owned(),
    ]);
    let report = run_pass(&state, until + DAY).await.expect("next day");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let calls = summarizer.prompt_calls();
    assert_eq!(
        calls.len() - calls_before,
        1,
        "the fence answered without a model call"
    );
    let summary_prompt = &calls.last().expect("summary call").1;
    assert!(
        summary_prompt.contains("learned-glossary (unreviewed)"),
        "{summary_prompt}"
    );
    assert!(summary_prompt.contains("Moonbase"));
    assert!(summary_prompt.contains("cache writer has filed"));
    let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    assert!(daily.channels[WRITE_CHANNEL].pending_question.is_none());
    assert!(daily.channels[WRITE_CHANNEL].pending_requests.is_empty());
    assert_eq!(
        daily.channels[WRITE_CHANNEL].learned_terms,
        vec!["Moonbase".to_owned()]
    );
    // The filed row keeps the site, the dependency and the date the
    // answer gave it, so the closure and a reader both have them.
    let row = vibe_talk::glossary_resolver::learned_entries(&state)
        .into_iter()
        .find(|entry| entry.term == "Moonbase")
        .expect("the learned row");
    assert_eq!(row.dependencies, vec!["quiesce".to_owned()]);
    // The fence named the earlier prompt's one date, so it files as a
    // verification and not as when the meaning began.
    assert_eq!(row.defined_on, None);
    assert_eq!(row.verified_on.as_deref(), Some("2026-09-18"));
    assert!(
        matches!(
            row.source,
            Some(vibe_talk::glossary_dynamic::GlossarySource::Link { ref href, .. })
                if href == "https://example.test/moonbase#L12"
        ),
        "{:?}",
        row.source
    );
    // Day two's receipt is day two's: one answer read for no model call,
    // both learned terms in the warm-up it names, and nothing left to learn.
    let calibration = &daily.channels[WRITE_CHANNEL].calibration;
    assert_eq!(
        calibration.pending.term_budget_used, 0,
        "a fence scan charges no term budget"
    );
    assert_eq!(calibration.pending.extractions, 1);
    assert_eq!(calibration.pending.learned, vec!["Moonbase".to_owned()]);
    assert_eq!(calibration.pending.spend.model_calls, 0, "{calibration:?}");
    assert_eq!(calibration.pending.verdicts.len(), 1);
    assert_eq!(
        calibration.pending.verdicts[0].verdict,
        vibe_talk::definition_requests::AnswerVerdict::Defined
    );
    let warmup = calibration.warmup.as_ref().expect("a warm-up ran");
    let kept: Vec<&str> = warmup.kept.iter().map(|term| term.term.as_str()).collect();
    assert!(
        kept.contains(&"Moonbase") && kept.contains(&"quiesce"),
        "{warmup:?}"
    );
    let learning = calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.term_budget_used, 0);
    assert_eq!(learning.spend.model_calls, 0);
    assert!(learning.outcomes.is_empty() && learning.unattempted.is_empty());
    assert!(
        learning.unknowns_reported,
        "a reported None is data, where a malformed heading isn't"
    );
    // Yesterday's definitions helped, and the series can say so: both terms
    // the day used were grounded before the model answered, and it reported
    // nothing unknown.
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 2, "one record per run, history kept whole");
    assert_eq!(records[1].views.unknown_terms, 0);
    assert_eq!(records[1].views.grounded, 2);
    assert_eq!(records[1].views.grounded_learned, 2);
    assert_eq!(records[1].denominators.defined_candidates_seen, 2);
    assert_eq!(records[1].views.recurring.terms, 0);
    // `#3457`: the handler files the counter-measures itself, so the
    // daily page isn't reading a shape only unit tests produce. Day
    // one asked and day two's answer cleared it, which the snapshots
    // say in order.
    assert!(records.iter().all(|record| {
        record.views.citations_attempted.is_some()
            && record.views.cited_shown_unread_messages.is_some()
            && record.daily_max_messages.is_some()
            && record
                .candidates
                .iter()
                .all(|candidate| candidate.in_warmup.is_some())
    }));
    assert_eq!(
        records[0]
            .unanswered_definition_requests
            .map(|held| held.terms),
        Some(1),
        "day one left its question standing: {:?}",
        records[0].unanswered_definition_requests
    );
    assert_eq!(
        records[1]
            .unanswered_definition_requests
            .map(|held| held.terms),
        Some(0)
    );
    let lookups = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert!(
        !lookups.is_empty()
            && lookups
                .iter()
                .all(|held| held.caller.as_deref() == Some("daily")),
        "Daily's unattended lookups didn't say who asked: {lookups:?}"
    );
    let series = vibe_talk::understanding::series_of(&records);
    assert_eq!(series.len(), 1, "one comparable series: {series:?}");
    assert_eq!(series[0].populations.len(), 1, "{series:?}");
    let week = &series[0].populations[0];
    assert_eq!(week.records, 2);
    assert_eq!(
        week.denominators.shown_messages,
        records[0].denominators.shown_messages + records[1].denominators.shown_messages,
        "a roll-up sums denominators rather than averaging days"
    );
}

#[tokio::test]
async fn a_malformed_or_failed_day_is_visible_and_doesnt_retry() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "A feature landed, and a disk filled up.",
    )]);
    let (state, summarizer, dir) = cached_state(backend, &daily_config(false)).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "A feature landed and a disk filled up.\n\n## Terms I didn't understand\n- None".to_owned(),
    ]);
    let report = run_pass(&state, base + DAY).await.expect("pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 0, 1));
    let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &daily.channels[WRITE_CHANNEL];
    assert_eq!(held.outcome, "failed");
    assert!(
        held.failure
            .as_deref()
            .is_some_and(|why| why.contains("Product changes")),
        "{held:?}"
    );
    assert!(
        state
            .store
            .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
            .await
            .expect("record")
            .is_none(),
        "nothing malformed reached Discuss"
    );
    assert_eq!(
        run_pass(&state, base + DAY + 900_000)
            .await
            .expect("again")
            .due,
        0
    );
    assert_eq!(summarizer.prompt_calls().len(), 1);
    let health = vibe_talk::http::daily::health(&state);
    assert_eq!(health["failed"], serde_json::json!(1));
    assert!(!health.to_string().contains(WRITE_CHANNEL));
}

#[tokio::test]
async fn no_named_channels_means_no_calls_and_no_state() {
    let backend = Arc::new(Backend::default());
    backend.add(vec![message_at(
        base_ms() + 1_000,
        "agent",
        "work happened",
    )]);
    let (state, summarizer, dir) = cached_state(backend, "").await;
    fill(&state).await;
    assert_eq!(
        run_pass(&state, base_ms() + DAY).await.expect("pass").due,
        0
    );
    assert!(summarizer.prompt_calls().is_empty());
    assert!(!dir.path().join("daily-summaries/state.json").exists());
}

#[test]
fn terse_summaries_keep_churn_distinct_without_moving_their_cache_key() {
    assert!(vibe_talk::summarize::PRODUCT_OPS_STYLE
        .contains("never make churn sound like product progress"));
    assert!(vibe_talk::summarize::threads::THREAD_STYLE
        .contains("never made to sound like product progress"));
}

#[tokio::test]
async fn a_quiet_channel_is_visible_but_never_a_success() {
    let base = base_ms();
    for fill_first in [false, true] {
        let backend = Arc::new(Backend::default());
        backend.add(vec![
            message_at(base - DAY, "agent", "old work"),
            message_at(base + DAY + 1_000, "agent", "after the period"),
        ]);
        let (state, summarizer, dir) =
            cached_state_at(backend, &daily_config(false), base + DAY).await;
        if fill_first {
            fill(&state).await;
            let fetched = vibe_talk::ops::catchup_fetch(
                &state,
                Scope::Read,
                vibe_talk::ops::CatchupWindowRequest::channel(
                    WRITE_CHANNEL,
                    TimelineView::Flat,
                    50,
                ),
            )
            .await
            .expect("fetch");
            assert!(
                fetched
                    .messages
                    .iter()
                    .any(|m| m.content == "after the period"),
                "after-until row reached cache"
            );
        }
        let report = run_pass(&state, base + DAY).await.expect("pass");
        assert_eq!(
            (
                report.due,
                report.empty,
                report.failed,
                report.quiet_unproven
            ),
            (1, 0, 0, 1)
        );
        assert!(summarizer.prompt_calls().is_empty());
        let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
        assert_eq!(daily.channels[WRITE_CHANNEL].outcome, "quiet_unproven");
        assert_eq!(daily.channels[WRITE_CHANNEL].last_success_ms, None);
        let records = vibe_talk::understanding::read_records(dir.path());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, "quiet_unproven");
        assert_eq!(vibe_talk::http::daily::health(&state)["quiet_unproven"], 1);
    }
}

#[tokio::test]
async fn an_empty_day_is_data_with_no_rate() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    backend.add(vec![message_at(
        base + 3_600_000,
        "owner",
        "Anything from me alone isn't a day of news.",
    )]);
    let (state, summarizer, dir) = cached_state(backend, &daily_config(false)).await;
    fill(&state).await;
    let report = run_pass(&state, base + DAY).await.expect("pass");
    assert_eq!((report.due, report.empty, report.failed), (1, 1, 0));
    assert!(summarizer.prompt_calls().is_empty());
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, "empty");
    assert_eq!(records[0].denominators.period_messages_held, 1);
    assert_eq!(records[0].denominators.shown_messages, 0);
    assert_eq!(records[0].rates.grounded_of_candidates, None);
}

#[tokio::test]
async fn legacy_citations_survive_two_updates_through_the_handler() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    let base = base_ms();
    let old = message_at(base, "agent", "the legacy feature landed");
    let first = message_at(base + 3_600_000, "agent", "a quiet follow-up");
    let second = message_at(base + 7_200_000, "agent", "search improved");
    let backend = Arc::new(Backend::default());
    backend.add(vec![old.clone(), first.clone()]);
    let (state, summarizer, _dir) = cached_state(backend.clone(), "").await;
    fill(&state).await;
    let channel = ChannelId(WRITE_CHANNEL.to_owned());
    let href = format!(
        "?c={WRITE_CHANNEL}&v=all&m=discord:{WRITE_CHANNEL}:{}",
        old.id
    );
    state.store.put_discuss_record(&channel, "", &vibe_talk::contract::DiscussRecord {
        current_summary: Some(vibe_talk::contract::DiscussSummary {
            view: "flat".to_owned(),
            covered_ids: vec![old.id.clone()],
            cited_ids: vec![old.id.clone()],
            cited_addresses: None,
            text: format!("## Product changes\n\nLegacy [(09:41 ↩)]({href}).\n\n## Ops and infrastructure\n\nQuiet."),
            text_html: format!("<h2>Product changes</h2><p>Legacy <a href=\"{href}\">(09:41 ↩)</a>.</p>"),
            created_ms: base,
            ..Default::default()
        }),
        timeline: Vec::new(),
    }).await.expect("seed legacy");
    let app = vibe_talk::http::router(state.clone());
    let update = |app: axum::Router| async move {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/update"))
            .header("authorization", format!("Bearer {}", testing::WRITE_TOKEN))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .expect("request");
        let response = app.oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    };
    summarizer.answer_prompts_with(vec![
        "An unsectioned quiet delta.\n\n## Terms I didn't understand\n- None".to_owned(),
    ]);
    let (status, body) = update(app.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    backend.add(vec![second.clone()]);
    fill(&state).await;
    summarizer.answer_prompts_with(vec![format!(
        "## Product changes\n\nSearch improved [m:{}].\n\n## Ops and infrastructure\n\nQuiet.\n\n## Terms I didn't understand\n- None",
        second.id
    )]);
    let (status, body) = update(app).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let saved = state
        .store
        .discuss_record(&channel, "")
        .await
        .expect("record")
        .expect("record");
    let summary = saved.current_summary.expect("summary");
    assert_eq!(summary.cited_addresses, None);
    assert!(summary.text_html.contains(&href), "{}", summary.text_html);
    assert!(!summary.text_html.contains(&format!("({href})")));
}

#[tokio::test]
async fn an_unposted_prose_intent_becomes_one_envelope_batch() {
    let base = base_ms();
    let until = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "Search now finds bookmarked passages by their words. Moonbase still owns the \
         nightly cache sweep.",
    )]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(true)).await;
    fill(&state).await;

    // A prose intent an older build never posted, keyed the way the first
    // daily build keyed questions. Posting those words now would put a
    // question in the channel that no bridge would admit, so the intent
    // becomes an envelope batch instead, under its original asked time.
    let asked_ms = base + 7_200_000;
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
        asking_default: None,
    };
    daily.channels.insert(
        WRITE_CHANNEL.to_owned(),
        ChannelState {
            pending_question: Some(PendingQuestion {
                question_id: None,
                asked_ms,
                terms: vec!["Moonbase".to_owned()],
                key: format!("daily-glossary:{WRITE_CHANNEL}:{asked_ms}"),
                posted: false,
                reply_to: None,
            }),
            asked_terms: vec!["moonbase".to_owned()],
            ..ChannelState::default()
        },
    );
    let path = dir.path().join("daily-summaries/state.json");
    save_state(&path, &daily).expect("seed the unposted intent");
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch can now find a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly cache sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n- None"
            .to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));

    // The weekly root and one envelope, and the key on disk carries the
    // seeded asked time rather than the retry's. The term keeps the one
    // attempt the prose intent already counted.
    let posts = backend.posts.lock().expect("posts").clone();
    assert_eq!(posts.len(), 2, "{posts:?}");
    assert!(posts[1].contains("Moonbase"), "{}", posts[1]);
    assert!(posts[1].contains("vibe-talk-definition-request/v1"));
    let filed = load_state(&path).expect("state");
    assert!(filed.channels[WRITE_CHANNEL].pending_question.is_none());
    let pending = filed.channels[WRITE_CHANNEL]
        .pending_requests
        .first()
        .cloned()
        .expect("the batch stands");
    assert!(pending.posted());
    assert_eq!(pending.terms[0].attempt, 1);
    assert!(
        pending.posts[0]
            .envelope
            .idempotency_key
            .contains(&format!("-{asked_ms}-")),
        "the conversion minted a retry-time identity: {}",
        pending.posts[0].envelope.idempotency_key
    );
    assert_eq!(pending.asked_ms, asked_ms);
    assert_eq!(
        attempt_of(&filed.channels[WRITE_CHANNEL], "moonbase").last_asked_ms,
        asked_ms,
        "a converted intent doesn't keep the seeded zero"
    );
    // Posting the intent isn't reading a reply, and the receipt says so.
    let filed = load_state(&path).expect("state");
    let calibration = &filed.channels[WRITE_CHANNEL].calibration;
    assert!(calibration.pending.question_posted);
    assert_eq!(calibration.pending.extractions, 0);
    assert_eq!(
        calibration.pending.unattempted,
        vec![vibe_talk::glossary_calibration::UnattemptedTerm {
            term: "Moonbase".to_owned(),
            key: String::new(),
            reason: vibe_talk::glossary_calibration::UnattemptedReason::AwaitingReply,
        }]
    );

    // The next due pass finds it posted and unanswered, since nobody used the
    // term after the question. It doesn't ask again, and the identity the
    // rewrite filed is the one still standing.
    backend.add(vec![message_at(
        until + 7_200_000,
        "agent",
        "Bookmarks now follow a reader between their phone and their desk.",
    )]);
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nBookmarks follow a reader between devices.\n\n\
         ## Ops and infrastructure\n\nNothing blocked the feature.\n\n\
         ## Terms I didn't understand\n- None"
            .to_owned(),
    ]);
    let report = run_pass(&state, until + DAY).await.expect("next day");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(backend.posts.lock().expect("posts").len(), 2);
    let again = load_state(&path).expect("state").channels[WRITE_CHANNEL]
        .pending_requests
        .first()
        .cloned()
        .expect("the batch still stands unanswered");
    assert_eq!(again.posts, pending.posts);
    assert!(again.posted());
}

/// Pending's prose budget defers a standing term without touching
/// learning's cap (`#3455` cold review). The receipt names both halves:
/// the deferred term waiting at the front, and the summary's unknowns
/// attempted in full beside it.
#[tokio::test]
async fn the_receipt_names_what_the_cap_left_unattempted() {
    let base = base_ms();
    let until = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "Delta and epsilon landed together, so a reader can now keep their place \
         across both of them.",
    )]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(true)).await;
    fill(&state).await;

    // A posted question carrying three terms against a cap of two. Nobody
    // used any of them after it, so the two extractions that run spend a
    // search apiece and no model call.
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
        asking_default: None,
    };
    daily.channels.insert(
        WRITE_CHANNEL.to_owned(),
        ChannelState {
            pending_question: Some(PendingQuestion {
                question_id: Some("999000111".to_owned()),
                asked_ms: base,
                terms: vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()],
                key: format!("daily-glossary-0123456789abcdef-{base}"),
                posted: true,
                reply_to: None,
            }),
            asked_terms: vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()],
            ..ChannelState::default()
        },
    );
    let path = dir.path().join("daily-summaries/state.json");
    save_state(&path, &daily).expect("seed the standing question");
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nA reader can keep their place across both surfaces.\n\n\
         ## Ops and infrastructure\n\nNothing blocked the feature.\n\n\
         ## Terms I didn't understand\n- delta\n- epsilon"
            .to_owned(),
        "{\"term\": null}".to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert!(
        !backend.posts.lock().expect("posts").is_empty(),
        "today's batch posted behind the standing question"
    );

    let filed = load_state(&path).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    // The deferred term moves to the front of the standing question, as it
    // always has, and the two nobody answered stand behind it.
    assert_eq!(
        held.pending_question
            .as_ref()
            .map(|pending| pending.terms.clone()),
        Some(vec![
            "gamma".to_owned(),
            "alpha".to_owned(),
            "beta".to_owned()
        ])
    );
    use vibe_talk::glossary_calibration::{UnattemptedReason, UnattemptedTerm};
    let calibration = &held.calibration;
    assert_eq!(calibration.pending.term_budget_used, 2);
    assert_eq!(calibration.pending.extractions, 2);
    assert_eq!(calibration.pending.spend.model_calls, 0, "{calibration:?}");
    assert_eq!(
        calibration.pending.spend.retrieval_searches, 2,
        "{calibration:?}"
    );
    assert_eq!(
        calibration.pending.unattempted,
        vec![UnattemptedTerm {
            term: "gamma".to_owned(),
            key: String::new(),
            reason: UnattemptedReason::TermCap
        }]
    );
    let learning = calibration.learning.as_ref().expect("learning ran");
    assert_eq!(
        learning.term_budget_used, 2,
        "learning keeps the whole cap, {learning:?}"
    );
    assert!(learning.unattempted.is_empty(), "{learning:?}");
    assert_eq!(
        learning.question_terms,
        vec!["delta".to_owned(), "epsilon".to_owned()]
    );
    assert!(learning.question_posted);
}

/// `#3461`: calibration adds no automated request. With asking off, a term
/// learning couldn't define stands in the receipt as unasked and nowhere else.
#[tokio::test]
async fn asking_off_still_posts_nothing_and_says_why() {
    let base = base_ms();
    let until = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "Moonbase still owns the nightly cache sweep, and search now finds \
         bookmarked passages by their words.",
    )]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n- Moonbase"
            .to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(backend.posts.lock().expect("posts").len(), 0);
    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    assert!(held.pending_question.is_none());
    let learning = held.calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.term_budget_used, 1);
    assert_eq!(learning.spend.model_calls, 1, "{learning:?}");
    assert_eq!(
        learning.unasked,
        vec![vibe_talk::glossary_calibration::UnattemptedTerm {
            term: "Moonbase".to_owned(),
            key: "moonbase".to_owned(),
            reason: vibe_talk::glossary_calibration::UnattemptedReason::AskingDisabled,
        }]
    );
}

/// `#3454`: asking on isn't enough on its own. Where the operator hasn't
/// asserted that this channel's bridge configures the system sender class,
/// nothing posts and the term stays unattempted for that stated reason, so
/// an older bridge beside a newer vibe-talk never meets a request.
#[tokio::test]
async fn a_bridge_without_the_sender_class_gets_no_request() {
    let base = base_ms();
    let until = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "Moonbase still owns the nightly cache sweep, and search now finds \
         bookmarked passages by their words.",
    )]);
    let config = "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 50\n\
                  daily_glossary_terms = 2\ndaily_ask_coding_agent = true\n";
    let (state, summarizer, dir) = cached_state(backend.clone(), config).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n- Moonbase"
            .to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(backend.posts.lock().expect("posts").len(), 0);
    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    assert!(held.pending_question.is_none());
    let learning = held.calibration.learning.as_ref().expect("learning ran");
    assert_eq!(
        learning.unasked,
        vec![vibe_talk::glossary_calibration::UnattemptedTerm {
            term: "Moonbase".to_owned(),
            key: "moonbase".to_owned(),
            reason: vibe_talk::glossary_calibration::UnattemptedReason::SenderClassNotConfigured,
        }]
    );
}

/// The receipts reach disk as the work happens, not at the end of the
/// run (`#3461` cold review). The recording model and the posting
/// backend each read the state file inside their own call, which is
/// exactly what a crash at that moment would leave behind: pending and
/// the warm-up stand before the summary model runs, and learning stands
/// beside the question intent before the question posts.
#[tokio::test]
async fn a_crash_around_the_model_or_the_post_keeps_the_receipt_so_far() {
    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - 3_600_000,
        "agent",
        "Zephyr is the in-memory cache for runners.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![
        defining.clone(),
        message_at(
            base + 3_600_000,
            "agent",
            "Zephyr ran cleanly this morning, and Moonbase still owns the nightly cache \
             sweep while search finds bookmarked passages by their words.",
        ),
    ]);
    let (mut state, summarizer, dir) = cached_state(backend.clone(), &daily_config(true)).await;
    fill(&state).await;
    // A linked learned row already settles the standing term. It charges
    // the cap without an extraction, and the receipt now names it.
    vibe_talk::glossary_dynamic::append_row(
        &vibe_talk::glossary_dynamic::glossary_path(dir.path()),
        &vibe_talk::glossary_dynamic::DynamicEntry {
            v: 1,
            term: "zephyr".to_owned(),
            norm: vibe_talk::glossary_dynamic::normalize("zephyr"),
            definition: "the in-memory cache for runners".to_owned(),
            source: Some(vibe_talk::glossary_dynamic::GlossarySource::Message {
                channel: WRITE_CHANNEL.to_owned(),
                message: defining.id.as_str().to_owned(),
                href: format!("?m={}", defining.id),
                label: "message".to_owned(),
            }),
            model: "test".to_owned(),
            created: "2026-09-20T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some(WRITE_CHANNEL.to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        },
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the learned row");
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
        asking_default: None,
    };
    daily.channels.insert(
        WRITE_CHANNEL.to_owned(),
        ChannelState {
            pending_question: Some(PendingQuestion {
                question_id: Some("999000111".to_owned()),
                asked_ms: base,
                terms: vec!["zephyr".to_owned()],
                key: format!("daily-glossary-0123456789abcdef-{base}"),
                posted: true,
                reply_to: None,
            }),
            asked_terms: vec!["zephyr".to_owned()],
            ..ChannelState::default()
        },
    );
    let path = dir.path().join("daily-summaries/state.json");
    save_state(&path, &daily).expect("seed the standing question");
    *backend.watch_state.lock().expect("watch") = Some(path.clone());
    let model = Arc::new(RecordingModel {
        fake: summarizer.clone(),
        path: path.clone(),
        states: Mutex::new(Vec::new()),
    });
    state.catchup_summarizer = Some(model.clone());
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n- Moonbase"
            .to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));

    // Inside the summary model call, pending and the warm-up already stand
    // on disk, and the term a learned row settled charged nothing.
    let at_model = model.states.lock().expect("states");
    let held = &at_model[0].channels[WRITE_CHANNEL];
    assert_eq!(held.calibration.pending.term_budget_used, 0);
    assert_eq!(held.calibration.pending.extractions, 0);
    assert_eq!(held.calibration.pending.settled, vec!["zephyr".to_owned()]);
    let warmup = held
        .calibration
        .warmup
        .as_ref()
        .expect("the warm-up reached disk before the model ran");
    assert!(
        warmup.kept.iter().any(|term| term.term == "zephyr"),
        "{warmup:?}"
    );
    drop(at_model);

    // Inside the posts, the summarised day, the batch intent and the
    // learning that produced it stand together. The root goes first,
    // with the intent already on disk; by the envelope, the thread and
    // the exact split stand there too, so a crash between them retries
    // the same bytes under the same keys.
    let at_post = backend.states_at_post.lock().expect("states");
    assert_eq!(at_post.len(), 2, "the weekly root, then the envelope");
    let held = &at_post[0].channels[WRITE_CHANNEL];
    assert_eq!(held.outcome, "summarised");
    let intent = held.pending_requests.first().expect("the intent stands");
    assert_eq!(intent.terms[0].term, "Moonbase");
    assert!(intent.thread_id.is_none() && intent.posts.is_empty());
    let at_envelope = &at_post[1].channels[WRITE_CHANNEL];
    let split = at_envelope
        .pending_requests
        .first()
        .expect("the split stands");
    assert!(split.thread_id.is_some());
    assert_eq!(split.posts.len(), 1);
    assert!(
        !split.posts[0].posted,
        "the envelope rides ahead of its own post"
    );
    let learning = held
        .calibration
        .learning
        .as_ref()
        .expect("learning reached disk before the question posted");
    assert!(learning.unknowns_reported);
    assert_eq!(learning.term_budget_used, 1);
    assert_eq!(learning.spend.model_calls, 1, "{learning:?}");
    assert_eq!(learning.outcomes.len(), 1);
    assert_eq!(learning.outcomes[0].term, "Moonbase");
    assert_eq!(
        learning.outcomes[0].outcome,
        vibe_talk::understanding::TermOutcome::NotFound
    );
    assert_eq!(learning.question_terms, vec!["Moonbase".to_owned()]);
    assert!(!learning.question_posted);
    drop(at_post);

    // The post's own save carries the provider's answer into the receipt.
    let filed = load_state(&path).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    assert!(held.pending_requests.first().is_some_and(|q| q.posted()));
    let learning = held.calibration.learning.as_ref().expect("learning ran");
    assert!(learning.question_posted, "{learning:?}");
    assert_eq!(held.calibration.pending.settled, vec!["zephyr".to_owned()]);
}

/// A malformed or missing unknown-terms heading is no data, and the
/// receipt says so instead of filing the empty learning a reported None
/// carries (`#3461` cold review).
#[tokio::test]
async fn malformed_and_missing_unknown_headings_read_as_not_reported() {
    let base = base_ms();
    let until = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![message_at(
        base + 3_600_000,
        "agent",
        "Search now finds bookmarked passages by their words.",
    )]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    let path = dir.path().join("daily-summaries/state.json");
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nNothing blocked the feature.\n\n\
         ## Terms I didn't understand\nMoonbase, probably, and maybe zephyr"
            .to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let filed = load_state(&path).expect("state");
    let learning = filed.channels[WRITE_CHANNEL]
        .calibration
        .learning
        .as_ref()
        .expect("learning ran");
    assert!(
        !learning.unknowns_reported,
        "a garbage section isn't a None"
    );
    assert!(learning.outcomes.is_empty());

    backend.add(vec![message_at(
        until + 3_600_000,
        "agent",
        "Bookmarks now follow a reader between their phone and their desk.",
    )]);
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nBookmarks follow a reader between devices.\n\n\
         ## Ops and infrastructure\n\nNothing blocked the feature."
            .to_owned(),
    ]);
    let report = run_pass(&state, until + DAY).await.expect("next day");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let filed = load_state(&path).expect("state");
    let learning = filed.channels[WRITE_CHANNEL]
        .calibration
        .learning
        .as_ref()
        .expect("learning ran");
    assert!(!learning.unknowns_reported, "no heading is no data");
    assert!(learning.outcomes.is_empty());
}

// --- `#3467`: Daily never ingests infrastructure, extraction still learns ----
//
// The same hard rules as the catchup fixtures. The copy fills through
// `ops::timeline`, which records nothing, and a title-only case asserts
// the store empty first. Where the poster recorded its weekly thread, the
// record goes through `record_system_thread`, because that's the producer
// shape rather than a classification assembled in a fixture. Accounts stay
// distinct: `bot` is vibe-talk's own identity, `agent` is the configured
// coding agent who may answer, Ada does ordinary work, and `owner` owns it.

const WEEKLY: &str = "weekly-definitions";
/// One hour in milliseconds.
pub(crate) const HOUR: i64 = 3_600_000;

/// The test configuration with the coding agent named in the legacy
/// `[discord]` section, where the provider actually reads it.
fn system_config() -> String {
    testing::config_toml().replacen(
        "[discord]\n",
        "[discord]\ncoding_agent_user_ids = [\"agent\"]\n",
        1,
    )
}

/// One fixture message whose name and bot flag agree with its account.
fn said_at(ms: i64, author_id: &str, content: &str) -> Message {
    let mut held = message_at(ms, author_id, content);
    held.author = match author_id {
        "bot" => "vibe-talk".to_owned(),
        "agent" => "coding agent".to_owned(),
        "owner" => "Reader".to_owned(),
        _ => "Ada".to_owned(),
    };
    held.author_is_bot = matches!(author_id, "bot" | "agent");
    held
}

/// `held` standing in `thread`, naming `root` as its root the way both
/// providers' replies do. The root carries its own id there too, so a
/// reply and its root join from either half the copy holds.
fn in_thread(mut held: Message, thread: &str, is_root: bool, root: &MessageId) -> Message {
    held.thread = Some(vibe_talk::threads::MessageThread {
        class: None,
        system: None,
        hue: None,
        display_name: None,
        summary: None,
        id: thread.to_owned(),
        root_message_id: Some(root.clone()),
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
    });
    held
}

/// Fill Main and the weekly thread, as page reads would.
async fn fill_weekly(state: &vibe_talk::state::AppState) {
    fill_view(state, TimelineView::Main, None).await;
    fill_view(state, TimelineView::Thread, Some(WEEKLY)).await;
}

/// The store holds no system row: the fill recorded nothing.
async fn assert_no_system_rows(state: &vibe_talk::state::AppState) {
    let rows = state
        .store
        .system_threads(&ChannelId(WRITE_CHANNEL.to_owned()))
        .await
        .expect("system rows");
    assert!(rows.is_empty(), "the fill classed something: {rows:?}");
}

/// Every one of `messages` really reached the copy, words and all. An
/// empty day means nothing without this control beside it.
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

/// The definition this run learned for `term`, and the message it cites.
fn learned_source(state: &vibe_talk::state::AppState, term: &str) -> (String, String) {
    let entries = vibe_talk::glossary_resolver::learned_entries(state);
    let entry = entries
        .iter()
        .find(|entry| entry.term == term)
        .unwrap_or_else(|| panic!("nothing learned {term}: {entries:?}"));
    let source = match &entry.source {
        Some(vibe_talk::glossary_dynamic::GlossarySource::Message { message, .. }) => {
            message.clone()
        }
        other => panic!("the learned row doesn't cite a message: {other:?}"),
    };
    (entry.definition.clone(), source)
}

/// Seed one posted pending question, the way a crash or yesterday's run
/// leaves it on disk.
fn seed_pending(dir: &testing::TempDir, question_id: &MessageId, asked_ms: i64, terms: &[&str]) {
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
        asking_default: None,
    };
    daily.channels.insert(
        WRITE_CHANNEL.to_owned(),
        ChannelState {
            pending_question: Some(PendingQuestion {
                question_id: Some(question_id.as_str().to_owned()),
                asked_ms,
                terms: terms.iter().map(|term| (*term).to_owned()).collect(),
                key: format!("daily-glossary-0123456789abcdef-{asked_ms}"),
                posted: true,
                reply_to: None,
            }),
            asked_terms: terms.iter().map(|term| term.to_lowercase()).collect(),
            ..ChannelState::default()
        },
    );
    save_state(&dir.path().join("daily-summaries/state.json"), &daily)
        .expect("seed the standing question");
}

#[tokio::test]
async fn a_day_of_only_a_definition_exchange_is_empty_not_quiet_unproven() {
    // `#3467`, the acceptance case. The cache demonstrably held the
    // period, so calling it quiet-unproven would blame ingest for a gate
    // working as intended. The exchange's next request stands the day
    // after, because a record that counted it would be claiming
    // infrastructure from outside the period it measured.
    let base = base_ms();
    let until = base + DAY;
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let root = said_at(base + HOUR, "bot", &title);
    let root_id = root.id.clone();
    let weekly = vec![
        in_thread(root, WEEKLY, true, &root_id),
        in_thread(
            said_at(
                base + 2 * HOUR,
                "bot",
                "Definition request ENVELOPE-MARKER: what does moonbase mean here?",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
        in_thread(
            said_at(
                base + 3 * HOUR,
                "agent",
                "Definition answer ANSWER-MARKER: moonbase is the nightly cache sweep.",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
        in_thread(
            said_at(
                until + HOUR,
                "bot",
                "Definition request TOMORROW-MARKER: what does quiesce mean here?",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
    ];
    let outside = vec![
        said_at(base - HOUR, "ada", "ordinary work the day before"),
        said_at(until + 2 * HOUR, "ada", "ordinary work the day after"),
    ];
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(outside.clone());
    backend.add(weekly.clone());
    let (state, summarizer, dir) = cached_state_from(
        backend.clone(),
        &system_config(),
        &daily_config(true),
        base + 2 * DAY,
    )
    .await;
    fill_weekly(&state).await;
    assert_held(&state, &weekly).await;
    assert_held(&state, &outside).await;
    assert_no_system_rows(&state).await;

    // The fake answers an unscripted prompt happily, so an empty call list
    // is the assertion that matters: no summary, no extraction, no lookup.
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!(
        (
            report.due,
            report.summarised,
            report.empty,
            report.failed,
            report.quiet_unproven
        ),
        (1, 0, 1, 0, 0)
    );
    assert!(
        summarizer.prompt_calls().is_empty(),
        "a day of infrastructure spent a model call"
    );
    assert_eq!(backend.posts.lock().expect("posts").len(), 0);

    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    assert_eq!(held.outcome, "empty");
    assert!(held.failure.is_none(), "{held:?}");
    assert!(
        held.last_success_ms.is_some(),
        "an empty day still succeeds"
    );
    assert_eq!(held.messages, 0);
    assert_eq!(vibe_talk::http::daily::health(&state)["quiet_unproven"], 0);
    assert!(
        state
            .store
            .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
            .await
            .expect("record")
            .is_none(),
        "a summary was filed for a day nobody worked"
    );

    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 1);
    let metric = &records[0];
    assert_eq!(metric.outcome, "empty");
    let denominators = &metric.denominators;
    assert_eq!(
        denominators.system_hidden, 3,
        "root, envelope and answer, and not tomorrow's request"
    );
    assert_eq!(
        (
            denominators.period_messages_held,
            denominators.period_words_held,
            denominators.shown_messages,
            denominators.shown_words,
            denominators.candidates,
            denominators.noise_hidden,
        ),
        (0, 0, 0, 0, 0, 0),
        "infrastructure reached a denominator: {denominators:?}"
    );
    assert_eq!(metric.rates.grounded_of_candidates, None);
    assert_eq!(metric.rates.unknown_per_100_shown_messages, None);
}

#[tokio::test]
async fn extraction_reads_the_recorded_weekly_thread_and_the_day_never_sees_it() {
    // `#3467`, the load-bearing counter-case to every other exclusion.
    // A term search with system included would also return the envelope
    // that asked, and one without it would never find the answer, so
    // extraction reads the recorded thread explicitly. Three ordinary
    // usages stand between the question and the answer — enough to spend
    // every candidate a search would have offered — and another bot
    // envelope in the thread guesses at the term, because only a
    // configured coding agent may answer.
    let base = base_ms();
    let until = base + DAY;
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let root = said_at(base + HOUR, "bot", &title);
    let root_id = root.id.clone();
    let question = in_thread(
        said_at(
            base + 2 * HOUR,
            "bot",
            "Definition request ENVELOPE-MARKER: Moonbase came up in the daily summary. \
             What does Moonbase mean here?",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let other_envelope = in_thread(
        said_at(
            base + 3 * HOUR,
            "bot",
            "Definition request OTHER-ENVELOPE: Moonbase is the bot's own guess at a cache job.",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let answer = in_thread(
        said_at(
            base + 4 * HOUR,
            "agent",
            "Moonbase is the nightly job that sweeps regenerable caches from idle slots. \
             ANSWER-MARKER",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let tomorrow = in_thread(
        said_at(
            until + HOUR,
            "bot",
            "Definition request TOMORROW-MARKER: what does quiesce mean here?",
        ),
        WEEKLY,
        false,
        &root_id,
    );
    let weekly = vec![
        in_thread(root, WEEKLY, true, &root_id),
        question.clone(),
        other_envelope,
        answer.clone(),
        tomorrow,
    ];
    let decoys: Vec<Message> = [
        ("DECOY-ONE", 2 * HOUR + 1_800_000),
        ("DECOY-TWO", 2 * HOUR + 2_400_000),
        ("DECOY-THREE", 2 * HOUR + 3_000_000),
    ]
    .into_iter()
    .map(|(marker, at)| {
        said_at(
            base + at,
            "agent",
            &format!("Moonbase ran cleanly again {marker}, so the gate had room."),
        )
    })
    .collect();
    let product = said_at(
        base + 6 * HOUR,
        "agent",
        "Search now finds bookmarked passages by their words, and a reader can return to a \
         place they saved after a reload. Moonbase still owns the nightly cache sweep.",
    );
    let owners = said_at(
        base + 7 * HOUR,
        "owner",
        "Bookmarks were the point; I don't need the sweep mixed into that.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(weekly.clone());
    backend.add(decoys.clone());
    backend.add(vec![product.clone(), owners.clone()]);
    let (state, summarizer, dir) = cached_state_from(
        backend.clone(),
        &system_config(),
        &daily_config(true),
        base + 2 * DAY,
    )
    .await;
    fill_weekly(&state).await;
    assert_held(&state, &weekly).await;
    assert_held(&state, &decoys).await;
    assert_no_system_rows(&state).await;
    // The poster recorded the thread when it opened it. Recording after
    // the fill keeps the empty-store control honest without inventing a
    // second producer for the record.
    state
        .store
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
    seed_pending(&dir, &question.id, base + 2 * HOUR, &["Moonbase"]);

    summarizer.answer_prompts_with(vec![
        "{\"defined\":true,\"definition\":\"the nightly job that sweeps regenerable caches \
         from idle slots\"}"
            .to_owned(),
        format!(
            "## Product changes\n\nSearch can now find a bookmarked passage by its words [m:{}].\n\n\
             ## Ops and infrastructure\n\nThe nightly cache sweep ran cleanly, and nothing blocked \
             the feature.\n\n## Terms I didn't understand\n- None",
            product.id
        ),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(
        backend.posts.lock().expect("posts").len(),
        0,
        "no new question"
    );

    // One extraction call, then the summary. The extraction saw the answer
    // and nothing else that mentions the term.
    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let extraction = &calls[0].1;
    assert!(extraction.contains("ANSWER-MARKER"), "{extraction}");
    for marker in [
        "DECOY-ONE",
        "DECOY-TWO",
        "DECOY-THREE",
        "ENVELOPE-MARKER",
        "OTHER-ENVELOPE",
        "glossary definitions, week of",
    ] {
        assert!(!extraction.contains(marker), "{marker} reached extraction");
    }
    // The summary got what extraction learned, never where it learned it.
    // The decoys stand in its prompt because they're ordinary work, which
    // is also the control that the window wasn't simply empty.
    let summary_prompt = &calls[1].1;
    assert!(
        summary_prompt.contains("learned-glossary (unreviewed)"),
        "{summary_prompt}"
    );
    assert!(
        summary_prompt.contains("the nightly job that sweeps regenerable caches from idle slots"),
        "the warm-up doesn't carry the definition: {summary_prompt}"
    );
    assert!(summary_prompt.contains("DECOY-ONE"), "{summary_prompt}");
    assert!(
        summary_prompt.contains("bookmarked passages"),
        "{summary_prompt}"
    );
    for marker in [
        "ENVELOPE-MARKER",
        "OTHER-ENVELOPE",
        "ANSWER-MARKER",
        "TOMORROW-MARKER",
        "glossary definitions, week of",
    ] {
        assert!(
            !summary_prompt.contains(marker),
            "{marker} reached the summary"
        );
    }

    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &filed.channels[WRITE_CHANNEL];
    assert!(held.pending_question.is_none(), "{held:?}");
    assert_eq!(held.learned_terms, vec!["Moonbase".to_owned()]);
    let pending = &held.calibration.pending;
    assert_eq!(pending.term_budget_used, 1);
    assert_eq!(pending.extractions, 1);
    assert_eq!(pending.learned, vec!["Moonbase".to_owned()]);
    assert_eq!(pending.spend.model_calls, 1, "{pending:?}");
    assert_eq!(
        pending.spend.retrieval_searches, 0,
        "a recorded thread isn't found by searching: {pending:?}"
    );
    let (definition, source) = learned_source(&state, "Moonbase");
    assert_eq!(
        definition,
        "the nightly job that sweeps regenerable caches from idle slots"
    );
    assert_eq!(
        source,
        answer.id.as_str(),
        "the learned row cites another message"
    );

    // Four system messages stood in the period and tomorrow's request
    // didn't, in the saved window and the metric alike.
    let record = state
        .store
        .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
        .await
        .expect("record")
        .expect("a summary stands");
    let summary = record.current_summary.expect("daily summary");
    assert_eq!(summary.window.system_hidden, 4, "{summary:?}");
    assert_eq!(
        summary.window.count, 5,
        "three decoys, the product report, the owner"
    );
    for system in &weekly {
        assert!(
            !summary.covered_ids.contains(&system.id),
            "infrastructure in the covered set: {:?}",
            summary.covered_ids
        );
    }
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 1);
    let metric = &records[0];
    assert_eq!(metric.outcome, "summarised");
    assert_eq!(metric.denominators.system_hidden, 4);
    assert_eq!(metric.denominators.period_messages_held, 5);
    assert_eq!(metric.denominators.shown_messages, 5);
    assert_eq!(metric.views.learned_from_pending, 1);
}

#[tokio::test]
async fn a_question_outside_any_recorded_thread_never_learns_from_a_system_hit() {
    // `#3467`. Older questions stand in the channel itself, and those keep
    // the term search the ordinary tests above pin. What changes is what
    // the search may teach: the weekly thread's answer is earlier and
    // defines the term outright, so a fallback that accepted it would file
    // infrastructure as the source and never reach the ordinary reply.
    let base = base_ms();
    let until = base + DAY;
    let title = vibe_talk::system_threads::glossary_definition_title("2026-09-20");
    let root = said_at(base + HOUR, "bot", &title);
    let root_id = root.id.clone();
    let weekly = vec![
        in_thread(root, WEEKLY, true, &root_id),
        in_thread(
            said_at(
                base + 3 * HOUR,
                "agent",
                "Moonbase is a lunar scheduling robot for cache maintenance. \
                 SYSTEM-ANSWER-MARKER",
            ),
            WEEKLY,
            false,
            &root_id,
        ),
    ];
    let question = said_at(
        base + 2 * HOUR,
        "bot",
        "The daily Discuss summary couldn't define Moonbase. What does Moonbase mean here?",
    );
    let reply = said_at(
        base + 4 * HOUR,
        "agent",
        "Moonbase is the nightly job that sweeps regenerable caches from idle slots.",
    );
    let product = said_at(
        base + 6 * HOUR,
        "agent",
        "Search now finds bookmarked passages by their words. Moonbase ran cleanly before \
         the final cache check.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(weekly.clone());
    backend.add(vec![question.clone(), reply.clone(), product.clone()]);
    let (state, summarizer, dir) = cached_state_from(
        backend.clone(),
        &system_config(),
        &daily_config(true),
        base + 2 * DAY,
    )
    .await;
    fill_weekly(&state).await;
    assert_held(&state, &weekly).await;
    assert_no_system_rows(&state).await;
    seed_pending(&dir, &question.id, base + 2 * HOUR, &["Moonbase"]);

    summarizer.answer_prompts_with(vec![
        "{\"defined\":true,\"definition\":\"the nightly job that sweeps regenerable caches \
         from idle slots\"}"
            .to_owned(),
        "## Product changes\n\nSearch can now find a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly cache sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n- None"
            .to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));

    let calls = summarizer.prompt_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        !calls[0].1.contains("SYSTEM-ANSWER-MARKER"),
        "a system hit reached the extraction model: {}",
        calls[0].1
    );
    assert!(
        calls[0].1.contains("sweeps regenerable caches"),
        "{}",
        calls[0].1
    );
    assert!(
        !calls[1].1.contains("SYSTEM-ANSWER-MARKER")
            && !calls[1].1.contains("glossary definitions, week of"),
        "the day saw the weekly thread: {}",
        calls[1].1
    );
    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let pending = &filed.channels[WRITE_CHANNEL].calibration.pending;
    assert_eq!(pending.extractions, 1);
    assert!(
        pending.spend.retrieval_searches > 0,
        "this half is supposed to search: {pending:?}"
    );
    let (_, source) = learned_source(&state, "Moonbase");
    assert_eq!(source, reply.id.as_str());
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records[0].denominators.system_hidden, 2);
}

/// `#3455` fixtures: one daily run at a time, with the model scripted
/// for the summary and then for whatever learning or prose extraction
/// the fixture expects.
pub(crate) fn loop_config(terms: usize) -> String {
    format!(
        "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 50\n\
         daily_glossary_terms = {terms}\ndaily_ask_coding_agent = true\n\
         daily_definition_request_channels = [\"lead team\"]\n"
    )
}

/// A scripted summary whose unknown-terms list is `unknowns`, each
/// as its own `- ` bullet exactly as written.
pub(crate) fn summary_reporting(unknowns: &[&str]) -> String {
    let listed = if unknowns.is_empty() {
        "- None".to_owned()
    } else {
        unknowns
            .iter()
            .map(|term| format!("- {term}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly sweep ran cleanly.\n\n\
         ## Terms I didn't understand\n{listed}"
    )
}

/// A coding-agent message that uses `term` without defining it.
pub(crate) fn usage(ms: i64, term: &str) -> Message {
    message_at(
        ms,
        "agent",
        &format!(
            "{term} came up again while the lane waited on the cache, and {term} still \
             decides when the sweep may start. Nobody in the thread said what {term} owns, \
             which is why the summary kept tripping over {term} and the gate waited."
        ),
    )
}

/// One daily run ending at `until`, over `messages` the cache fills
/// first and `answers` the model gives in order.
pub(crate) async fn run_day(
    state: &vibe_talk::state::AppState,
    backend: &Arc<Backend>,
    summarizer: &Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    until: i64,
    messages: Vec<Message>,
    answers: Vec<String>,
) {
    *backend.next_ms.lock().expect("next") = until;
    backend.add(messages);
    fill(state).await;
    summarizer.answer_prompts_with(answers);
    let report = run_pass(state, until).await.expect("daily pass");
    assert_eq!(report.failed, 0, "{report:?}");
}

/// `count` model answers that define nothing.
pub(crate) fn nulls(count: usize) -> Vec<String> {
    vec!["{\"term\": null}".to_owned(); count]
}

fn fence_answer(correlation: &str, term: &str, verdict: &str, extra: &str) -> String {
    format!(
        "Here is what {term} means here.\n\n```vibe-talk-definition-response\n\
         {{\"schema\":\"vibe-talk-definition-response/v1\",\"correlation_id\":\"{correlation}\",\
         \"term\":\"{term}\",\"verdict\":\"{verdict}\"{extra},\
         \"scope\":{{\"channel_id\":\"{WRITE_CHANNEL}\"}},\"date\":\"2026-09-18\"}}\n```"
    )
}

fn defined_fence(correlation: &str, term: &str, definition: &str, dependencies: &[&str]) -> String {
    let deps = dependencies
        .iter()
        .map(|dep| format!("\"{dep}\""))
        .collect::<Vec<_>>()
        .join(",");
    fence_answer(
        correlation,
        term,
        "defined",
        &format!(
            ",\"definition\":\"{definition}\",\
             \"definition_site\":{{\"kind\":\"link\",\"href\":\"https://example.test/{}\",\"label\":\"site\"}},\
             \"dependencies\":[{deps}]",
            term.to_lowercase()
        ),
    )
}

/// Daily's filed record for the write channel.
pub(crate) fn held_state(dir: &testing::TempDir) -> ChannelState {
    load_state(&dir.path().join("daily-summaries/state.json"))
        .expect("state")
        .channels[WRITE_CHANNEL]
        .clone()
}

#[tokio::test]
async fn one_lazy_weekly_thread_carries_daily_batches_and_a_late_answer_counts() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.post_chars.lock().expect("cap") = Some(1_600);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;

    // A week where nothing dangles posts nothing at all.
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![message_at(
            base + HOUR,
            "agent",
            "Search landed and the gate passed.",
        )],
        vec![summary_reporting(&[])],
    )
    .await;
    assert!(
        backend.posted.lock().expect("posted").is_empty(),
        "lazy means lazy"
    );

    // Three terms the next day split at the provider's cap, in one
    // thread created for them.
    let tuesday = monday + DAY;
    let mut answers = vec![summary_reporting(&["moonbase", "zephyr", "quiesce"])];
    answers.extend(nulls(3));
    run_day(
        &state,
        &backend,
        &summarizer,
        tuesday,
        vec![
            usage(monday + HOUR, "moonbase"),
            usage(monday + 2 * HOUR, "zephyr"),
            usage(monday + 3 * HOUR, "quiesce"),
        ],
        answers,
    )
    .await;
    let posted = backend.posted.lock().expect("posted").clone();
    assert!(
        posted.len() >= 3,
        "a root and a split batch: {}",
        posted.len()
    );
    assert_eq!(
        posted[0].content,
        vibe_talk::system_threads::glossary_definition_title("2026-09-21")
    );
    let weekly = posted[0].id.as_str().to_owned();
    for post in &posted[1..] {
        assert_eq!(
            post.thread.as_ref().map(|t| t.id.as_str()),
            Some(weekly.as_str())
        );
        assert!(
            post.content.chars().count() <= 1_600,
            "{}",
            post.content.chars().count()
        );
        assert!(post.content.contains("vibe-talk-definition-request/v1"));
    }
    let held = held_state(&dir);
    assert_eq!(held.pending_requests.len(), 1);
    assert_eq!(held.pending_requests[0].posts.len(), posted.len() - 1);
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    let roots = posted.len();

    // Wednesday's batch joins the same thread without a second root,
    // while Tuesday's terms still stand unanswered.
    let wednesday = tuesday + DAY;
    let mut answers = vec![summary_reporting(&["splice"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        wednesday,
        vec![usage(tuesday + HOUR, "splice")],
        answers,
    )
    .await;
    let posted = backend.posted.lock().expect("posted").clone();
    assert_eq!(posted.len(), roots + 1, "one more envelope, no root");
    assert_eq!(
        posted
            .last()
            .expect("post")
            .thread
            .as_ref()
            .map(|t| t.id.as_str()),
        Some(weekly.as_str())
    );
    assert_eq!(held_state(&dir).pending_requests.len(), 2);

    // The next week opens its own thread for its own batch.
    let next_monday = monday + 7 * DAY;
    let mut answers = vec![summary_reporting(&["harbor"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        next_monday + DAY,
        vec![usage(next_monday + HOUR, "harbor")],
        answers,
    )
    .await;
    let posted = backend.posted.lock().expect("posted").clone();
    let new_root = posted[posted.len() - 2].clone();
    assert_eq!(
        new_root.content,
        vibe_talk::system_threads::glossary_definition_title("2026-09-28")
    );
    assert_ne!(new_root.id.as_str(), weekly);
    assert_eq!(held_state(&dir).pending_requests.len(), 3);

    // An answer that arrives in the old thread, a week late, counts.
    let answer = in_thread(
        message_at(
            next_monday + DAY + HOUR,
            "agent",
            &defined_fence(&correlation, "moonbase", "the nightly cache sweep", &[]),
        ),
        &weekly,
        false,
        &MessageId(weekly.clone()),
    );
    backend.add(vec![answer]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        next_monday + 2 * DAY,
        vec![message_at(
            next_monday + DAY + 2 * HOUR,
            "agent",
            "Search improved again.",
        )],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.learned_terms, vec!["moonbase".to_owned()], "{held:?}");
    assert!(
        held.pending_requests[0]
            .terms
            .iter()
            .all(|term| term.term != "moonbase"),
        "the late answer settled its term and left the rest standing"
    );
}

#[tokio::test]
async fn prose_needs_a_link_and_nothing_nags_forever() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 80 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase", "zephyr", "splice"])];
    answers.extend(nulls(3));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "zephyr"),
            usage(base + 3 * HOUR, "splice"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = |term: &str| {
        held.pending_requests[0]
            .terms
            .iter()
            .find(|held| held.term == term)
            .expect("term")
            .correlation_id
            .clone()
    };
    // Moonbase gets prose with a link, zephyr a not_a_term fence, and
    // splice an unknown fence. A second prose reply defines moonbase
    // again without any link, which mustn't be the one that files.
    let replies = vec![
        in_thread(
            message_at(
                monday + HOUR,
                "agent",
                "Moonbase is the nightly job that sweeps regenerable caches from idle slots. \
                 The code that does it is https://example.test/moonbase#L12 if you want it.",
            ),
            &weekly,
            false,
            &MessageId(weekly.clone()),
        ),
        in_thread(
            message_at(
                monday + 2 * HOUR,
                "agent",
                &fence_answer(&correlation("zephyr"), "zephyr", "not_a_term", ""),
            ),
            &weekly,
            false,
            &MessageId(weekly.clone()),
        ),
        in_thread(
            message_at(
                monday + 3 * HOUR,
                "agent",
                &fence_answer(&correlation("splice"), "splice", "unknown", ""),
            ),
            &weekly,
            false,
            &MessageId(weekly.clone()),
        ),
    ];
    backend.add(replies);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 4 * HOUR, "agent", "Search improved.")],
        vec![
            "{\"verdict\":\"defined\",\"definition\":\"the nightly job that sweeps regenerable \
             caches from idle slots\",\"source_url\":\"https://example.test/moonbase#L12\",\
             \"dependencies\":[]}"
                .to_owned(),
            summary_reporting(&[]),
        ],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.learned_terms, vec!["moonbase".to_owned()], "{held:?}");
    assert!(
        held.pending_requests.is_empty(),
        "every verdict settled its term"
    );
    let row = vibe_talk::glossary_resolver::learned_entries(&state)
        .into_iter()
        .find(|entry| entry.term == "moonbase")
        .expect("row");
    assert!(matches!(
        row.source,
        Some(vibe_talk::glossary_dynamic::GlossarySource::Link { .. })
    ));

    // The next day all three recur. Zephyr isn't a term and splice was
    // unknown yesterday, so neither is asked again yet; moonbase is
    // simply known now.
    let posts_before = backend.posted.lock().expect("posted").len();
    let mut answers = vec![summary_reporting(&["zephyr", "splice"])];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + 2 * DAY,
        vec![
            usage(monday + DAY + HOUR, "zephyr"),
            usage(monday + DAY + 2 * HOUR, "splice"),
        ],
        answers,
    )
    .await;
    assert_eq!(backend.posted.lock().expect("posted").len(), posts_before);
    let held = held_state(&dir);
    let unasked = &held
        .calibration
        .learning
        .as_ref()
        .expect("learning")
        .unasked;
    assert_eq!(unasked.len(), 2, "{unasked:?}");
    assert!(unasked.iter().any(|held| {
        held.term == "zephyr"
            && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::NotATerm
    }));
    assert!(unasked.iter().any(|held| {
        held.term == "splice"
            && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::ReaskTooSoon
    }));

    // A week later splice recurs again and gets its one more ask, with
    // the attempt count in the envelope. Zephyr still doesn't.
    let later = monday + 9 * DAY;
    let mut answers = vec![summary_reporting(&["zephyr", "splice"])];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        later,
        vec![
            usage(later - DAY + HOUR, "zephyr"),
            usage(later - DAY + 2 * HOUR, "splice"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.pending_requests.len(), 1, "{held:?}");
    assert_eq!(held.pending_requests[0].terms.len(), 1);
    assert_eq!(held.pending_requests[0].terms[0].term, "splice");
    assert_eq!(held.pending_requests[0].terms[0].attempt, 2);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    backend.add(vec![in_thread(
        message_at(
            later + HOUR,
            "agent",
            &fence_answer(&correlation, "splice", "unknown", ""),
        ),
        &weekly,
        false,
        &MessageId(weekly.clone()),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        later + DAY,
        vec![message_at(later + 2 * HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;

    // However often it recurs after that, splice has had its asks.
    let posts_before = backend.posted.lock().expect("posted").len();
    let much_later = later + 30 * DAY;
    let mut answers = vec![summary_reporting(&["splice"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        much_later,
        vec![usage(much_later - DAY + HOUR, "splice")],
        answers,
    )
    .await;
    assert_eq!(backend.posted.lock().expect("posted").len(), posts_before);
    let held = held_state(&dir);
    assert!(held
        .calibration
        .learning
        .as_ref()
        .expect("learning")
        .unasked
        .iter()
        .any(|held| {
            held.reason == vibe_talk::glossary_calibration::UnattemptedReason::AttemptLimit
        }));
}

#[tokio::test]
async fn a_definition_without_a_source_that_links_files_nothing() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    // A fence citing a file and line, which isn't a site a reader can
    // open, beside prose that cites nothing either.
    backend.add(vec![in_thread(
        message_at(
            monday + HOUR,
            "agent",
            &fence_answer(
                &correlation,
                "moonbase",
                "defined",
                ",\"definition\":\"the nightly cache sweep\",\
                 \"definition_site\":{\"kind\":\"link\",\"href\":\"src/moonbase.rs:12\"},\
                 \"dependencies\":[]",
            ),
        ),
        &weekly,
        false,
        &MessageId(weekly.clone()),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 2 * HOUR, "agent", "Search improved.")],
        vec![
            "{\"verdict\":\"defined\",\"definition\":\"the nightly cache sweep\",\
             \"source_url\":null,\"dependencies\":[]}"
                .to_owned(),
            summary_reporting(&[]),
        ],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.learned_terms.is_empty(), "{held:?}");
    assert_eq!(held.pending_requests.len(), 1, "the term still stands");
    assert!(vibe_talk::glossary_resolver::learned_entries(&state)
        .iter()
        .all(|entry| entry.term != "moonbase"));
}

#[tokio::test]
async fn reviewed_entries_win_and_dependencies_join_the_closure() {
    let base = base_ms();
    let monday = base + DAY;
    let files = testing::TempDir::new("daily-reviewed");
    let glossary = files.path().join("team.md");
    std::fs::write(&glossary, "# team\n\n- **gate**: the validation run.\n").expect("glossary");
    let config = format!(
        "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 50\n\
         daily_glossary_terms = 10\ndaily_ask_coding_agent = true\n\
         daily_definition_request_channels = [\"lead team\"]\n\
         catchup_warmup_files = [\"{}\"]\n",
        glossary.display()
    );
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) = cached_state_at(backend.clone(), &config, base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase", "harbor"])];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "harbor"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = |term: &str| {
        held.pending_requests[0]
            .terms
            .iter()
            .find(|held| held.term == term)
            .expect("term")
            .correlation_id
            .clone()
    };
    backend.add(vec![
        in_thread(
            message_at(
                monday + HOUR,
                "agent",
                &defined_fence(
                    &correlation("moonbase"),
                    "moonbase",
                    "the nightly cache sweep",
                    &["gate"],
                ),
            ),
            &weekly,
            false,
            &MessageId(weekly.clone()),
        ),
        in_thread(
            message_at(
                monday + 2 * HOUR,
                "agent",
                &defined_fence(&correlation("harbor"), "harbor", "a machine gloss", &[]),
            ),
            &weekly,
            false,
            &MessageId(weekly.clone()),
        ),
    ]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    // A person reviews harbor while its answer is in flight.
    std::fs::write(
        &glossary,
        "# team\n\n- **gate**: the validation run.\n- **harbor**: the reviewed meaning.\n",
    )
    .expect("glossary");
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(
            monday + 3 * HOUR,
            "agent",
            "Moonbase ran cleanly this morning, and search finds bookmarked passages.",
        )],
        vec![summary_reporting(&[])],
    )
    .await;
    let entries = vibe_talk::glossary_resolver::learned_entries(&state);
    assert!(
        entries.iter().all(|entry| entry.term != "harbor"),
        "a machine gloss never shadows a reviewed entry: {entries:?}"
    );
    assert!(entries.iter().any(|entry| entry.term == "moonbase"));
    // `#3456`: losing the race doesn't discard the agent's answer. It
    // stands as a proposal a person decides, with its site, and no
    // meaning anywhere carries it.
    let proposals = vibe_talk::glossary_history::load_history(dir.path()).pending_proposals();
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert_eq!(proposals[0].term, "harbor");
    assert_eq!(proposals[0].definition.as_deref(), Some("a machine gloss"));
    assert!(proposals[0].requires_person);
    assert!(proposals[0].site.is_some() && !proposals[0].citations.is_empty());
    let held = held_state(&dir);
    assert!(held.pending_requests.is_empty(), "{held:?}");
    // The window used moonbase alone. Gate arrives anyway, because the
    // answer named it and a closure arrives whole or not at all.
    let warmup = held.calibration.warmup.as_ref().expect("warm-up");
    let gate = warmup
        .kept
        .iter()
        .find(|term| term.term == "gate")
        .unwrap_or_else(|| panic!("the dependency didn't join the closure: {warmup:?}"));
    assert_eq!(
        gate.occurrences, 0,
        "the closure pulled it in, not the window"
    );
    assert!(warmup.kept.iter().any(|term| term.term == "moonbase"));
}

#[tokio::test]
async fn enabling_daily_enables_the_cycle_only_on_a_fresh_deployment() {
    let base = base_ms();
    let monday = base + DAY;
    // No daily_ask_coding_agent key at all.
    let config = "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 50\n\
                  daily_glossary_terms = 10\n\
                  daily_definition_request_channels = [\"lead team\"]\n";
    for existing in [false, true] {
        let backend = Arc::new(Backend::default());
        let (state, summarizer, dir) =
            cached_state_at(backend.clone(), config, base + 40 * DAY).await;
        if existing {
            // Daily state an older build wrote: no asking default in it,
            // because that build had no such fact to record.
            save_state(
                &dir.path().join("daily-summaries/state.json"),
                &DailyState {
                    v: 1,
                    channels: std::collections::BTreeMap::new(),
                    asking_default: None,
                },
            )
            .expect("existing state");
        }
        let mut answers = vec![summary_reporting(&["moonbase"])];
        answers.extend(nulls(1));
        run_day(
            &state,
            &backend,
            &summarizer,
            monday,
            vec![usage(base + HOUR, "moonbase")],
            answers,
        )
        .await;
        let posts = backend.posted.lock().expect("posted").len();
        let held = held_state(&dir);
        if existing {
            assert_eq!(
                posts, 0,
                "an upgrade mustn't start posting on a live instance"
            );
            assert!(held.pending_requests.is_empty());
            assert!(held
                .calibration
                .learning
                .as_ref()
                .expect("learning")
                .unasked
                .iter()
                .any(|held| {
                    held.reason
                        == vibe_talk::glossary_calibration::UnattemptedReason::AskingDisabled
                }));
        } else {
            assert_eq!(posts, 2, "a fresh deployment asks without a second opt-in");
            assert_eq!(held.pending_requests.len(), 1);
            // And the state file says which default it began under, so
            // tomorrow's run doesn't read itself as an old deployment.
            let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
            assert_eq!(daily.asking_default, Some(true));
        }
    }
}

#[tokio::test]
async fn no_writable_channel_or_classable_thread_means_no_request_and_a_reason() {
    let base = base_ms();
    let monday = base + DAY;
    for (name, base_config, reason) in [
        (
            "read-only",
            testing::config_toml().replace(
                "label = \"lead team\"\nwritable = true",
                "label = \"lead team\"\nwritable = false",
            ),
            vibe_talk::glossary_calibration::UnattemptedReason::ChannelNotWritable,
        ),
        (
            "threads off",
            testing::config_toml().replacen("[discord]\n", "[discord]\nthread_api = \"off\"\n", 1),
            vibe_talk::glossary_calibration::UnattemptedReason::ThreadNotClassable,
        ),
    ] {
        let backend = Arc::new(Backend::default());
        let (state, summarizer, dir) = cached_state_from(
            backend.clone(),
            &base_config,
            &loop_config(10),
            base + 40 * DAY,
        )
        .await;
        let mut answers = vec![summary_reporting(&["moonbase"])];
        answers.extend(nulls(1));
        run_day(
            &state,
            &backend,
            &summarizer,
            monday,
            vec![usage(base + HOUR, "moonbase")],
            answers,
        )
        .await;
        assert!(
            backend.posted.lock().expect("posted").is_empty(),
            "{name}: nothing may post"
        );
        let held = held_state(&dir);
        assert!(held.pending_requests.is_empty(), "{name}");
        let unasked = &held
            .calibration
            .learning
            .as_ref()
            .expect("learning")
            .unasked;
        assert_eq!(unasked.len(), 1, "{name}: {unasked:?}");
        assert_eq!(unasked[0].reason, reason, "{name}");
    }
}

// `#3455` cold-review fixtures. Each one stages the failure the happy
// path couldn't see: a cap the default actually uses, a provider that
// refuses mid-batch, a cap that shrank, and the rest of the loop's
// bounds.

fn attempt_of(held: &ChannelState, term: &str) -> vibe_talk::definition_requests::TermAttempt {
    held.definition_attempts
        .iter()
        .find(|held| held.normalized == term)
        .unwrap_or_else(|| panic!("no attempt record for {term}"))
        .clone()
}

fn reply_in(thread: &str, message: Message) -> Message {
    in_thread(message, thread, false, &MessageId(thread.to_owned()))
}

#[tokio::test]
async fn an_unanswered_batch_at_the_default_cap_doesnt_stall_learning() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(3), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase", "zephyr", "splice"])];
    answers.extend(nulls(3));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "zephyr"),
            usage(base + 3 * HOUR, "splice"),
        ],
        answers,
    )
    .await;
    assert_eq!(held_state(&dir).pending_requests.len(), 1);

    // Nobody answered by Tuesday. The fence scans are free, so
    // learning still holds its whole cap and today's terms are asked
    // rather than reading Capped for the next 27 days.
    let tuesday = monday + DAY;
    let mut answers = vec![summary_reporting(&["harbor", "quiesce", "ledger"])];
    answers.extend(nulls(3));
    run_day(
        &state,
        &backend,
        &summarizer,
        tuesday,
        vec![
            usage(monday + HOUR, "harbor"),
            usage(monday + 2 * HOUR, "quiesce"),
            usage(monday + 3 * HOUR, "ledger"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.calibration.pending.term_budget_used, 0, "{held:?}");
    assert_eq!(held.calibration.pending.extractions, 3);
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert_eq!(learning.term_budget_used, 3, "{learning:?}");
    assert!(learning.unattempted.is_empty(), "{learning:?}");
    assert_eq!(learning.question_terms.len(), 3, "{learning:?}");
    assert_eq!(held.pending_requests.len(), 2);
    let weekly = held.pending_requests[1].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[1].terms[0].correlation_id.clone();
    let later_term = held.pending_requests[1].terms[0].term.clone();

    // Only the later batch gets an answer, and it counts while the
    // first batch still stands in front of it.
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            tuesday + HOUR,
            "agent",
            &defined_fence(&correlation, &later_term, "the place lanes wait", &[]),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        tuesday + DAY,
        vec![message_at(tuesday + 2 * HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.learned_terms, vec![later_term], "{held:?}");
    assert_eq!(held.pending_requests.len(), 2, "the first batch stands");
    assert_eq!(held.pending_requests[0].terms.len(), 3);
}

#[tokio::test]
async fn a_partial_batch_reads_what_landed_and_reports_what_didnt() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.post_chars.lock().expect("cap") = Some(1_300);
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(1);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase", "zephyr"])];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "zephyr"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.pending_requests[0].posts.len(), 2, "{held:?}");
    assert!(held.pending_requests[0].posts[0].posted);
    assert!(!held.pending_requests[0].posts[1].posted);
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert_eq!(learning.requests_posted, 1, "{learning:?}");
    assert!(learning.question_posted);
    assert_eq!(learning.question_terms, vec!["moonbase".to_owned()]);
    assert_eq!(learning.unasked.len(), 1, "{learning:?}");
    assert_eq!(learning.unasked[0].term, "zephyr");
    assert_eq!(
        learning.unasked[0].reason,
        vibe_talk::glossary_calibration::UnattemptedReason::QuestionNotPosted
    );
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();

    // The envelope that landed gets its answer read while the other
    // still can't post.
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + HOUR,
            "agent",
            &defined_fence(&correlation, "moonbase", "the nightly cache sweep", &[]),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 2 * HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.learned_terms, vec!["moonbase".to_owned()], "{held:?}");
    assert_eq!(held.pending_requests[0].terms.len(), 1);
    assert_eq!(held.pending_requests[0].terms[0].term, "zephyr");
    assert!(held.calibration.pending.unattempted.iter().any(|held| {
        held.term == "zephyr"
            && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::QuestionNotPosted
    }));
}

#[tokio::test]
async fn an_unposted_batch_expires_refunded_and_a_shrunk_cap_posts_no_fragments() {
    // A provider that's down for a week doesn't spend a term's ask.
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    assert_eq!(attempt_of(&held_state(&dir), "moonbase").attempts, 1);
    let later = monday + 8 * DAY;
    run_day(
        &state,
        &backend,
        &summarizer,
        later,
        vec![message_at(later - DAY + HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.pending_requests.is_empty(), "{held:?}");
    assert_eq!(
        attempt_of(&held, "moonbase").attempts,
        0,
        "the agent never saw it"
    );
    assert!(held.calibration.pending.unattempted.iter().any(|held| {
        held.term == "moonbase"
            && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::QuestionExpired
    }));

    // And a cap that shrank under a standing envelope defers it whole.
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let posts_before = backend.posted.lock().expect("posted").len();
    *backend.fail_thread_posts_after.lock().expect("failures") = None;
    *backend.post_chars.lock().expect("cap") = Some(600);
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    assert_eq!(
        backend.posted.lock().expect("posted").len(),
        posts_before,
        "no fragments stand in the thread"
    );
    let held = held_state(&dir);
    assert_eq!(held.pending_requests[0].terms.len(), 1, "it still stands");
    assert!(!held.pending_requests[0].posts[0].posted);
    assert!(held.calibration.pending.unattempted.iter().any(|held| {
        held.term == "moonbase"
            && held.reason == vibe_talk::glossary_calibration::UnattemptedReason::EnvelopeTooLarge
    }));
}

#[tokio::test]
async fn the_envelope_budget_spans_backlog_and_today_oldest_first() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    *backend.post_chars.lock().expect("cap") = Some(1_300);
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let config = format!(
        "{}daily_definition_request_envelopes = 2\n",
        loop_config(10)
    );
    let (state, summarizer, dir) = cached_state_at(backend.clone(), &config, base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase", "zephyr"])];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![
            usage(base + HOUR, "moonbase"),
            usage(base + 2 * HOUR, "zephyr"),
        ],
        answers,
    )
    .await;
    assert_eq!(held_state(&dir).pending_requests[0].posts.len(), 2);

    // The provider recovers on a day with a new term too. The backlog
    // spends both envelopes, and today's batch stands for tomorrow
    // instead of meeting the bridge's daily cap as a refusal.
    *backend.fail_thread_posts_after.lock().expect("failures") = None;
    let mut answers = vec![summary_reporting(&["harbor"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![usage(monday + HOUR, "harbor")],
        answers,
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(held.calibration.pending.requests_posted, 2, "{held:?}");
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert_eq!(learning.requests_posted, 0, "{learning:?}");
    assert!(!learning.question_posted);
    assert!(learning.question_terms.is_empty(), "{learning:?}");
    assert_eq!(learning.unasked.len(), 1, "{learning:?}");
    assert_eq!(
        learning.unasked[0].reason,
        vibe_talk::glossary_calibration::UnattemptedReason::BridgeDailyCap
    );
    assert_eq!(held.pending_requests.len(), 2, "today's batch stands");
    assert!(
        held.pending_requests[0].posted(),
        "oldest first: the backlog is in"
    );
}

#[tokio::test]
async fn a_week_whose_only_term_is_too_large_gets_no_root() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    *backend.post_chars.lock().expect("cap") = Some(500);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        base + DAY,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    assert!(
        backend.posted.lock().expect("posted").is_empty(),
        "the probe split settled it before the root"
    );
    let held = held_state(&dir);
    assert!(held.pending_requests.is_empty(), "{held:?}");
    assert_eq!(attempt_of(&held, "moonbase").attempts, 0);
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert!(learning.unasked.iter().any(|held| {
        held.reason == vibe_talk::glossary_calibration::UnattemptedReason::EnvelopeTooLarge
    }));
}

#[tokio::test]
async fn tabbed_and_backticked_terms_post_envelopes_the_bridge_admits() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let summary = "## Product changes\n\nSearch finds a bookmarked passage.\n\n\
                   ## Ops and infrastructure\n\nThe sweep ran cleanly.\n\n\
                   ## Terms I didn't understand\n- gate\tlease\n- `moonbase `\n- zephyr\u{7}lane"
        .to_owned();
    let mut answers = vec![summary];
    answers.extend(nulls(2));
    run_day(
        &state,
        &backend,
        &summarizer,
        base + DAY,
        vec![
            usage(base + HOUR, "gate lease"),
            usage(base + 2 * HOUR, "moonbase"),
        ],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let terms: Vec<&str> = held.pending_requests[0]
        .terms
        .iter()
        .map(|term| term.term.as_str())
        .collect();
    assert_eq!(terms, ["gate lease", "moonbase"], "{held:?}");
    for post in &held.pending_requests[0].posts {
        assert!(post.posted);
        assert!(
            post.envelope.bridge_admits(),
            "{}",
            post.envelope.render_post()
        );
    }
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert!(
        learning
            .outcomes
            .iter()
            .any(|held| held.outcome == vibe_talk::understanding::TermOutcome::Ineligible),
        "the control character reads as ineligible: {learning:?}"
    );
}

#[tokio::test]
async fn evidence_from_another_channel_reaches_the_model_and_not_the_thread() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    let mut other = message_at(
        base - 2 * HOUR,
        "agent",
        "Moonbase means the nightly cache sweep OTHER-CHANNEL-MARKER runs \
         before the first gate of the day.",
    );
    other.channel_id = ChannelId(testing::READ_CHANNEL.to_owned());
    let other_id = other.id.as_str().to_owned();
    backend.add(vec![other]);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    fill_channel(&state, testing::READ_CHANNEL, TimelineView::Flat, None).await;
    // `#3463`: the model chooses the foreign definition anyway. Code
    // turns it away, so Daily asks its own coding agent rather than
    // learning another team's meaning.
    let answers = vec![
        summary_reporting(&["moonbase"]),
        format!(
            "{{\"term\":\"moonbase\",\"definition\":\"the nightly cache sweep\",\
             \"source_kind\":\"message\",\"source_id\":\"{other_id}\"}}"
        ),
    ];
    run_day(
        &state,
        &backend,
        &summarizer,
        base + DAY,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let calls = summarizer.prompt_calls();
    assert!(
        calls
            .iter()
            .any(|(_, prompt)| prompt.contains("OTHER-CHANNEL-MARKER")),
        "retrieval still crosses channels for the model: {calls:?}"
    );
    let held = held_state(&dir);
    for post in &held.pending_requests[0].posts {
        assert!(
            !post.envelope.render_post().contains("OTHER-CHANNEL-MARKER"),
            "another channel's excerpt reached the weekly thread"
        );
        for term in &post.envelope.terms {
            assert!(term
                .sources
                .iter()
                .all(|source| source.channel_id == WRITE_CHANNEL));
        }
    }
    assert!(backend
        .posts
        .lock()
        .expect("posts")
        .iter()
        .all(|post| !post.contains("OTHER-CHANNEL-MARKER")));
    assert!(
        vibe_talk::glossary_dynamic::load_entries(dir.path()).is_empty(),
        "another channel's definition landed in this glossary"
    );
    let asked: Vec<&str> = held.pending_requests[0]
        .terms
        .iter()
        .map(|term| term.term.as_str())
        .collect();
    assert_eq!(asked, ["moonbase"], "Daily should ask its own agent");
}

/// `#3463` review fix: Daily's more expensive form of the same
/// finding. This channel had already defined moonbase, the model
/// chose the foreign definition anyway, and Daily spent a definition
/// request on a term its own evidence defined. The seed's one bounded
/// retry learns it instead, so nothing posts and no foreign excerpt
/// reaches a thread.
#[tokio::test]
async fn a_locally_defined_term_is_learned_rather_than_asked_about() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    let mut other = message_at(
        base - 2 * HOUR,
        "agent",
        "Moonbase means the nightly cache sweep OTHER-CHANNEL-MARKER runs \
         before the first gate of the day.",
    );
    other.channel_id = ChannelId(testing::READ_CHANNEL.to_owned());
    let other_id = other.id.as_str().to_owned();
    let local = message_at(
        base - HOUR,
        "agent",
        "Moonbase means the local cache sweep this channel runs each night.",
    );
    let local_id = local.id.as_str().to_owned();
    backend.add(vec![other, local]);
    let (mut state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    // Counted searches decide this, never a clock on a hot host.
    state.glossary_time_budget_ms = u64::MAX;
    fill_channel(&state, testing::READ_CHANNEL, TimelineView::Flat, None).await;
    fill(&state).await;
    let answers = vec![
        summary_reporting(&["moonbase"]),
        format!(
            "{{\"term\":\"moonbase\",\"definition\":\"the nightly cache sweep\",\
             \"source_kind\":\"message\",\"source_id\":\"{other_id}\"}}"
        ),
        format!(
            "{{\"term\":\"moonbase\",\"definition\":\"the local cache sweep this \
             channel runs each night\",\"source_kind\":\"message\",\
             \"source_id\":\"{local_id}\"}}"
        ),
        // A repair answer, where the pass asks for one; unused otherwise.
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nMoonbase, the local cache sweep this channel \
         runs each night, ran cleanly."
            .to_owned(),
    ];
    run_day(
        &state,
        &backend,
        &summarizer,
        base + DAY,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;

    let lookups: Vec<String> = summarizer
        .prompt_calls()
        .into_iter()
        .map(|(_, prompt)| prompt)
        .filter(|prompt| prompt.contains("Selected words: moonbase"))
        .collect();
    assert_eq!(
        lookups.len(),
        2,
        "one first attempt and one retry: {lookups:?}"
    );
    assert!(
        lookups[0].contains("OTHER-CHANNEL-MARKER"),
        "{}",
        lookups[0]
    );
    assert!(
        !lookups[1].contains("OTHER-CHANNEL-MARKER")
            && !lookups[1].contains("scope=another_channel"),
        "the retry saw eligible sources alone: {}",
        lookups[1]
    );
    let held = held_state(&dir);
    assert_eq!(held.learned_terms, ["moonbase"], "{held:?}");
    assert!(
        held.pending_requests.is_empty(),
        "Daily asked about a term its own channel defined: {held:?}"
    );
    assert!(
        backend.posts.lock().expect("posts").is_empty(),
        "nothing should post at all"
    );
    assert!(backend
        .posted
        .lock()
        .expect("posted")
        .iter()
        .all(|post| !post.content.contains("OTHER-CHANNEL-MARKER")));
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert_eq!(
        learning.spend.model_calls, 2,
        "the receipt reports the true total, retry included: {learning:?}"
    );
    let learned = vibe_talk::glossary_dynamic::load_entries(dir.path());
    assert_eq!(learned.len(), 1, "{learned:?}");
    assert_eq!(
        learned[0].definition,
        "the local cache sweep this channel runs each night"
    );
    assert!(
        matches!(
            &learned[0].source,
            Some(vibe_talk::glossary_dynamic::GlossarySource::Message { channel, message, .. })
                if channel == WRITE_CHANNEL && message == &local_id
        ),
        "{learned:?}"
    );
    let records = vibe_talk::glossary_lookup_log::read_records(dir.path());
    assert!(
        records
            .iter()
            .any(|record| record.scope_retry && record.outcome == "found"),
        "the log names the retry: {records:?}"
    );
}

#[tokio::test]
async fn a_crash_retry_adopts_the_envelope_and_learns_its_answer() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    let original = held.pending_requests[0].posts[0].message_id.clone();
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + HOUR,
            "agent",
            &defined_fence(&correlation, "moonbase", "the nightly cache sweep", &[]),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    // Every save after the envelope landed failed, and the post keys
    // have long forgotten it. The state file is the only thing that
    // doesn't know the envelope is in the thread, and the ledger
    // charge rode in the saves that failed, so it's gone too.
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    let channel = daily.channels.get_mut(WRITE_CHANNEL).expect("channel");
    assert_eq!(channel.envelope_ledger["2026-09-21"], 1);
    channel.envelope_ledger.clear();
    let post = &mut channel.pending_requests[0].posts[0];
    post.posted = false;
    post.message_id = None;
    post.posted_ms = None;
    post.budget_charged = false;
    save_state(&path, &daily).expect("rewind the save");
    let posts_before = backend.posted.lock().expect("posted").len();
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 2 * HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    assert_eq!(
        backend.posted.lock().expect("posted").len(),
        posts_before,
        "no second copy went into the thread"
    );
    let held = held_state(&dir);
    assert_eq!(
        held.learned_terms,
        vec!["moonbase".to_owned()],
        "the answer to the first copy counts: {held:?}"
    );
    assert!(held.pending_requests.is_empty());
    assert!(original.is_some());
    assert_eq!(
        held.envelope_ledger.get("2026-09-22"),
        Some(&1),
        "the adopted copy charges the day the bridge may admit it: {held:?}"
    );
}

#[tokio::test]
async fn the_prose_fallback_reaches_the_fourth_candidate_and_files_no_verdict() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let weekly = held_state(&dir).pending_requests[0]
        .thread_id
        .clone()
        .expect("thread");
    let mut replies: Vec<Message> = (0..3)
        .map(|at| {
            reply_in(
                &weekly,
                message_at(
                    monday + (at + 1) * HOUR,
                    "agent",
                    &format!("Moonbase came up again in passing, note {at}."),
                ),
            )
        })
        .collect();
    replies.push(reply_in(
        &weekly,
        message_at(
            monday + 4 * HOUR,
            "agent",
            "Moonbase is the nightly job that sweeps regenerable caches from idle slots. \
             The code is https://example.test/moonbase#L12 if you want it.",
        ),
    ));
    backend.add(replies);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;

    // The model calls the first passing mention not_a_term. Prose
    // defines or it says nothing, so no terminal verdict stands, and
    // the three examined mentions don't come back tomorrow.
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 5 * HOUR, "agent", "Search improved.")],
        vec![
            "{\"verdict\":\"not_a_term\",\"definition\":null,\"source_url\":null,\"dependencies\":[]}".to_owned(),
            "{\"verdict\":\"none\"}".to_owned(),
            "{\"verdict\":\"none\"}".to_owned(),
            summary_reporting(&[]),
        ],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.learned_terms.is_empty(), "{held:?}");
    assert_eq!(held.pending_requests.len(), 1);
    assert_eq!(
        attempt_of(&held, "moonbase").verdict,
        None,
        "no terminal prose verdict"
    );
    assert_eq!(held.calibration.pending.term_budget_used, 1);

    run_day(
        &state,
        &backend,
        &summarizer,
        monday + 2 * DAY,
        vec![message_at(
            monday + DAY + HOUR,
            "agent",
            "Search improved again.",
        )],
        vec![
            "{\"verdict\":\"defined\",\"definition\":\"the nightly job that sweeps regenerable \
             caches from idle slots\",\"source_url\":\"https://example.test/moonbase#L12\",\
             \"dependencies\":[]}"
                .to_owned(),
            summary_reporting(&[]),
        ],
    )
    .await;
    assert_eq!(
        held_state(&dir).learned_terms,
        vec!["moonbase".to_owned()],
        "the fourth candidate got its turn"
    );
}

#[tokio::test]
async fn the_reask_gap_measures_from_the_answer() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 80 * DAY).await;
    let mut answers = vec![summary_reporting(&["splice"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "splice")],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    // Answered unknown on day 26 and read on day 27. Measuring from
    // the ask would re-ask it the next day, which is what the bound's
    // own comment promises won't happen.
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + 26 * DAY + HOUR,
            "agent",
            &fence_answer(&correlation, "splice", "unknown", ""),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + 27 * DAY,
        vec![message_at(
            monday + 26 * DAY + 2 * HOUR,
            "agent",
            "Search improved.",
        )],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.pending_requests.is_empty(), "{held:?}");
    assert_eq!(
        attempt_of(&held, "splice").last_answered_ms,
        Some(monday + 26 * DAY + HOUR)
    );
    let posts_before = backend.posted.lock().expect("posted").len();
    let mut answers = vec![summary_reporting(&["splice"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + 28 * DAY,
        vec![usage(monday + 27 * DAY + HOUR, "splice")],
        answers,
    )
    .await;
    assert_eq!(backend.posted.lock().expect("posted").len(), posts_before);
    let held = held_state(&dir);
    assert!(held
        .calibration
        .learning
        .as_ref()
        .expect("learning")
        .unasked
        .iter()
        .any(|held| {
            held.reason == vibe_talk::glossary_calibration::UnattemptedReason::ReaskTooSoon
        }));
}

#[tokio::test]
async fn a_prose_answer_given_on_day_two_survives_ten_days_down() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    let question = message_at(
        base + 2 * HOUR,
        "bot",
        "The daily Discuss summary couldn't define Moonbase. What does Moonbase mean here?",
    );
    backend.add(vec![
        question.clone(),
        message_at(
            base + DAY + HOUR,
            "agent",
            "Moonbase is the nightly job that sweeps regenerable caches from idle slots.",
        ),
        message_at(base + 10 * DAY + HOUR, "agent", "Search finds passages."),
    ]);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &daily_config(true), base + 20 * DAY).await;
    fill(&state).await;
    seed_pending(&dir, &question.id, base + 2 * HOUR, &["Moonbase"]);
    summarizer.answer_prompts_with(vec![
        "{\"defined\":true,\"definition\":\"the nightly job that sweeps regenerable caches \
         from idle slots\"}"
            .to_owned(),
        summary_reporting(&[]),
    ]);
    let report = run_pass(&state, base + 11 * DAY).await.expect("daily pass");
    assert_eq!(report.failed, 0, "{report:?}");
    let held = held_state(&dir);
    assert_eq!(
        held.learned_terms,
        vec!["Moonbase".to_owned()],
        "read first, then expire: {held:?}"
    );
    assert!(held.pending_question.is_none());
}

#[tokio::test]
async fn a_quiet_day_still_names_every_asking_refusal() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    // A read-only channel whose bridge isn't asserted either. Fixing
    // one shouldn't reveal the other tomorrow, and a day nobody spoke
    // shouldn't erase either explanation.
    let config = "[summaries]\ndaily_channels = [\"build noise\"]\ndaily_max_messages = 50\n\
                  daily_glossary_terms = 2\ndaily_ask_coding_agent = true\n";
    let (state, _summarizer, dir) = cached_state_at(backend.clone(), config, base + 20 * DAY).await;
    let report = run_pass(&state, base + DAY).await.expect("daily pass");
    assert_eq!(report.due, 1, "{report:?}");
    let filed = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &filed.channels[testing::READ_CHANNEL];
    use vibe_talk::glossary_calibration::UnattemptedReason;
    assert_eq!(
        held.calibration.pending.asking_refusals,
        vec![
            UnattemptedReason::SenderClassNotConfigured,
            UnattemptedReason::ChannelNotWritable
        ],
        "{held:?}"
    );
}

#[tokio::test]
async fn a_cited_message_has_to_mention_the_term_in_a_real_channel() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let unrelated = message_at(base + 2 * HOUR, "agent", "Search finds passages now.");
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase"), unrelated.clone()],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    // A real cached message that never names the term isn't its site.
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + HOUR,
            "agent",
            &fence_answer(
                &correlation,
                "moonbase",
                "defined",
                &format!(
                    ",\"definition\":\"the nightly cache sweep\",\
                     \"definition_site\":{{\"kind\":\"message\",\"channel_id\":\"{WRITE_CHANNEL}\",\
                     \"message_id\":\"{}\"}},\"dependencies\":[]",
                    unrelated.id
                ),
            ),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 2 * HOUR, "agent", "Search improved.")],
        vec!["{\"verdict\":\"none\"}".to_owned(), summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.learned_terms.is_empty(), "{held:?}");
    assert_eq!(held.pending_requests.len(), 1);

    // Neither is a mention in a channel this server doesn't hold,
    // resolved against the asking one by fallback.
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + DAY + HOUR,
            "agent",
            &fence_answer(
                &correlation,
                "moonbase",
                "defined",
                &format!(
                    ",\"definition\":\"the nightly cache sweep\",\
                     \"definition_site\":{{\"kind\":\"message\",\"channel_id\":\"no-such-channel\",\
                     \"message_id\":\"{}\"}},\"dependencies\":[]",
                    unrelated.id
                ),
            ),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + 2 * DAY,
        vec![message_at(
            monday + DAY + 2 * HOUR,
            "agent",
            "Search improved again.",
        )],
        vec!["{\"verdict\":\"none\"}".to_owned(), summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.learned_terms.is_empty(), "{held:?}");
    assert_eq!(held.pending_requests.len(), 1);
}

#[tokio::test]
async fn a_thread_the_cache_cant_show_retires_nothing_and_a_down_model_still_bounds() {
    let base = base_ms();
    let monday = base + DAY;
    // The cache holds none of the thread, envelope included, so the
    // term stands well past its ordinary bound — but not forever.
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 200 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    daily
        .channels
        .get_mut(WRITE_CHANNEL)
        .expect("channel")
        .pending_requests[0]
        .thread_id = Some("a-thread-the-copy-never-held".to_owned());
    save_state(&path, &daily).expect("point at the cold thread");
    let later = monday + 40 * DAY;
    run_day(
        &state,
        &backend,
        &summarizer,
        later,
        vec![message_at(later - DAY + HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    assert_eq!(
        held_state(&dir).pending_requests.len(),
        1,
        "no answer and no proof are different facts"
    );
    // A pruned thread doesn't get re-read forever, though, and the
    // standing term blocks re-asking the whole time it stands.
    let later = monday + 91 * DAY;
    run_day(
        &state,
        &backend,
        &summarizer,
        later,
        vec![message_at(later - DAY + HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    let held = held_state(&dir);
    assert!(held.pending_requests.is_empty(), "{held:?}");
    assert_eq!(
        attempt_of(&held, "moonbase").attempts,
        1,
        "the attempt stays spent: the agent really did see the ask"
    );

    // A model error at the ordinary bound doesn't retire either,
    // because the candidate it cut short still stands unexamined.
    // Ninety days is what keeps a down model from making the stall
    // unbounded.
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 200 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let weekly = held_state(&dir).pending_requests[0]
        .thread_id
        .clone()
        .expect("thread");
    backend.add(vec![reply_in(
        &weekly,
        message_at(monday + HOUR, "agent", "Moonbase came up again in passing."),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    let later = monday + 29 * DAY;
    *backend.next_ms.lock().expect("next") = later;
    backend.add(vec![message_at(
        later - DAY + HOUR,
        "agent",
        "Search improved.",
    )]);
    fill(&state).await;
    summarizer.fail_next("the model is down");
    summarizer.answer_prompts_with(vec![summary_reporting(&[])]);
    let report = run_pass(&state, later).await.expect("daily pass");
    assert_eq!(report.failed, 0, "{report:?}");
    let held = held_state(&dir);
    assert_eq!(
        held.pending_requests.len(),
        1,
        "a candidate nobody read isn't a read that found nothing: {held:?}"
    );
    assert!(
        held.glossary_failures
            .iter()
            .any(|why| why.contains("moonbase")),
        "the failure stands in the record: {held:?}"
    );
    let later = monday + 91 * DAY;
    *backend.next_ms.lock().expect("next") = later;
    backend.add(vec![message_at(
        later - DAY + HOUR,
        "agent",
        "Search improved again.",
    )]);
    fill(&state).await;
    summarizer.fail_next("the model is down");
    summarizer.answer_prompts_with(vec![summary_reporting(&[])]);
    let report = run_pass(&state, later).await.expect("daily pass");
    assert_eq!(report.failed, 0, "{report:?}");
    let held = held_state(&dir);
    assert!(
        held.pending_requests.is_empty(),
        "the absolute bound is the bound: {held:?}"
    );
    assert!(
        held.glossary_failures
            .iter()
            .any(|why| why.contains("moonbase")),
        "{held:?}"
    );
}

#[tokio::test]
async fn a_correlation_answer_clears_no_time_bound_and_an_invalid_intent_never_posts() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "moonbase")],
        answers,
    )
    .await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + HOUR,
            "agent",
            &defined_fence(&correlation, "moonbase", "the nightly cache sweep", &[]),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    // A duplicate copy's later time is what the state file recorded.
    // The correlation id didn't exist before the ask, so the answer to
    // the first copy isn't filtered out by that time.
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    daily
        .channels
        .get_mut(WRITE_CHANNEL)
        .expect("channel")
        .pending_requests[0]
        .posts[0]
        .posted_ms = Some(monday + 2 * DAY);
    save_state(&path, &daily).expect("record the duplicate");
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + 2 * HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    assert_eq!(held_state(&dir).learned_terms, vec!["moonbase".to_owned()]);

    // A standing intent an older build filed with a tabbed term is one
    // the bridge would refuse, so the producer doesn't post it at all.
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    let mut answers = vec![summary_reporting(&["gate lease"])];
    answers.extend(nulls(1));
    run_day(
        &state,
        &backend,
        &summarizer,
        monday,
        vec![usage(base + HOUR, "gate lease")],
        answers,
    )
    .await;
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    let post = &mut daily
        .channels
        .get_mut(WRITE_CHANNEL)
        .expect("channel")
        .pending_requests[0]
        .posts[0];
    post.envelope.terms[0].term = "gate\tlease".to_owned();
    post.envelope.seal();
    save_state(&path, &daily).expect("poison the intent");
    *backend.fail_thread_posts_after.lock().expect("failures") = None;
    let posts_before = backend.posted.lock().expect("posted").len();
    run_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec![message_at(monday + HOUR, "agent", "Search improved.")],
        vec![summary_reporting(&[])],
    )
    .await;
    assert_eq!(backend.posted.lock().expect("posted").len(), posts_before);
    assert!(held_state(&dir)
        .calibration
        .pending
        .unattempted
        .iter()
        .any(|held| {
            held.reason == vibe_talk::glossary_calibration::UnattemptedReason::InvalidEnvelope
        }));
}

/// One moonbase ask on `monday`, whatever the provider does with it.
async fn ask_moonbase(
    state: &vibe_talk::state::AppState,
    backend: &Arc<Backend>,
    summarizer: &Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    monday: i64,
) {
    let mut answers = vec![summary_reporting(&["moonbase"])];
    answers.extend(nulls(1));
    run_day(
        state,
        backend,
        summarizer,
        monday,
        vec![usage(monday - DAY + HOUR, "moonbase")],
        answers,
    )
    .await;
}

/// A quiet run at `until` whose model answers `answers` first, beside
/// the summary.
async fn quiet_day(
    state: &vibe_talk::state::AppState,
    backend: &Arc<Backend>,
    summarizer: &Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    until: i64,
    answers: Vec<String>,
) {
    let mut held = answers;
    held.push(summary_reporting(&[]));
    run_day(
        state,
        backend,
        summarizer,
        until,
        vec![message_at(
            until - DAY + 2 * HOUR,
            "agent",
            "Search improved, and the gate passed on the first try.",
        )],
        held,
    )
    .await;
}

#[tokio::test]
async fn a_fragment_or_a_foreign_copy_isnt_the_request() {
    let base = base_ms();
    let monday = base + DAY;
    // A fragment an older build left in the thread holds the id, the
    // schema and the hash, since canonical order puts them near the
    // front. Substring checks adopted it, so the terms read as
    // posted, the bridge never admitted anything, and the seven-day
    // unposted expiry never came. A foreign copy of exact bytes is a
    // post the system class won't admit either.
    for (what, author, fragment) in [
        ("a fragment of our own", "bot", true),
        ("a foreign copy of exact bytes", "agent", false),
    ] {
        let backend = Arc::new(Backend::default());
        *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
        let (state, summarizer, dir) =
            cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
        ask_moonbase(&state, &backend, &summarizer, monday).await;
        let held = held_state(&dir);
        let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
        let rendered = held.pending_requests[0].posts[0].envelope.render_post();
        let content = if fragment {
            rendered
                .chars()
                .take(rendered.chars().count() * 3 / 5)
                .collect()
        } else {
            rendered.clone()
        };
        backend.add(vec![reply_in(
            &weekly,
            message_at(monday + HOUR, author, &content),
        )]);
        fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
        *backend.fail_thread_posts_after.lock().expect("failures") = None;
        quiet_day(&state, &backend, &summarizer, monday + DAY, Vec::new()).await;
        let held = held_state(&dir);
        assert_eq!(
            held.calibration.pending.requests_posted, 1,
            "{what} was adopted instead of posted: {held:?}"
        );
        assert!(held.pending_requests[0].posted());
        assert!(
            backend
                .posted
                .lock()
                .expect("posted")
                .iter()
                .any(|post| post.content == rendered && post.author_id.as_str() == "bot"),
            "{what}: the envelope whole never went out"
        );
    }

    // The same judgement supplies the proof that retires a term, so a
    // fragment standing where the envelope should be proves nothing
    // inside a season. The recorded message id is in the read, too,
    // which is what an edited copy would also manage.
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 200 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let rendered = held.pending_requests[0].posts[0].envelope.render_post();
    let fragment: String = rendered
        .chars()
        .take(rendered.chars().count() * 3 / 5)
        .collect();
    let cut = reply_in(&weekly, message_at(monday + HOUR, "bot", &fragment));
    let cut_id = cut.id.as_str().to_owned();
    backend.add(vec![cut]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    let post = &mut daily
        .channels
        .get_mut(WRITE_CHANNEL)
        .expect("channel")
        .pending_requests[0]
        .posts[0];
    post.posted = true;
    post.message_id = Some(cut_id);
    post.posted_ms = Some(monday + HOUR);
    save_state(&path, &daily).expect("record the fragment as posted");
    quiet_day(&state, &backend, &summarizer, monday + 40 * DAY, Vec::new()).await;
    assert_eq!(
        held_state(&dir).pending_requests.len(),
        1,
        "a fragment proved the thread well enough to retire the term"
    );
    quiet_day(&state, &backend, &summarizer, monday + 91 * DAY, Vec::new()).await;
    assert!(
        held_state(&dir).pending_requests.is_empty(),
        "the absolute bound still ends it"
    );
}

#[tokio::test]
async fn unread_candidates_keep_a_term_past_its_bound_and_a_reviewed_one_unsettled() {
    let base = base_ms();
    let monday = base + DAY;
    let defined = "{\"verdict\":\"defined\",\"definition\":\"the nightly job that sweeps \
                   regenerable caches from idle slots\",\
                   \"source_url\":\"https://example.test/moonbase#L12\",\"dependencies\":[]}"
        .to_owned();
    let replies = |weekly: &str| {
        let mut held: Vec<Message> = (0..3)
            .map(|at| {
                reply_in(
                    weekly,
                    message_at(
                        monday + (at + 1) * HOUR,
                        "agent",
                        &format!("Moonbase came up again in passing, note {at}."),
                    ),
                )
            })
            .collect();
        held.push(reply_in(
            weekly,
            message_at(
                monday + 4 * HOUR,
                "agent",
                "Moonbase is the nightly job that sweeps regenerable caches from idle slots. \
                 The code is https://example.test/moonbase#L12 if you want it.",
            ),
        ));
        held
    };

    // A term at its 28-day bound whose fourth candidate holds the
    // answer hasn't been read whole. The first candidate's answer is
    // malformed JSON besides, which used to mark it examined for
    // good, so the next run has to read it again before the fourth.
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 80 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let weekly = held_state(&dir).pending_requests[0]
        .thread_id
        .clone()
        .expect("thread");
    backend.add(replies(&weekly));
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    quiet_day(
        &state,
        &backend,
        &summarizer,
        monday + 29 * DAY,
        vec![
            "Moonbase sounds like a sweep, probably.".to_owned(),
            "{\"verdict\":\"none\"}".to_owned(),
            "{\"verdict\":\"none\"}".to_owned(),
        ],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(
        held.pending_requests.len(),
        1,
        "the bound retired a term with candidates nobody read: {held:?}"
    );
    assert_eq!(
        held.pending_requests[0]
            .examined_prose
            .values()
            .map(Vec::len)
            .sum::<usize>(),
        2,
        "malformed JSON marked a candidate examined: {held:?}"
    );
    quiet_day(
        &state,
        &backend,
        &summarizer,
        monday + 30 * DAY,
        vec!["{\"verdict\":\"none\"}".to_owned(), defined.clone()],
    )
    .await;
    assert_eq!(
        held_state(&dir).learned_terms,
        vec!["moonbase".to_owned()],
        "the malformed candidate came back, and so did the fourth"
    );

    // A reviewed term settles no earlier. Its thread is read for the
    // proposal `#3456` keeps, and settling on the first proven read
    // discarded that proposal wherever it sat fourth.
    let files = testing::TempDir::new("daily-reviewed-prose");
    let glossary = files.path().join("team.md");
    std::fs::write(&glossary, "# team\n\n- **gate**: the validation run.\n").expect("glossary");
    let config = format!(
        "{}catchup_warmup_files = [\"{}\"]\n",
        loop_config(10),
        glossary.display()
    );
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) = cached_state_at(backend.clone(), &config, base + 80 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let weekly = held_state(&dir).pending_requests[0]
        .thread_id
        .clone()
        .expect("thread");
    backend.add(replies(&weekly));
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    std::fs::write(
        &glossary,
        "# team\n\n- **gate**: the validation run.\n- **moonbase**: the reviewed meaning.\n",
    )
    .expect("glossary");
    quiet_day(
        &state,
        &backend,
        &summarizer,
        monday + DAY,
        vec!["{\"verdict\":\"none\"}".to_owned(); 3],
    )
    .await;
    let held = held_state(&dir);
    assert_eq!(
        held.pending_requests.len(),
        1,
        "a reviewed term settled before its fourth candidate: {held:?}"
    );
    assert!(held.calibration.pending.settled.is_empty(), "{held:?}");
    quiet_day(
        &state,
        &backend,
        &summarizer,
        monday + 2 * DAY,
        vec![defined],
    )
    .await;
    let proposals = vibe_talk::glossary_history::load_history(dir.path()).pending_proposals();
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert_eq!(proposals[0].term, "moonbase");
    assert!(held_state(&dir).pending_requests.is_empty());
}

#[tokio::test]
async fn a_filing_failure_retries_inside_a_season_and_ends_at_the_absolute_bound() {
    let base = base_ms();
    let monday = base + DAY;
    let backend = Arc::new(Backend::default());
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 200 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let held = held_state(&dir);
    let weekly = held.pending_requests[0].thread_id.clone().expect("thread");
    let correlation = held.pending_requests[0].terms[0].correlation_id.clone();
    backend.add(vec![reply_in(
        &weekly,
        message_at(
            monday + HOUR,
            "agent",
            &defined_fence(&correlation, "moonbase", "the nightly cache sweep", &[]),
        ),
    )]);
    fill_view(&state, TimelineView::Thread, Some(&weekly)).await;
    // The events file can't be appended to, deterministically. The
    // legacy row file is only read now, so blocking that one would
    // stop nothing.
    let learned = vibe_talk::glossary_history::events_path(dir.path());
    if let Some(parent) = learned.parent() {
        std::fs::create_dir_all(parent).expect("glossary directory");
    }
    let _ = std::fs::remove_file(&learned);
    std::fs::create_dir_all(&learned).expect("a glossary nothing can append to");
    quiet_day(&state, &backend, &summarizer, monday + 40 * DAY, Vec::new()).await;
    let held = held_state(&dir);
    assert_eq!(
        held.pending_requests.len(),
        1,
        "retiring it here would discard a definition the agent gave: {held:?}"
    );
    assert!(
        held.glossary_failures
            .iter()
            .any(|why| why.contains("moonbase")),
        "{held:?}"
    );
    quiet_day(&state, &backend, &summarizer, monday + 91 * DAY, Vec::new()).await;
    assert!(
        held_state(&dir).pending_requests.is_empty(),
        "a deterministic filing failure doesn't get re-read forever"
    );
}

#[tokio::test]
async fn the_envelope_ledger_is_the_utc_day_rather_than_the_run() {
    let base = base_ms();
    let monday = base + DAY;
    // A failure that may have landed charges its day, in the save
    // beside the still-unposted record. The bridge may admit that
    // copy against today's cap, and a budget held only in a run's
    // memory knew nothing about it.
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let held = held_state(&dir);
    assert_eq!(
        held.envelope_ledger.get("2026-09-21"),
        Some(&1),
        "an uncertain failure spent nothing: {held:?}"
    );
    assert!(!held.pending_requests[0].posts[0].posted);
    assert!(held.pending_requests[0].posts[0].budget_charged);
    // A fresh attempt the next day charges that day, flag or no flag.
    *backend.fail_thread_posts_after.lock().expect("failures") = None;
    quiet_day(&state, &backend, &summarizer, monday + DAY, Vec::new()).await;
    let held = held_state(&dir);
    assert!(held.pending_requests[0].posted());
    assert_eq!(held.envelope_ledger.get("2026-09-22"), Some(&1), "{held:?}");

    // A certain refusal charges nothing, because the provider said
    // plainly that it took nothing.
    let backend = Arc::new(Backend::default());
    *backend.fail_thread_posts_after.lock().expect("failures") = Some(0);
    *backend.refuse_thread_posts.lock().expect("refusals") = true;
    let (state, summarizer, dir) =
        cached_state_at(backend.clone(), &loop_config(10), base + 40 * DAY).await;
    ask_moonbase(&state, &backend, &summarizer, monday).await;
    let held = held_state(&dir);
    assert!(
        held.envelope_ledger.is_empty(),
        "a refusal that took nothing spent the day: {held:?}"
    );
    assert!(!held.pending_requests[0].posts[0].budget_charged);

    // The day a slow earlier pass already spent into doesn't hand
    // the next attempt a fresh budget. Attempts stand 24 hours
    // apart by their frozen start, so a pass that starts before UTC
    // midnight and posts after it is followed, on that same UTC
    // day, by another one; the ledger standing in the state is what
    // that second pass meets. The pass clock itself is covered
    // beside the ledger, since a test that slept through midnight
    // would be the real-time-sensitive kind this repo doesn't gate.
    let backend = Arc::new(Backend::default());
    let config = format!(
        "{}daily_definition_request_envelopes = 2\n",
        loop_config(10)
    );
    let (state, summarizer, dir) = cached_state_at(backend.clone(), &config, base + 40 * DAY).await;
    quiet_day(&state, &backend, &summarizer, monday, Vec::new()).await;
    let path = dir.path().join("daily-summaries/state.json");
    let mut daily = load_state(&path).expect("state");
    daily
        .channels
        .get_mut(WRITE_CHANNEL)
        .expect("channel")
        .envelope_ledger
        .insert("2026-09-22".to_owned(), 2);
    save_state(&path, &daily).expect("the slow pass's charges");
    ask_moonbase(&state, &backend, &summarizer, monday + DAY).await;
    let held = held_state(&dir);
    assert!(
        backend.posted.lock().expect("posted").is_empty(),
        "a spent day still posted, root included: {held:?}"
    );
    let learning = held.calibration.learning.as_ref().expect("learning");
    assert_eq!(learning.requests_posted, 0, "{learning:?}");
    assert!(
        learning.unasked.iter().any(|held| {
            held.reason == vibe_talk::glossary_calibration::UnattemptedReason::BridgeDailyCap
        }),
        "{learning:?}"
    );
    // The next UTC day has its own budget, and the standing batch
    // posts then rather than having met the bridge's cap.
    quiet_day(&state, &backend, &summarizer, monday + 2 * DAY, Vec::new()).await;
    let held = held_state(&dir);
    assert_eq!(held.calibration.pending.requests_posted, 1, "{held:?}");
    assert!(held.pending_requests[0].posted());
    assert_eq!(held.envelope_ledger.get("2026-09-23"), Some(&1));
}

#[tokio::test]
async fn a_source_excerpt_names_the_term_it_is_evidence_for() {
    let base = base_ms();
    let backend = Arc::new(Backend::default());
    let (state, _summarizer, _dir) =
        cached_state_at(backend, &loop_config(10), base + 40 * DAY).await;
    let long = format!(
        "{} moonbase sweeps the idle slots before the first gate. {}",
        "the lane waited on the cache again and nobody said much. ".repeat(30),
        "search improved afterwards and the gate passed. ".repeat(30)
    );
    let held = message_at(base + HOUR, "agent", &long);
    let source = vibe_talk::definition_requests::source_of(&state, &held, "moonbase", &long)
        .expect("a source around the term");
    assert!(source.excerpt.contains("moonbase"), "{}", source.excerpt);
    assert!(
        source.excerpt.len() <= vibe_talk::definition_requests::MAX_EXCERPT_BYTES,
        "{}",
        source.excerpt
    );
    // A whole long message, or a retrieval hit whose words never
    // name the term, doesn't travel as an opening that isn't
    // evidence for anything.
    assert!(vibe_talk::definition_requests::source_of(&state, &held, "zephyr", &long).is_none());
    assert!(vibe_talk::definition_requests::source_of(
        &state,
        &held,
        "moonbase",
        "the lane waited on the cache and nobody said much"
    )
    .is_none());
}

/// `#3464 daily-repair-pass`: a busy day checks its merged draft once,
/// and the one repair call carries that draft with the definition
/// learning just verified — never the chunks or the window again.
#[tokio::test]
async fn a_chunked_day_repairs_its_merged_draft_once_through_the_handler() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - HOUR,
        "agent",
        "Quiesce means waiting until the cache writer has filed everything it was handed.",
    );
    let mut messages = vec![defining.clone()];
    // Forty reports at the body cap fill one chunk exactly, so the
    // product and ops reports behind them form the second.
    for index in 0..40 {
        let mut content = format!("Routine build note {index}. ");
        while content.chars().count() < 1_200 {
            content.push_str("The cache behaved and nothing else changed. ");
        }
        let content: String = content.chars().take(1_200).collect();
        messages.push(message_at(base + (index + 1) * 60_000, "agent", &content));
    }
    let product = message_at(
        base + 3 * HOUR,
        "agent",
        "Discuss bookmarks now survive a reload. The lane used quiesce before calling \
         the cache proof done.",
    );
    let ops = message_at(
        base + 4 * HOUR,
        "agent",
        "Moonbase swept the idle caches, and the same gate passed afterwards.",
    );
    messages.push(product.clone());
    messages.push(ops.clone());
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(messages);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nNothing a reader can do changed in this part.\n\n\
         ## Ops and infrastructure\n\nThe cache behaved.\n\n\
         ## Terms I didn't understand\n- None"
            .to_owned(),
        format!(
            "## Product changes\n\nBookmarks survive a reload after quiesce [m:{}].\n\n\
             ## Ops and infrastructure\n\nMoonbase swept the idle caches [m:{}].\n\n\
             ## Terms I didn't understand\n- quiesce\n- Moonbase",
            product.id, ops.id
        ),
        format!(
            "## Product changes\n\nBookmarks survive a reload, so a reader keeps their \
             place after quiesce [m:{}].\n\n## Ops and infrastructure\n\nMoonbase swept \
             the idle caches, and the gate passed [m:{}].\n\n\
             ## Terms I didn't understand\n- quiesce\n- Moonbase",
            product.id, ops.id
        ),
        format!(
            "{{\"term\":\"quiesce\",\"definition\":\"waiting until the cache writer has filed \
             everything it was handed\",\"source_kind\":\"message\",\"source_id\":\"{}\"}}",
            defining.id
        ),
        "{\"term\": null}".to_owned(),
        format!(
            "## Product changes\n\nBookmarks survive a reload, so a reader keeps their \
             place after quiesce — waiting until the cache writer has filed everything it \
             was handed [m:{}].\n\n## Ops and infrastructure\n\nMoonbase swept the idle \
             caches, and the gate passed [m:{}].",
            product.id, ops.id
        ),
    ]);
    // Failover mid-run (`#3457`): the primary answers one chunk, a
    // fallback writes the merge, and the repair lands somewhere else
    // again. The configured model is none of them.
    summarizer.script_prompt_winners(
        [
            ("messages_api", "model-a"),
            ("gemini_api", "model-b"),
            ("gemini_api", "model-b"),
            ("muse_exec", "model-c"),
            ("gemini_api", "model-b"),
            ("claude_session", "model-d"),
        ]
        .into_iter()
        .map(|(backend, model)| vibe_talk::summarize::CallWinner {
            backend: backend.to_owned(),
            // Vertex, not Anthropic: the slug alone used to say
            // neither and the panel guessed wrong (#3457).
            dialect: (backend == "messages_api").then(|| "vertex".to_owned()),
            model: Some(model.to_owned()),
        })
        .collect(),
    );
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let calls = summarizer.prompt_calls();
    assert_eq!(
        calls.len(),
        6,
        "two chunks, a merge, two lookups and one repair"
    );
    let repair_prompt = &calls[5].1;
    assert!(
        repair_prompt.contains("cache writer has filed"),
        "{repair_prompt}"
    );
    assert!(
        !repair_prompt.contains("Routine build note"),
        "the repair re-sent the window it exists to avoid"
    );
    assert!(
        repair_prompt.chars().count() < calls[0].1.chars().count() / 10,
        "repair {} chars against a chunk's {}",
        repair_prompt.chars().count(),
        calls[0].1.chars().count()
    );

    // Through the handler a reader's page actually reads.
    let app = vibe_talk::http::router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/record"))
                .header("authorization", format!("Bearer {}", testing::WRITE_TOKEN))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let summary = &body["current_summary"];
    let text = summary["text"].as_str().expect("summary text");
    let (product_text, ops_text) =
        vibe_talk::catchup::product_ops_sections(text).expect("both sections survived");
    assert!(
        product_text.contains("waiting until the cache writer"),
        "{text}"
    );
    assert!(ops_text.contains("Moonbase swept"), "{text}");
    let cited: Vec<&str> = summary["cited_ids"]
        .as_array()
        .expect("cited")
        .iter()
        .filter_map(|id| id.as_str())
        .collect();
    assert_eq!(cited, [product.id.as_str(), ops.id.as_str()]);
    assert_eq!(
        summary["cited_addresses"].as_array().map(Vec::len),
        Some(2),
        "{summary}"
    );
    assert_eq!(
        summary["unknown_terms"],
        serde_json::json!(["Moonbase"]),
        "the reader isn't told the repaired term wasn't understood"
    );
    assert_eq!(body["timeline"].as_array().map(Vec::len), Some(0));

    let held = held_state(&dir);
    let repair = held.calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Repaired);
    assert_eq!(repair.targets, ["quiesce"]);
    assert_eq!(repair.logical_model_calls, 1);
    assert_eq!(repair.terms.len(), 2);
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Repaired);
    assert_eq!(repair.terms[1].term, "Moonbase");
    assert_eq!(
        repair.terms[1].status,
        SummaryTermStatus::Dangling,
        "an undefined label gets a mark, not a guessed gloss"
    );
    assert_eq!(held.unknown_terms, ["Moonbase"]);

    // The metric names its pass. Candidates keep the draft, where
    // quiesce had no definition at summary time, while the standing
    // text's terms read what learning verified.
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records.len(), 1);
    let metric = &records[0];
    assert_eq!(metric.summary_pass, "repaired");
    assert_eq!(metric.chunks, 2);
    assert_eq!(metric.unknowns_source, "merge");
    assert_eq!(metric.views.unknown_terms, 2);
    assert_eq!(
        metric.views.dangling.get("no_definition_at_summary"),
        Some(&1)
    );
    assert_eq!(metric.repair.checked, 2);
    assert_eq!(metric.repair.repaired, 1);
    assert_eq!(metric.repair.dangling, 1);
    assert_eq!(metric.repair.logical_model_calls, 1);
    assert_eq!(metric.denominators.summary_terms, 2);
    assert_eq!(metric.views.summary_terms_with_sourced_definition, 1);
    assert_eq!(metric.views.cited_messages, 2);
    // The standing text is the repair's, so its stamp names the
    // repair's winner rather than "failover" beside the configured
    // model, and the record keeps every role's winner whole.
    assert_eq!(summary["backend"], "claude_session", "{body}");
    assert_eq!(summary["model"], "model-d", "{body}");
    assert!(
        summary.get("dialect").is_none(),
        "the repair had none: {body}"
    );
    let attribution = metric.attribution.as_ref().expect("the run was measured");
    let labels = |held: &[vibe_talk::summarize::CallWinner]| {
        held.iter()
            .map(vibe_talk::summarize::CallWinner::label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        attribution.summary.as_ref().map(|held| held.label()),
        Some("gemini_api/model-b".to_owned()),
        "the merge wrote the draft"
    );
    assert_eq!(
        labels(&attribution.chunks),
        ["messages_api (vertex)/model-a", "gemini_api/model-b"]
    );
    assert_eq!(
        attribution.repair.as_ref().map(|held| held.label()),
        Some("claude_session/model-d".to_owned())
    );
    assert_eq!(
        labels(&attribution.lookups),
        ["muse_exec/model-c", "gemini_api/model-b"]
    );
    assert!(attribution.pending.is_empty());
    assert_eq!(
        metric.model, "model-b",
        "the summary call's model, not the configured one"
    );
    assert!(
        attribution.label().contains("summary gemini_api/model-b")
            && attribution
                .label()
                .contains("repair claude_session/model-d"),
        "{}",
        attribution.label()
    );
    // The learned row's author is the lookup that verified it.
    let learned = vibe_talk::glossary_dynamic::load_entries(dir.path());
    assert!(
        learned
            .iter()
            .any(|row| row.term == "quiesce" && row.model == "model-c"),
        "{learned:?}"
    );
}

/// `#3464 daily-repair-pass`: undefined labels alone buy no repair call, and the term
/// the learning cap deferred stays unattempted in both records.
#[tokio::test]
async fn undefined_labels_get_marks_and_the_cap_stays_unattempted() {
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let base = base_ms();
    let until = base + DAY;
    let held = message_at(
        base + HOUR,
        "agent",
        "Delta, epsilon and zeta landed together, so search finds a bookmarked passage.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![held.clone()]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\nDelta, epsilon and zeta landed together [m:{}].\n\n\
             ## Ops and infrastructure\n\nNothing blocked the feature.\n\n\
             ## Terms I didn't understand\n- delta\n- epsilon\n- zeta",
            held.id
        ),
        "{\"term\": null}".to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(
        summarizer.prompt_calls().len(),
        3,
        "a summary and two lookups; a call with nothing to teach would be the fourth"
    );
    let held = held_state(&dir);
    let repair = held.calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::NotNeeded);
    assert_eq!(repair.logical_model_calls, 0);
    assert_eq!(repair.terms.len(), 3);
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Dangling);
    assert_eq!(repair.terms[1].status, SummaryTermStatus::Dangling);
    assert_eq!(repair.terms[2].term, "zeta");
    assert_eq!(repair.terms[2].status, SummaryTermStatus::Unattempted);
    assert_eq!(repair.terms[2].reason.as_deref(), Some("term_cap"));
    let records = vibe_talk::understanding::read_records(dir.path());
    let metric = &records[0];
    assert_eq!(metric.summary_pass, "draft");
    assert_eq!(metric.repair.checked, 3);
    assert_eq!(metric.repair.dangling, 2);
    assert_eq!(metric.repair.unattempted, 1);
    assert_eq!(metric.repair.logical_model_calls, 0);
    assert_eq!(metric.views.capped, 1);
}

/// `#3464 daily-repair-pass`: a rewrite that loses a citation doesn't stand, and the
/// pass ends there rather than arguing with the model.
#[tokio::test]
async fn a_rewrite_that_loses_a_citation_leaves_the_draft_standing() {
    use vibe_talk::glossary_calibration::RepairOutcome;

    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - HOUR,
        "agent",
        "Quiesce means waiting until the cache writer has filed everything it was handed.",
    );
    let product = message_at(
        base + HOUR,
        "agent",
        "Discuss bookmarks now survive a reload after quiesce.",
    );
    let ops = message_at(
        base + 2 * HOUR,
        "agent",
        "A full disk stopped three gate checks before they started.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![defining.clone(), product.clone(), ops.clone()]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\nBookmarks survive a reload after quiesce [m:{}].\n\n\
             ## Ops and infrastructure\n\nA full disk stopped three gate checks [m:{}].\n\n\
             ## Terms I didn't understand\n- quiesce",
            product.id, ops.id
        ),
        format!(
            "{{\"term\":\"quiesce\",\"definition\":\"waiting until the cache writer has filed \
             everything it was handed\",\"source_kind\":\"message\",\"source_id\":\"{}\"}}",
            defining.id
        ),
        format!(
            "## Product changes\n\nBookmarks survive a reload after waiting until the \
             cache writer has filed everything it was handed [m:{}].\n\n\
             ## Ops and infrastructure\n\nA full disk stopped three gate checks.",
            product.id
        ),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(
        summarizer.prompt_calls().len(),
        3,
        "summary, lookup, one repair, and no loop behind it"
    );
    let record = state
        .store
        .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
        .await
        .expect("record")
        .expect("a record stands");
    let summary = record.current_summary.expect("the draft stands");
    assert!(summary.text.contains("after quiesce"), "{}", summary.text);
    assert_eq!(summary.cited_ids, [product.id, ops.id]);
    assert_eq!(summary.unknown_terms, ["quiesce"]);
    let held = held_state(&dir);
    let repair = held.calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Rejected);
    assert_eq!(repair.reason.as_deref(), Some("citations"));
    assert_eq!(repair.logical_model_calls, 1);
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records[0].summary_pass, "draft");
    assert_eq!(records[0].repair.repaired, 0);
    assert_eq!(records[0].repair.grounded, 0);
    assert_eq!(records[0].repair.unglossed, 1);
    assert_eq!(records[0].repair.logical_model_calls, 1);
}

/// `#3464 daily-repair-pass`: a registered term the draft used without reporting it
/// spends what's left of the learning cap, so a moved row can be
/// relearned and glossed on the day it confused a reader.
#[tokio::test]
async fn a_moved_term_the_draft_used_relearns_inside_the_same_cap() {
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - HOUR,
        "agent",
        "Moonbase means the nightly job that sweeps regenerable caches from idle slots.",
    );
    let held = message_at(
        base + HOUR,
        "agent",
        "Moonbase ran cleanly, and search now finds a bookmarked passage by its words.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![defining.clone(), held.clone()]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    // A learned row whose source the cache no longer holds. The
    // warm-up won't teach it and the model won't report it, which is
    // exactly the term only the draft's own check can find.
    vibe_talk::glossary_dynamic::append_row(
        &vibe_talk::glossary_dynamic::glossary_path(dir.path()),
        &vibe_talk::glossary_dynamic::DynamicEntry {
            v: 1,
            term: "moonbase".to_owned(),
            norm: vibe_talk::glossary_dynamic::normalize("moonbase"),
            definition: "an old gloss whose source moved".to_owned(),
            source: Some(vibe_talk::glossary_dynamic::GlossarySource::Message {
                channel: WRITE_CHANNEL.to_owned(),
                message: "999000111".to_owned(),
                href: "?m=999000111".to_owned(),
                label: "message".to_owned(),
            }),
            model: "test".to_owned(),
            created: "2026-09-20T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some(WRITE_CHANNEL.to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        },
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the moved row");
    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\nSearch finds a bookmarked passage by its words [m:{}].\n\n\
             ## Ops and infrastructure\n\nMoonbase ran cleanly.\n\n\
             ## Terms I didn't understand\n- None",
            held.id
        ),
        format!(
            "{{\"term\":\"moonbase\",\"definition\":\"the nightly job that sweeps regenerable \
             caches from idle slots\",\"source_kind\":\"message\",\"source_id\":\"{}\"}}",
            defining.id
        ),
        format!(
            "## Product changes\n\nSearch finds a bookmarked passage by its words [m:{}].\n\n\
             ## Ops and infrastructure\n\nMoonbase, the nightly job that sweeps regenerable \
             caches from idle slots, ran cleanly.",
            held.id
        ),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(summarizer.prompt_calls().len(), 3);
    let held = held_state(&dir);
    let learning = held.calibration.learning.expect("learning ran");
    assert_eq!(
        learning.term_budget_used, 1,
        "the same cap, not a second one"
    );
    assert_eq!(learning.outcomes.len(), 1);
    assert_eq!(learning.outcomes[0].term, "moonbase");
    let repair = held.calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Repaired);
    assert_eq!(repair.terms.len(), 1);
    assert!(!repair.terms[0].reported_unknown);
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Repaired);
    let record = state
        .store
        .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
        .await
        .expect("record")
        .expect("a record stands");
    let summary = record.current_summary.expect("summary");
    assert!(summary.text.contains("nightly job"), "{}", summary.text);
    assert!(!summary.text.contains("old gloss"), "{}", summary.text);
}

/// What the model does when the repair call arrives (`#3464
/// daily-repair-pass`). The scripted fake answers every call in order,
/// so a failure or a manual summary landing mid-cycle needs a seam
/// that knows which call is the repair.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RepairAction {
    Answer,
    Fail,
    ReplaceSummary,
}

struct RepairModel {
    fake: Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    store: Arc<dyn vibe_talk::store::StateStore>,
    action: RepairAction,
}

#[async_trait::async_trait]
impl vibe_talk::summarize::Summarizer for RepairModel {
    fn describe(&self) -> &'static str {
        self.fake.describe()
    }
    fn backend(&self) -> &'static str {
        self.fake.backend()
    }
    fn policy_input(&self) -> &str {
        self.fake.policy_input()
    }
    async fn complete_prompt(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<String, vibe_talk::summarize::SummaryError> {
        if system == vibe_talk::catchup::DAILY_REPAIR_SYSTEM_PROMPT {
            match self.action {
                RepairAction::Answer => {}
                RepairAction::Fail => {
                    return Err(vibe_talk::summarize::SummaryError::Transport(
                        "the repair backend is down".to_owned(),
                    ));
                }
                RepairAction::ReplaceSummary => {
                    let channel = ChannelId(WRITE_CHANNEL.to_owned());
                    let mut record = self
                        .store
                        .discuss_record(&channel, "")
                        .await
                        .expect("record")
                        .expect("the draft stands");
                    let summary = record.current_summary.as_mut().expect("draft");
                    summary.view = "flat".to_owned();
                    summary.text = "A manual summary that landed during the cycle.".to_owned();
                    self.store
                        .put_discuss_record(&channel, "", &record)
                        .await
                        .expect("the manual summary lands");
                }
            }
        }
        self.fake.complete_prompt(system, prompt).await
    }
    async fn summarize(
        &self,
        request: &vibe_talk::summarize::SummaryRequest<'_>,
    ) -> Result<vibe_talk::summarize::Summary, vibe_talk::summarize::SummaryError> {
        self.fake.summarize(request).await
    }
}

/// One daily run whose draft uses quiesce bare, with `rewrite` as the
/// repair's answer. The template names the three cited messages, so a
/// case can swap citations without knowing their ids.
async fn quiesce_repair_day(
    rewrite: &str,
    action: RepairAction,
) -> (
    vibe_talk::state::AppState,
    Arc<vibe_talk::summarize::fake::FakeSummarizer>,
    testing::TempDir,
    Vec<MessageId>,
) {
    let base = base_ms();
    let until = base + DAY;
    let defining = message_at(
        base - HOUR,
        "agent",
        "Quiesce means waiting until the cache writer has filed everything it was handed.",
    );
    let product = message_at(
        base + HOUR,
        "agent",
        "Discuss bookmarks now survive a reload after quiesce.",
    );
    let search = message_at(
        base + 2 * HOUR,
        "agent",
        "Search finds a bookmarked passage by its words.",
    );
    let ops = message_at(
        base + 3 * HOUR,
        "agent",
        "A full disk stopped three checks before they started.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![
        defining.clone(),
        product.clone(),
        search.clone(),
        ops.clone(),
    ]);
    let (mut state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    if action != RepairAction::Answer {
        state.catchup_summarizer = Some(Arc::new(RepairModel {
            fake: summarizer.clone(),
            store: state.store.clone(),
            action,
        }));
    }
    let fill_ids = |text: &str| {
        text.replace("PRODUCT", product.id.as_str())
            .replace("SEARCH", search.id.as_str())
            .replace("OPS", ops.id.as_str())
    };
    let draft = "## Product changes\n\nBookmarks survive a reload after quiesce \
                 [m:PRODUCT]. Search finds a bookmarked passage by its words \
                 [m:SEARCH].\n\n## Ops and infrastructure\n\nA full disk stopped \
                 three checks before they started [m:OPS].\n\n\
                 ## Terms I didn't understand\n- quiesce";
    summarizer.answer_prompts_with(vec![
        fill_ids(draft),
        format!(
            "{{\"term\":\"quiesce\",\"definition\":\"waiting until the cache writer has filed \
             everything it was handed\",\"source_kind\":\"message\",\"source_id\":\"{}\"}}",
            defining.id
        ),
        fill_ids(rewrite),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    (state, summarizer, dir, vec![product.id, search.id, ops.id])
}

const GLOSSED_QUIESCE: &str = "## Product changes\n\nBookmarks survive a reload after \
    quiesce — waiting until the cache writer has filed everything it was handed \
    [m:PRODUCT]. Search finds a bookmarked passage by its words [m:SEARCH].\n\n\
    ## Ops and infrastructure\n\nA full disk stopped three checks before they started [m:OPS].";

async fn standing_summary(
    state: &vibe_talk::state::AppState,
) -> vibe_talk::contract::DiscussSummary {
    state
        .store
        .discuss_record(&ChannelId(WRITE_CHANNEL.to_owned()), "")
        .await
        .expect("record")
        .expect("a record stands")
        .current_summary
        .expect("a summary stands")
}

/// `#3464 daily-repair-pass`: both reviews' handler probes, and the
/// section shape beside them. A rewrite that adds "today", leaves
/// quiesce bare and swaps the citations used to file as repaired and
/// clear the reader's unknown term, and the sentence check that
/// closed that still let a rewrite gloss quiesce honestly while
/// flipping the claim around it. Each case below filed as repaired
/// under the check it was written against.
#[tokio::test]
async fn a_trivial_or_malformed_rewrite_leaves_the_draft_standing_through_the_handler() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let cases = [
        (
            "the review's probe",
            "## Product changes\n\nBookmarks survive a reload after quiesce today \
             [m:SEARCH]. Search finds a bookmarked passage by its words \
             [m:PRODUCT].\n\n## Ops and infrastructure\n\nA full disk stopped three \
             checks before they started [m:OPS]."
                .to_owned(),
            "citations",
        ),
        (
            "today alone",
            GLOSSED_QUIESCE.replace(
                "after quiesce — waiting until the cache writer has filed everything it was handed",
                "after quiesce today",
            ),
            // Dating a claim is changing it, so the refusal names
            // that rather than the term nobody glossed.
            "claim_changed",
        ),
        (
            "a lost section",
            GLOSSED_QUIESCE.replace("## Ops and infrastructure\n\n", ""),
            "sections",
        ),
        (
            "an extra section",
            format!("{GLOSSED_QUIESCE}\n\n## Notes\n\nNothing else happened."),
            "sections",
        ),
        // The delta review's four, each behind an honest gloss except
        // the deletion, which needed nothing behind it at all.
        (
            "a negation the definitions don't carry",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks do not survive"),
            "claim_changed",
        ),
        (
            "the claim's verb traded for its opposite",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks vanish"),
            "claim_changed",
        ),
        (
            "the term deleted into a broken sentence",
            GLOSSED_QUIESCE.replace(
                "after quiesce — waiting until the cache writer has filed everything it was handed",
                "after",
            ),
            "target_unglossed",
        ),
        (
            "a number nobody gave it",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "999 Bookmarks survive"),
            "claim_changed",
        ),
        // The second delta review's shapes, which the first check read
        // as grammar or didn't see at all.
        (
            "a hedge nobody gave it",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks probably survive"),
            "claim_changed",
        ),
        (
            "a quantity nobody gave it",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Most Bookmarks survive"),
            "claim_changed",
        ),
        (
            "a mark nobody gave it",
            GLOSSED_QUIESCE.replace("a reload after", "a reload % after"),
            "claim_changed",
        ),
        // The third delta review's core, which a list of hedges
        // couldn't hold: a verb nobody listed in front of `to`, and
        // an adverb nobody listed at all.
        (
            "fail to survive",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks fail to survive"),
            "claim_changed",
        ),
        (
            "seem to survive",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks seem to survive"),
            "claim_changed",
        ),
        (
            "hardly survive",
            GLOSSED_QUIESCE.replace("Bookmarks survive", "Bookmarks hardly survive"),
            "claim_changed",
        ),
    ];
    for (why, rewrite, reason) in cases {
        let (state, summarizer, dir, ids) =
            quiesce_repair_day(&rewrite, RepairAction::Answer).await;
        assert_eq!(summarizer.prompt_calls().len(), 3, "{why}: no loop");
        let repair = held_state(&dir).calibration.repair.expect("the check ran");
        assert_eq!(repair.outcome, RepairOutcome::Rejected, "{why}");
        assert_eq!(repair.reason.as_deref(), Some(reason), "{why}");
        assert_eq!(
            repair.terms[0].status,
            SummaryTermStatus::Unglossed,
            "{why}: a rejected target doesn't read as explained"
        );
        assert_eq!(repair.terms[0].reason.as_deref(), Some("repair_rejected"));
        assert_eq!(repair.logical_model_calls, 1);

        // What a reader's page actually reads.
        let app = vibe_talk::http::router(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/channels/{WRITE_CHANNEL}/catchup/record"))
                    .header("authorization", format!("Bearer {}", testing::WRITE_TOKEN))
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK, "{why}");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let text = body["current_summary"]["text"].as_str().expect("text");
        assert!(
            vibe_talk::catchup::product_ops_sections(text).is_some(),
            "{why}: both sections stand in {text}"
        );
        assert!(!text.contains("today"), "{why}: {text}");
        assert!(
            text.contains("Bookmarks survive a reload after quiesce"),
            "{why}: the draft's own claim stands in {text}"
        );
        for flipped in [
            "do not survive",
            "vanish",
            "999",
            "probably",
            "Most",
            "%",
            "fail to",
            "seem to",
            "hardly",
        ] {
            assert!(!text.contains(flipped), "{why}: {flipped} in {text}");
        }
        assert_eq!(
            body["current_summary"]["unknown_terms"],
            serde_json::json!(["quiesce"]),
            "{why}: the reader still hears what wasn't understood"
        );
        let summary = standing_summary(&state).await;
        assert_eq!(summary.cited_ids, ids, "{why}");
        let records = vibe_talk::understanding::read_records(dir.path());
        assert_eq!(records[0].repair.unglossed, 1, "{why}");
        assert_eq!(records[0].repair.repaired, 0, "{why}");
        assert_eq!(records[0].summary_pass, "draft", "{why}");
    }
}

/// `#3464 daily-repair-pass`: a failed call and a manual summary that
/// landed mid-cycle both end the pass with the target unglossed.
#[tokio::test]
async fn a_failed_call_and_a_replaced_summary_end_the_repair() {
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let (state, summarizer, dir, _) = quiesce_repair_day(GLOSSED_QUIESCE, RepairAction::Fail).await;
    let repair = held_state(&dir).calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Failed);
    assert!(
        repair
            .failure
            .as_deref()
            .is_some_and(|why| why.contains("repair backend is down")),
        "{repair:?}"
    );
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Unglossed);
    assert_eq!(repair.terms[0].reason.as_deref(), Some("repair_failed"));
    assert_eq!(repair.logical_model_calls, 1);
    assert_eq!(
        summarizer.prompt_calls().len(),
        2,
        "the summary and the lookup; the repair never answered"
    );
    assert_eq!(standing_summary(&state).await.unknown_terms, ["quiesce"]);

    let (state, summarizer, dir, _) =
        quiesce_repair_day(GLOSSED_QUIESCE, RepairAction::ReplaceSummary).await;
    let repair = held_state(&dir).calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Rejected);
    assert_eq!(repair.reason.as_deref(), Some("summary_replaced"));
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Unglossed);
    assert_eq!(repair.terms[0].reason.as_deref(), Some("summary_replaced"));
    assert_eq!(summarizer.prompt_calls().len(), 3);
    let summary = standing_summary(&state).await;
    assert_eq!(
        summary.text, "A manual summary that landed during the cycle.",
        "a repair of the draft doesn't clobber the reader's newer word"
    );
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records[0].summary_pass, "draft");
    assert_eq!(records[0].repair.unglossed, 1);
}

/// `#3464 daily-repair-pass`: a case-sensitive `Row` beside an unknown
/// `row`. Normalized names used to fold them together after the check
/// had kept them apart, so repairing one cleared both.
#[tokio::test]
async fn a_case_sensitive_repair_clears_no_other_term_through_the_handler() {
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let base = base_ms();
    let until = base + DAY;
    let files = testing::TempDir::new("daily-row-glossary");
    let glossary = files.path().join("team.md");
    std::fs::write(
        &glossary,
        "# team\n\n- **Row** [case-sensitive]: one tracked unit of work.\n",
    )
    .expect("glossary");
    let config = format!(
        "{}catchup_warmup_files = [\"{}\"]\ncatchup_warmup_max_chars = 0\n",
        daily_config(false),
        glossary.display()
    );
    let product = message_at(base + HOUR, "agent", "The Row moved to done today.");
    let ops = message_at(base + 2 * HOUR, "agent", "A row filled the cache again.");
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![product.clone(), ops.clone()]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &config).await;
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\nThe Row moved to done [m:{}].\n\n\
             ## Ops and infrastructure\n\nA row filled the cache [m:{}].\n\n\
             ## Terms I didn't understand\n- row",
            product.id, ops.id
        ),
        format!(
            "## Product changes\n\nThe Row, one tracked unit of work, moved to done \
             [m:{}].\n\n## Ops and infrastructure\n\nA row filled the cache [m:{}].",
            product.id, ops.id
        ),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let held = held_state(&dir);
    let learning = held.calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.outcomes.len(), 1, "{learning:?}");
    assert_eq!(learning.outcomes[0].key, "row\u{1}row");
    let repair = held.calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::Repaired, "{repair:?}");
    assert_eq!(repair.targets, ["Row"]);
    assert_eq!(repair.target_keys, ["row"]);
    assert_eq!(repair.terms.len(), 2, "{repair:?}");
    assert_eq!(repair.terms[0].key, "row\u{1}row");
    assert_eq!(
        repair.terms[0].status,
        SummaryTermStatus::Dangling,
        "the unknown row wasn't repaired by its neighbour"
    );
    assert_eq!(repair.terms[1].status, SummaryTermStatus::Repaired);
    let summary = standing_summary(&state).await;
    assert!(
        summary.text.contains("one tracked unit of work"),
        "{}",
        summary.text
    );
    assert_eq!(
        summary.unknown_terms,
        ["row"],
        "the reader still hears about the term nobody explained"
    );
    assert_eq!(held.unknown_terms, ["row"]);
}

/// `#3464 daily-repair-pass`: the warm-up ranks the bodies the kept
/// chunks showed, and the merge that writes the final draft gets it.
/// A term only a discarded chunk used, however often, can't spend the
/// room a shown term needed.
#[tokio::test]
async fn a_discarded_chunk_doesnt_rank_the_warmup_or_hide_it_from_the_merge() {
    use vibe_talk::glossary_calibration::{RepairOutcome, SummaryTermStatus};

    let base = base_ms();
    let until = base + DAY;
    let files = testing::TempDir::new("daily-warmup-ranking");
    let glossary = files.path().join("team.md");
    std::fs::write(
        &glossary,
        "# team\n\n\
         - **moonbase**: the nightly job that sweeps regenerable caches from idle \
         slots before the first check of the morning, leaving every checkout where \
         its owner left it.\n\
         - **zephyr**: the weekly job that prunes expired artifacts from cold \
         storage before the first deploy of the week, leaving every release where \
         its owner published it.\n",
    )
    .expect("glossary");
    let config = format!(
        "[summaries]\ndaily_channels = [\"lead team\"]\ndaily_max_messages = 250\n\
         daily_glossary_terms = 2\ndaily_ask_coding_agent = false\n\
         catchup_warmup_files = [\"{}\"]\ncatchup_warmup_max_chars = 420\n",
        glossary.display()
    );
    let padded = |opening: &str| {
        let mut content = opening.to_owned();
        while content.chars().count() < 1_200 {
            content.push_str("The cache behaved and nothing else changed. ");
        }
        content.chars().take(1_200).collect::<String>()
    };
    let mut messages = Vec::new();
    // Forty reports at the body cap fill one chunk, and five chunks
    // pass the four-chunk cap, so the oldest is discarded whole. It
    // uses zephyr in every report; a kept chunk uses moonbase once.
    for index in 0..200 {
        let content = if index < 40 {
            padded(&"Zephyr ran again before the deploy. ".repeat(10))
        } else if index == 199 {
            padded("Moonbase ran cleanly, and search finds a bookmarked passage. ")
        } else {
            padded(&format!("Routine build note {index}. "))
        };
        messages.push(message_at(base + (index + 1) * 60_000, "agent", &content));
    }
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(messages);
    let (state, summarizer, dir) = cached_state(backend.clone(), &config).await;
    fill(&state).await;
    let chunk = "## Product changes\n\nNothing a reader can do changed in this part.\n\n\
                 ## Ops and infrastructure\n\nThe cache behaved.\n\n\
                 ## Terms I didn't understand\n- None"
        .to_owned();
    summarizer.answer_prompts_with(vec![
        chunk.clone(),
        chunk.clone(),
        chunk.clone(),
        chunk,
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nMoonbase ran cleanly.\n\n\
         ## Terms I didn't understand\n- moonbase"
            .to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));

    let calls = summarizer.prompt_calls();
    assert_eq!(
        calls.len(),
        5,
        "four kept chunks and a merge, with no repair"
    );
    let warmup = held_state(&dir).calibration.warmup.expect("a warm-up ran");
    assert_eq!(
        warmup
            .kept
            .iter()
            .map(|term| (term.term.as_str(), term.occurrences))
            .collect::<Vec<_>>(),
        [("moonbase", 1)],
        "the discarded chunk's term spent none of the budget: {warmup:?}"
    );
    let merge = &calls[4].1;
    assert!(merge.contains("Below are summaries"), "{merge}");
    assert!(
        merge.contains("nightly job that sweeps regenerable caches"),
        "the merge writes the final draft, so the merge gets the warm-up: {merge}"
    );
    assert!(!merge.contains("weekly job that prunes"), "{merge}");
    assert!(
        calls[..4]
            .iter()
            .all(|(_, prompt)| !prompt.contains("Zephyr ran again")),
        "the discarded chunk reached no call"
    );

    // The call that wrote the draft was shown moonbase and still used
    // it bare, so the record says unglossed rather than grounded.
    let repair = held_state(&dir).calibration.repair.expect("the check ran");
    assert_eq!(repair.outcome, RepairOutcome::NotNeeded);
    assert_eq!(repair.terms[0].status, SummaryTermStatus::Unglossed);
    assert_eq!(repair.terms[0].reason.as_deref(), Some("in_warmup"));
    assert!(repair.terms[0].in_warmup);
}

/// `#3464 daily-repair-pass`: length answers before the glossary does.
/// An oversized draft spends no summary-only lookup, and the terms the
/// parser cut past its cap stand in the repair record as a count. The
/// draft sits in the band the delta review named — past the repair
/// bound and under the metric's own — because that's where the metric
/// still measured its summary terms, named nothing unmeasured, and
/// let the refused check read as a quiet day.
#[tokio::test]
async fn an_oversized_draft_skips_the_check_and_names_what_the_parser_cut() {
    use vibe_talk::glossary_calibration::RepairOutcome;

    let base = base_ms();
    let until = base + DAY;
    let held = message_at(
        base + HOUR,
        "agent",
        "Moonbase ran cleanly, and search now finds a bookmarked passage by its words.",
    );
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![held]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(false)).await;
    fill(&state).await;
    // A moved row the draft's own check would send to learning, where
    // the draft could be repaired at all.
    vibe_talk::glossary_dynamic::append_row(
        &vibe_talk::glossary_dynamic::glossary_path(dir.path()),
        &vibe_talk::glossary_dynamic::DynamicEntry {
            v: 1,
            term: "moonbase".to_owned(),
            norm: vibe_talk::glossary_dynamic::normalize("moonbase"),
            definition: "an old gloss whose source moved".to_owned(),
            source: Some(vibe_talk::glossary_dynamic::GlossarySource::Message {
                channel: WRITE_CHANNEL.to_owned(),
                message: "999000111".to_owned(),
                href: "?m=999000111".to_owned(),
                label: "message".to_owned(),
            }),
            model: "test".to_owned(),
            created: "2026-09-20T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some(WRITE_CHANNEL.to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        },
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the moved row");
    let unknowns = (0..45)
        .map(|index| format!("- term{index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    summarizer.answer_prompts_with(vec![
        format!(
            "## Product changes\n\n{}\n\n## Ops and infrastructure\n\nThe cache behaved.\n\n\
             ## Terms I didn't understand\n{unknowns}",
            "Moonbase ran cleanly and search finds a bookmarked passage. ".repeat(115)
        ),
        "{\"term\": null}".to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(
        summarizer.prompt_calls().len(),
        1,
        "the summary alone; the capped unknowns had no evidence to ask about, \
         and no summary-only lookup or repair followed"
    );
    let held = held_state(&dir);
    let learning = held.calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.term_budget_used, 2, "{learning:?}");
    assert!(
        learning.outcomes.iter().all(|held| held.term != "moonbase"),
        "{learning:?}"
    );
    let repair = held
        .calibration
        .repair
        .expect("the check reported its bound");
    assert_eq!(repair.outcome, RepairOutcome::Skipped);
    assert_eq!(repair.reason.as_deref(), Some("summary_too_large"));
    assert!(repair.terms.is_empty());
    assert_eq!(repair.unknown_terms_cut_by_parser, 5);
    let records = vibe_talk::understanding::read_records(dir.path());
    assert_eq!(records[0].repair.unknown_terms_cut_by_parser, 5);
    assert_eq!(records[0].repair.checked, 0);
    assert_eq!(records[0].repair.unattempted, 0);
    assert_eq!(
        records[0].repair.drafts_too_large_to_check, 1,
        "the budget refused work, and the record says so rather than reading quiet"
    );
    assert_eq!(
        records[0].denominators.summary_terms, 1,
        "the metric still measured the standing summary in this band"
    );
    assert!(
        !records[0]
            .not_measured
            .iter()
            .any(|held| held == "summary_terms_past_the_repair_bound"),
        "{:?}",
        records[0].not_measured
    );
}

/// `#3464 daily-repair-pass`: a term only the draft's own check found
/// can join the coding agent's requests where asking is already on,
/// within the existing cap. The changelog says this out loud because
/// an enabled channel can now post about a term the model never
/// reported.
#[tokio::test]
async fn a_summary_only_term_can_join_the_definition_requests() {
    let base = base_ms();
    let until = base + DAY;
    let held = usage(base + HOUR, "moonbase");
    let backend = Arc::new(Backend::default());
    *backend.next_ms.lock().expect("next") = until;
    backend.add(vec![held]);
    let (state, summarizer, dir) = cached_state(backend.clone(), &daily_config(true)).await;
    fill(&state).await;
    vibe_talk::glossary_dynamic::append_row(
        &vibe_talk::glossary_dynamic::glossary_path(dir.path()),
        &vibe_talk::glossary_dynamic::DynamicEntry {
            v: 1,
            term: "moonbase".to_owned(),
            norm: vibe_talk::glossary_dynamic::normalize("moonbase"),
            definition: "an old gloss whose source moved".to_owned(),
            source: Some(vibe_talk::glossary_dynamic::GlossarySource::Message {
                channel: WRITE_CHANNEL.to_owned(),
                message: "999000111".to_owned(),
                href: "?m=999000111".to_owned(),
                label: "message".to_owned(),
            }),
            model: "test".to_owned(),
            created: "2026-09-20T00:00:00Z".to_owned(),
            deleted: false,
            case_sensitive: false,
            channel: Some(WRITE_CHANNEL.to_owned()),
            dependencies: Vec::new(),
            defined_on: None,
            verified_on: None,
        },
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the moved row");
    summarizer.answer_prompts_with(vec![
        "## Product changes\n\nSearch finds a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nMoonbase ran cleanly.\n\n\
         ## Terms I didn't understand\n- None"
            .to_owned(),
        "{\"term\": null}".to_owned(),
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let held = held_state(&dir);
    assert_eq!(held.pending_requests.len(), 1, "{held:?}");
    assert_eq!(held.pending_requests[0].terms[0].term, "moonbase");
    assert!(
        backend
            .posted
            .lock()
            .expect("posted")
            .iter()
            .any(|message| message.content.contains("moonbase")),
        "the request actually posted"
    );
    let learning = held.calibration.learning.expect("learning ran");
    assert_eq!(
        learning.term_budget_used, 1,
        "the existing cap, not a second one"
    );
    assert_eq!(learning.outcomes[0].key, "moonbase");
}

#[tokio::test]
async fn the_drilldown_names_this_channels_terms_behind_the_write_scope() {
    // `#3457 understanding-metric-report`, through the real router.
    // The daily page's export carries no term names, so this route is
    // where they live: one channel's runs, newest first, grounded
    // terms left to the glossary list beside the section.
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    let backend = Arc::new(Backend::default());
    let (state, _summarizer, dir) = cached_state(backend, "").await;
    let now = vibe_talk::store::now_ms();
    let shown = |id: &str, body: &str| vibe_talk::catchup::ShownEntry {
        id: MessageId(id.to_owned()),
        body: body.to_owned(),
        settled: false,
        configured_owner: false,
        cut: false,
    };
    let facts = |channel: &str, end: i64, term: &str| vibe_talk::understanding::RunFacts {
        channel: channel.to_owned(),
        period: (end - DAY, end),
        outcome: "summarised".to_owned(),
        attribution: Some(vibe_talk::understanding::RunAttribution {
            summary: Some(vibe_talk::summarize::CallWinner {
                backend: "gemini_api".to_owned(),
                dialect: None,
                model: Some("model-b".to_owned()),
            }),
            ..vibe_talk::understanding::RunAttribution::default()
        }),
        chunks: 1,
        unknowns_source: "summary".to_owned(),
        unknowns_reported: true,
        unknowns_listed: 1,
        period_messages_held: 1,
        shown: vec![shown("1", &format!("the {term} landed"))],
        summary: format!("The {term} landed."),
        citations_attempted: Some(0),
        unknown_terms: vec![term.to_owned()],
        glossary_cap: 2,
        ..vibe_talk::understanding::RunFacts::default()
    };
    for record in [
        vibe_talk::understanding::record(&facts(WRITE_CHANNEL, now, "wave three")),
        vibe_talk::understanding::record(&facts("another-channel", now, "secret other term")),
        vibe_talk::understanding::record(&facts(WRITE_CHANNEL, now - 30 * DAY, "ancient term")),
    ] {
        vibe_talk::understanding::append(dir.path(), &record).expect("a record files");
    }
    let app = vibe_talk::http::router(state);
    let ask = |app: axum::Router, token: Option<&'static str>, query: &'static str| async move {
        let mut request = Request::builder().method("GET").uri(format!(
            "/api/v1/channels/{WRITE_CHANNEL}/glossary/understanding{query}"
        ));
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = app
            .oneshot(request.body(Body::empty()).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    };
    let (status, body) = ask(app.clone(), Some(testing::WRITE_TOKEN), "?days=7").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(answer["runs"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(answer["runs"][0]["terms"][0]["term"], "wave three");
    assert_eq!(answer["runs"][0]["terms"][0]["unknown"], true);
    assert_eq!(
        answer["runs"][0]["attribution"], "gemini_api/model-b",
        "the panel names who answered, not who was configured: {body}"
    );
    assert!(
        !body.contains("secret other term") && !body.contains("ancient term"),
        "another channel's words, or last month's, reached this channel: {body}"
    );
    // The read token is the least trusted credential here, and these
    // are the channel's own unknown words.
    let (status, _) = ask(app.clone(), Some(testing::READ_TOKEN), "?days=7").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = ask(app.clone(), None, "?days=7").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = ask(app, Some(testing::WRITE_TOKEN), "?days=90").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}
