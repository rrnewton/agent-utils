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

use std::sync::{Arc, Mutex};

use vibe_talk::auth::Scope;
use vibe_talk::chat::{ChatClient, ChatError, ChatIdentity};
use vibe_talk::http::daily::{
    load_state, run_pass, save_state, ChannelState, DailyState, PendingQuestion, DAILY_INTERVAL_MS,
};
use vibe_talk::model::{ChannelId, Message, MessageId, UserId};
use vibe_talk::testing::{self, WRITE_CHANNEL};
use vibe_talk::threads::{TimelinePage, TimelineRequest, TimelineView};

const DAY: i64 = DAILY_INTERVAL_MS;

fn base_ms() -> i64 {
    vibe_talk::clock::instant_ms("2026-09-20T00:00:00Z").expect("base instant")
}

fn message_at(ms: i64, author_id: &str, content: &str) -> Message {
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

#[derive(Default)]
struct Backend {
    messages: Mutex<Vec<Message>>,
    posts: Mutex<Vec<String>>,
    next_ms: Mutex<i64>,
    /// Daily state file a fixture wants read inside each post, so it can
    /// prove what a crash around the post would find on disk.
    watch_state: Mutex<Option<std::path::PathBuf>>,
    states_at_post: Mutex<Vec<DailyState>>,
}

impl Backend {
    fn add(&self, messages: Vec<Message>) {
        let mut held = self.messages.lock().expect("messages");
        held.extend(messages);
        held.sort_by_key(|message| message.created_ms().unwrap_or(0));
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
    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        Ok(ChatIdentity {
            id: "bot".to_owned(),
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
        _channel: &ChannelId,
        request: &TimelineRequest,
    ) -> Result<TimelinePage, ChatError> {
        let all = self.messages.lock().expect("messages").clone();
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
        if let Some(path) = self.watch_state.lock().expect("watch").clone() {
            self.states_at_post
                .lock()
                .expect("states")
                .push(load_state(&path).expect("state at post"));
        }
        self.posts.lock().expect("posts").push(content.to_owned());
        let mut next = self.next_ms.lock().expect("next");
        *next += 1_000;
        let posted = message_at(*next, "bot", content);
        self.messages.lock().expect("messages").push(posted.clone());
        Ok(posted)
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
async fn cached_state_at(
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
        let (_, page) = vibe_talk::ops::timeline(state, Scope::Read, WRITE_CHANNEL, &request)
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
    // Its own glossary question takes no read state either (`#3453
    // vibe-talk-system-messages`). A system post skips own-read settling
    // entirely, since a weekly root isn't recorded as a system thread until
    // after it returns and a Done written then would grey the thread the day
    // the owner joins it; this question stopping with no bit is the price of
    // one rule rather than two. The question is still named from the
    // provider's side, so the pass can't pass here by posting nothing.
    let questions: Vec<Message> = backend
        .messages
        .lock()
        .expect("messages")
        .iter()
        .filter(|message| {
            message
                .content
                .starts_with("The daily Discuss summary couldn't define")
        })
        .cloned()
        .collect();
    assert_eq!(questions.len(), 1, "one batched question posted");
    assert_eq!(questions[0].author_id.as_str(), "bot");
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

    // One deeper search learned quiesce. Moonbase had no definition, so the
    // one batched question names only it.
    let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    let held = &daily.channels[WRITE_CHANNEL];
    assert_eq!(held.learned_terms, vec!["quiesce".to_owned()]);
    assert_eq!(
        held.pending_question
            .as_ref()
            .map(|pending| pending.terms.clone()),
        Some(vec!["Moonbase".to_owned()])
    );
    assert_eq!(backend.posts.lock().expect("posts").len(), 1);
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

    // The coding agent answers, and the next day also uses quiesce. The
    // extraction happens before that day's summary, whose warm-up therefore
    // carries both learned definitions.
    backend.add(vec![
        message_at(
            until + 3_600_000,
            "agent",
            "Moonbase is the nightly job that sweeps regenerable caches from idle slots.",
        ),
        message_at(
            until + 7_200_000,
            "agent",
            "Search now finds bookmarked passages by their words. Moonbase ran cleanly and \
             the lane used quiesce before the final cache check.",
        ),
    ]);
    fill(&state).await;
    summarizer.answer_prompts_with(vec![
        "{\"defined\":true,\"definition\":\"the nightly job that sweeps regenerable caches \
         from idle slots\"}"
            .to_owned(),
        "## Product changes\n\nSearch can now find a bookmarked passage by its words.\n\n\
         ## Ops and infrastructure\n\nThe nightly cache sweep ran cleanly, and no build or \
         disk work blocked the feature.\n\n## Terms I didn't understand\n- None"
            .to_owned(),
    ]);
    let report = run_pass(&state, until + DAY).await.expect("next day");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    let calls = summarizer.prompt_calls();
    let extraction = &calls[calls.len() - 2].1;
    assert!(
        extraction.contains("Moonbase is the nightly job"),
        "{extraction}"
    );
    assert!(!extraction.contains("Moonbase ran cleanly"), "{extraction}");
    let summary_prompt = &calls.last().expect("summary call").1;
    assert!(
        summary_prompt.contains("learned-glossary (unreviewed)"),
        "{summary_prompt}"
    );
    assert!(summary_prompt.contains("Moonbase"));
    assert!(summary_prompt.contains("cache writer has filed"));
    let daily = load_state(&dir.path().join("daily-summaries/state.json")).expect("state");
    assert!(daily.channels[WRITE_CHANNEL].pending_question.is_none());
    assert_eq!(
        daily.channels[WRITE_CHANNEL].learned_terms,
        vec!["Moonbase".to_owned()]
    );
    // Day two's receipt is day two's: one reply read for one model call,
    // both learned terms in the warm-up it names, and nothing left to learn.
    let calibration = &daily.channels[WRITE_CHANNEL].calibration;
    assert_eq!(calibration.pending.term_budget_used, 1);
    assert_eq!(calibration.pending.extractions, 1);
    assert_eq!(calibration.pending.learned, vec!["Moonbase".to_owned()]);
    assert_eq!(calibration.pending.spend.model_calls, 1, "{calibration:?}");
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
    let week = vibe_talk::understanding::aggregate_by_extractor(&records)
        .into_values()
        .next()
        .expect("one extractor");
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
async fn an_unposted_intent_under_the_old_colon_key_posts_once_under_the_new_one() {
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

    // An intent a crash left behind, keyed the way the first daily build keyed
    // questions: colons the poster refuses, which is how the branch knows the
    // key provably posted nothing. Its asked time stands well before the
    // retry, so the rewritten key can say which clock built it.
    let asked_ms = base + 7_200_000;
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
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

    // One post, and the key on disk is the one the original question would
    // carry today: the seeded asked time, not the retry's, with no colon and
    // the fingerprint's fixed width. The question itself carries its real
    // post time, which is what the seven-day bound counts from.
    let posts = backend.posts.lock().expect("posts").clone();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert!(posts[0].contains("Moonbase"), "{}", posts[0]);
    let pending = load_state(&path).expect("state").channels[WRITE_CHANNEL]
        .pending_question
        .clone()
        .expect("the question still stands");
    assert!(pending.posted);
    assert!(pending.question_id.is_some());
    assert!(!pending.key.contains(':'), "{}", pending.key);
    assert_eq!(pending.key.len(), 45, "{}", pending.key);
    assert!(
        pending.key.ends_with(&format!("-{asked_ms}")),
        "the rewrite minted a retry-time identity: {}",
        pending.key
    );
    assert_eq!(pending.asked_ms, until + 1_000);
    // Posting the intent isn't reading a reply, and the receipt says so.
    let filed = load_state(&path).expect("state");
    let calibration = &filed.channels[WRITE_CHANNEL].calibration;
    assert!(calibration.pending.question_posted);
    assert_eq!(calibration.pending.extractions, 0);
    assert_eq!(
        calibration.pending.unattempted,
        vec![vibe_talk::glossary_calibration::UnattemptedTerm {
            term: "Moonbase".to_owned(),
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
    assert_eq!(backend.posts.lock().expect("posts").len(), 1);
    let again = load_state(&path).expect("state").channels[WRITE_CHANNEL]
        .pending_question
        .clone()
        .expect("the question still stands unanswered");
    assert_eq!(again.key, pending.key);
    assert_eq!(again.question_id, pending.question_id);
    assert!(again.posted);
}

/// `#3461`: a cap that defers a standing term and then covers none of the
/// summary's unknowns leaves both halves named in the receipt, where the
/// old state only carried a budget remainder that learning never spent from.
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
    ]);
    let report = run_pass(&state, until).await.expect("daily pass");
    assert_eq!((report.due, report.summarised, report.failed), (1, 1, 0));
    assert_eq!(
        backend.posts.lock().expect("posts").len(),
        0,
        "no new question"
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
            reason: UnattemptedReason::TermCap
        }]
    );
    let learning = calibration.learning.as_ref().expect("learning ran");
    assert_eq!(learning.term_budget_used, 0);
    assert_eq!(learning.spend.model_calls, 0);
    assert_eq!(
        learning.unattempted,
        vec![
            UnattemptedTerm {
                term: "delta".to_owned(),
                reason: UnattemptedReason::TermCap
            },
            UnattemptedTerm {
                term: "epsilon".to_owned(),
                reason: UnattemptedReason::TermCap
            },
        ],
        "capped terms aren't misses, and nobody asked about them either"
    );
    assert!(learning.question_terms.is_empty());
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
        },
        vibe_talk::glossary_dynamic::DEFAULT_MAX_BYTES,
    )
    .expect("file the learned row");
    let mut daily = DailyState {
        v: 1,
        channels: std::collections::BTreeMap::new(),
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
    // on disk. The cap charge names the term the learned row settled.
    let at_model = model.states.lock().expect("states");
    let held = &at_model[0].channels[WRITE_CHANNEL];
    assert_eq!(held.calibration.pending.term_budget_used, 1);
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

    // Inside the post, the summarised day, the question intent and the
    // learning that produced it stand together. This is the shape a crash
    // between the post and the final save used to file as no learning.
    let at_post = backend.states_at_post.lock().expect("states");
    assert_eq!(at_post.len(), 1, "one question posted");
    let held = &at_post[0].channels[WRITE_CHANNEL];
    assert_eq!(held.outcome, "summarised");
    let intent = held.pending_question.as_ref().expect("the intent stands");
    assert_eq!(intent.terms, vec!["Moonbase".to_owned()]);
    assert!(!intent.posted, "the intent rides ahead of its own post");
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
    assert!(held.pending_question.as_ref().is_some_and(|q| q.posted));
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
const HOUR: i64 = 3_600_000;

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
