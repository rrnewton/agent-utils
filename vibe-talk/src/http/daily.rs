//! Unattended daily Discuss summaries and the glossary cycle they drive.
//! `#3233 vibe-talk-glossary-calibration`.
//!
//! The job stays off until `[summaries] daily_channels` names a channel.
//! Each named channel then gets at most one summary call per 24 hours over
//! the prior day, and a failed attempt still uses that day's turn: the
//! attempt time is filed before the model is asked, so a broken backend
//! can't turn a 15-minute check into a retry storm. A success becomes the
//! channel's current Discuss summary, with the summary it replaced kept in
//! the timeline, and the job marks nothing read — its fetch takes the read
//! scope, which writes no read state of its own.
//!
//! Unknown terms go through the same cache-and-documents lookup a reader's
//! WTF? press uses, capped per channel per day. Asking the coding agent
//! needs its own switch, because that posts unattended in the bot's name;
//! where it's on, one batched question per channel stands at a time and a
//! later run extracts sourced definitions from the reply. Learned entries
//! then join later warm-ups through [`super::api::discuss_warmup`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::api;
use crate::auth::Scope;
use crate::model::{ChannelId, ChannelInfo, Message};
use crate::state::AppState;
use crate::store::StateStore as _;

/// How long one channel waits between daily attempts, success or failure.
pub const DAILY_INTERVAL_MS: i64 = 24 * 60 * 60 * 1_000;
/// How often the scheduler looks for a due channel.
pub const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// How long an unanswered glossary question blocks a new one.
const PENDING_QUESTION_MS: i64 = 7 * DAILY_INTERVAL_MS;
/// The state file's directory under the deployment's state directory.
const STATE_SUBDIR: &str = "daily-summaries";
/// The state file itself. One file, because channels are its entries and
/// nothing fixed shares the directory with it.
const STATE_FILE: &str = "state.json";

/// One batched glossary question still waiting for its coding agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingQuestion {
    /// The question message's id, where the provider named one.
    pub question_id: Option<String>,
    /// When the question was posted, in Unix milliseconds.
    pub asked_ms: i64,
    /// Terms the deeper search couldn't define.
    pub terms: Vec<String>,
}

/// What the daily job last did for one channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelState {
    /// When the last attempt began. This is the retry bound.
    pub last_attempt_ms: Option<i64>,
    /// When the last attempt succeeded, an empty day included.
    pub last_success_ms: Option<i64>,
    /// The period the last attempt covered, as `[from_ms, until_ms)`.
    pub period: Option<(i64, i64)>,
    /// Messages the last summary read.
    pub messages: usize,
    /// Whether the cache walk couldn't prove it reached the period's start.
    pub truncated: bool,
    /// `summarised`, `empty`, or `failed`.
    pub outcome: String,
    /// The last failure, redacted. Cleared by the next success.
    pub failure: Option<String>,
    /// Unknown terms the last summary reported.
    pub unknown_terms: Vec<String>,
    /// Terms defined by the deeper search or an agent reply on the last run.
    pub learned_terms: Vec<String>,
    /// Glossary failures on the last run, redacted and bounded.
    pub glossary_failures: Vec<String>,
    /// A glossary question still standing, where asking is enabled.
    pub pending_question: Option<PendingQuestion>,
}

/// The daily job's whole durable state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyState {
    /// State shape version.
    pub v: u32,
    /// One entry per channel id the job has attempted.
    pub channels: BTreeMap<String, ChannelState>,
}

/// What one scheduler pass did, for logs and tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    /// Channels whose turn had come.
    pub due: usize,
    /// Summaries filed.
    pub summarised: usize,
    /// Due channels with nothing in their period.
    pub empty: usize,
    /// Due channels whose attempt failed visibly.
    pub failed: usize,
}

fn state_path(state: &AppState) -> Option<PathBuf> {
    crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref())
        .map(|dir| dir.join(STATE_SUBDIR).join(STATE_FILE))
}

/// Read the daily state. A missing file is a job that hasn't run; a file
/// that doesn't parse is an error, because guessing would spend calls the
/// attempt bound was supposed to prevent.
///
/// # Errors
///
/// A sentence naming the unreadable or malformed state file.
pub fn load_state(path: &Path) -> Result<DailyState, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| {
            format!(
                "daily summary state {} doesn't parse: {error}",
                path.display()
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DailyState {
            v: 1,
            channels: BTreeMap::new(),
        }),
        Err(error) => Err(format!(
            "daily summary state {} can't be read: {error}",
            path.display()
        )),
    }
}

/// File the daily state by writing beside it and renaming, so a crash can't
/// leave half a JSON document where the attempt bound used to be.
///
/// # Errors
///
/// A sentence naming the state file that couldn't be written.
pub fn save_state(path: &Path, daily: &DailyState) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("daily summary state {} has no directory", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("daily summary state directory can't be made: {error}"))?;
    let text = serde_json::to_string_pretty(daily)
        .map_err(|error| format!("daily summary state can't be written: {error}"))?;
    let temporary = parent.join(format!(".{STATE_FILE}.{}", std::process::id()));
    std::fs::write(&temporary, text)
        .map_err(|error| format!("daily summary state can't be written: {error}"))?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("daily summary state can't be filed: {error}")
    })
}

/// The channels `[summaries] daily_channels` names, in the server's own
/// channel order and each once. Patterns match the id or configured label,
/// exactly as per-channel glossaries do.
#[must_use]
pub fn daily_channels(state: &AppState) -> Vec<ChannelInfo> {
    let named = &state.config.summaries.daily_channels;
    if named.is_empty() {
        return Vec::new();
    }
    state
        .all_channels()
        .into_iter()
        .filter(|channel| {
            named.iter().any(|pattern| {
                crate::catchup::channel_pattern_matches(pattern, channel.id.as_str())
                    || crate::catchup::channel_pattern_matches(pattern, &channel.label)
            })
        })
        .collect()
}

/// Whether `channel`'s turn has come at `now_ms`.
#[must_use]
pub fn due(channel: Option<&ChannelState>, now_ms: i64) -> bool {
    channel
        .and_then(|held| held.last_attempt_ms)
        .is_none_or(|attempt| now_ms.saturating_sub(attempt) >= DAILY_INTERVAL_MS)
}

/// Counts for `/healthz`: no channel id or label leaves this function,
/// because that endpoint is unauthenticated.
#[must_use]
pub fn health(state: &AppState) -> serde_json::Value {
    let channels = daily_channels(state);
    let configured = state.config.summaries.daily_channels.len();
    if configured == 0 {
        return serde_json::json!({"enabled": false, "channels": 0});
    }
    // A named channel discovery hasn't registered yet, or a state file that
    // doesn't parse, must not read as a healthy job with nothing to do.
    let loaded = state_path(state).map(|path| load_state(&path));
    let state_error = matches!(&loaded, Some(Err(_))) || loaded.is_none();
    let daily = loaded.and_then(Result::ok).unwrap_or_default();
    let held: Vec<&ChannelState> = channels
        .iter()
        .filter_map(|channel| daily.channels.get(channel.id.as_str()))
        .collect();
    serde_json::json!({
        "enabled": true,
        "channels": channels.len(),
        "configured": configured,
        "state_error": state_error,
        "attempted": held.len(),
        "failed": held.iter().filter(|one| one.outcome == "failed").count(),
        "glossary_failures": held.iter().map(|one| one.glossary_failures.len()).sum::<usize>(),
        "pending_questions": held.iter().filter(|one| one.pending_question.is_some()).count(),
        "last_success_ms": held.iter().filter_map(|one| one.last_success_ms).max(),
        "last_attempt_ms": held.iter().filter_map(|one| one.last_attempt_ms).max(),
    })
}

/// Run the daily job until the server stops. The caller in `main` waits for
/// the startup probe and cache checks first, as the other background readers
/// do, and only spawns this where channels are named.
pub async fn run_forever(state: AppState) {
    let channels = daily_channels(&state);
    tracing::info!(
        channels = channels.len(),
        max_messages = state.config.summaries.daily_max_messages,
        glossary_terms = state.config.summaries.daily_glossary_terms,
        ask_coding_agent = state.config.summaries.daily_ask_coding_agent,
        "daily Discuss summaries are ON: at most one summary call per named channel per 24 hours"
    );
    let mut every = tokio::time::interval(CHECK_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        match run_pass(&state, crate::store::now_ms()).await {
            Ok(report) if report.due > 0 => tracing::info!(
                due = report.due,
                summarised = report.summarised,
                empty = report.empty,
                failed = report.failed,
                "daily Discuss summary pass finished"
            ),
            Ok(_) => {}
            Err(why) => tracing::error!(why = %why, "daily Discuss summary pass FAILED"),
        }
    }
}

/// One scheduler pass at `now_ms`: every due channel in turn, never two
/// model calls at once.
///
/// The attempt is filed before a channel's work begins. That ordering is
/// the whole retry policy — success, an empty day, a model refusal, and a
/// crash midway all wait the same 24 hours for the next attempt.
///
/// # Errors
///
/// Only where the job can't run safely at all: no state directory, no side
/// agent, or state it can't read or file. One channel's failure is recorded
/// on that channel and doesn't stop the others.
pub async fn run_pass(state: &AppState, now_ms: i64) -> Result<PassReport, String> {
    let channels = daily_channels(state);
    if channels.is_empty() {
        return Ok(PassReport::default());
    }
    if state.catchup_summarizer.is_none() {
        return Err("daily summaries need the LLM summarizer backend ([summaries.llm])".to_owned());
    }
    let path = state_path(state).ok_or_else(|| {
        "daily summaries need [storage] path, so attempts and Discuss records persist".to_owned()
    })?;
    let mut daily = load_state(&path)?;
    daily.v = 1;
    let mut report = PassReport::default();
    for channel in channels {
        if !due(daily.channels.get(channel.id.as_str()), now_ms) {
            continue;
        }
        report.due += 1;
        let held = daily
            .channels
            .entry(channel.id.as_str().to_owned())
            .or_default();
        held.last_attempt_ms = Some(now_ms);
        held.period = Some((now_ms.saturating_sub(DAILY_INTERVAL_MS), now_ms));
        held.glossary_failures.clear();
        held.learned_terms.clear();
        // Filed before the fetch, the model, or any post. A failure to file
        // it stops the pass, because running without the bound is worse
        // than missing a day.
        save_state(&path, &daily)?;
        let outcome = run_channel(state, &channel, now_ms, &path, &mut daily).await;
        let held = daily
            .channels
            .get_mut(channel.id.as_str())
            .expect("the attempt just filed this channel");
        match outcome {
            Ok(()) if held.outcome == "empty" => report.empty += 1,
            Ok(()) => report.summarised += 1,
            Err(why) => {
                report.failed += 1;
                held.outcome = "failed".to_owned();
                held.failure = Some(crate::diagnostics::redacted(&why, state));
                tracing::error!(
                    channel = %channel.id,
                    why = %held.failure.as_deref().unwrap_or(""),
                    "daily Discuss summary FAILED; the next attempt waits 24 hours"
                );
            }
        }
        save_state(&path, &daily)?;
    }
    Ok(report)
}

fn period_label(state: &AppState, from_ms: i64, until_ms: i64) -> String {
    let render = |ms: i64| {
        jiff::Timestamp::from_millisecond(ms).map_or_else(
            |_| crate::clock::iso_from_ms(ms),
            |instant| {
                state
                    .config
                    .timezone
                    .at(instant)
                    .strftime("%Y-%m-%d %H:%M")
                    .to_string()
            },
        )
    };
    format!(
        "{} to {} ({})",
        render(from_ms),
        render(until_ms),
        state.config.timezone.name()
    )
}

async fn run_channel(
    state: &AppState,
    channel: &ChannelInfo,
    until_ms: i64,
    path: &Path,
    daily: &mut DailyState,
) -> Result<(), String> {
    let from_ms = until_ms.saturating_sub(DAILY_INTERVAL_MS);
    // Replies to an earlier glossary question first, so a definition the
    // coding agent already gave can warm up today's summary.
    resolve_pending(state, channel, until_ms, daily).await;

    let agent = state
        .catchup_summarizer
        .clone()
        .ok_or_else(|| "the side agent went away".to_owned())?;
    let max_messages = state.config.summaries.daily_max_messages;
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(crate::ops::catchup_fetch(
            state,
            Scope::Read,
            channel.id.as_str(),
            crate::threads::TimelineView::Flat,
            None,
            max_messages,
        ))
        .await
        .map_err(|error| error.to_string())?;
    let fetched_count = fetched.messages.len();
    let messages: Vec<Message> = fetched
        .messages
        .into_iter()
        .filter(|message| {
            message
                .created_ms()
                .is_some_and(|at| at >= from_ms && at < until_ms)
        })
        .collect();
    let owner = crate::owner::Owner::of(state);
    let substantive = messages
        .iter()
        .any(|message| !owner.is_owner(message.author_id.as_str()));
    let held = daily
        .channels
        .get_mut(channel.id.as_str())
        .expect("the attempt just filed this channel");
    held.messages = messages.len();
    held.truncated = fetched.truncated
        || (fetched_count >= max_messages
            && messages
                .first()
                .and_then(Message::created_ms)
                .is_some_and(|at| at > from_ms));
    if !substantive {
        held.outcome = "empty".to_owned();
        held.failure = None;
        held.last_success_ms = Some(until_ms);
        held.unknown_terms.clear();
        return Ok(());
    }
    let truncated = held.truncated;

    let built = crate::catchup::build_daily_context(
        &messages,
        &fetched.read,
        &owner,
        &period_label(state, from_ms, until_ms),
    );
    let (prompt, warmup, warmup_fingerprint) =
        api::with_discuss_warmup(state, channel.id.as_str(), &built.prompt);
    let system = crate::catchup::DAILY_SYSTEM_PROMPT;
    let model_began = std::time::Instant::now();
    let raw = agent
        .complete_prompt(system, &prompt)
        .await
        .map_err(|error| error.to_string())?;
    let model_ms = u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (raw, unknown_terms) = crate::catchup::split_unknown_terms(&raw);
    if crate::catchup::product_ops_sections(&raw).is_none() {
        return Err(
            "the daily summary didn't keep exactly the '## Product changes' and \
             '## Ops and infrastructure' sections, so nothing was filed"
                .to_owned(),
        );
    }

    let by_id: std::collections::HashMap<&str, &Message> = messages
        .iter()
        .map(|message| (message.id.as_str(), message))
        .collect();
    let sent: std::collections::HashSet<crate::model::MessageId> =
        messages.iter().map(|message| message.id.clone()).collect();
    let provider = channel
        .provider
        .clone()
        .unwrap_or_else(|| "discord".to_owned());
    let cite = |id: &crate::model::MessageId| -> Option<(String, String, bool)> {
        let message = by_id.get(id.as_str())?;
        // The prompt says never cite the owner. An unattended summary gets
        // no benefit from keeping a citation that broke the rule.
        if owner.is_owner(message.author_id.as_str()) {
            return None;
        }
        let address = crate::catchup::message_link(
            &provider,
            channel.id.as_str(),
            "flat",
            None,
            id,
            message.thread.as_ref().map(|thread| thread.id.as_str()),
        );
        let time = if message.spoken_time.is_empty() {
            message.timestamp.clone()
        } else {
            message.spoken_time.clone()
        };
        Some((time, address, true))
    };
    let (text, cited_ids) = crate::catchup::shape_answer(&raw, &sent, cite);
    let trusted: std::collections::HashSet<String> = cited_ids
        .iter()
        .filter_map(|id| cite(id).map(|(_, address, _)| address))
        .collect();
    let text_html = crate::render::body_html_catchup(
        &text,
        crate::render::markup_for(&state.config, channel),
        &trusted,
    );
    let covered_ids: Vec<crate::model::MessageId> = messages
        .iter()
        .filter(|message| !owner.is_owner(message.author_id.as_str()))
        .map(|message| message.id.clone())
        .collect();
    let footer_links: Vec<crate::contract::CatchupFooterLink> = cited_ids
        .iter()
        .filter_map(|id| {
            by_id
                .get(id.as_str())
                .map(|message| crate::contract::CatchupFooterLink {
                    id: id.clone(),
                    label: api::catchup_label(message),
                    thread_id: message.thread.as_ref().map(|thread| thread.id.clone()),
                })
        })
        .collect();
    let model = state
        .catchup_model
        .as_deref()
        .unwrap_or_else(|| agent.backend())
        .to_owned();
    let summary = crate::contract::DiscussSummary {
        view: "daily".to_owned(),
        since_ms: Some(from_ms),
        window: crate::contract::CatchupWindow {
            count: messages.len(),
            unread_count: built.unread_ids.len(),
            read_count: messages.len().saturating_sub(built.unread_ids.len()),
            from_id: messages.first().map(|message| message.id.clone()),
            through_id: messages.last().map(|message| message.id.clone()),
            truncated,
            noise_hidden: 0,
            fetch_blocked: fetched.fetch_blocked,
        },
        covered_ids,
        cited_ids,
        fresh_ids: Vec::new(),
        // A daily summary doesn't offer to mark its whole day read. The
        // reader's read state isn't the job's to move, by button or otherwise.
        markable_ids: Vec::new(),
        footer_links,
        text,
        text_html,
        unknown_terms: unknown_terms.clone(),
        backend: agent.backend().to_owned(),
        model: model.clone(),
        stamp: crate::contract::CatchupStamp {
            context_ms: 0,
            model_ms,
            first_token_ms: None,
            total_ms: model_ms,
            input_tokens: None,
            output_tokens: None,
            input_chars: system.chars().count() + prompt.chars().count(),
            output_chars: raw.chars().count(),
            unknown_term_count: unknown_terms.len(),
        },
        created_ms: until_ms,
    };
    let channel_key = ChannelId(channel.id.as_str().to_owned());
    let mut record = state
        .store
        .discuss_record(&channel_key, "")
        .await
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    if let Some(old) = record.current_summary.take() {
        record
            .timeline
            .push(crate::contract::DiscussEntry::Summary {
                summary: Box::new(old),
            });
    }
    record.current_summary = Some(summary);
    state
        .store
        .put_discuss_record(&channel_key, "", &record)
        .await
        .map_err(|error| error.to_string())?;

    if state.config.summaries.catchup_unknown_terms_log {
        if let Some(state_dir) =
            crate::unknown_terms_log::state_dir_of(state.config.storage.path.as_deref())
        {
            let record = crate::unknown_terms_log::UnknownTermsRecord {
                time: jiff::Timestamp::now().to_string(),
                scope: format!("{}/daily", channel.id),
                model,
                unknown_terms: unknown_terms.clone(),
                unknown_term_count: unknown_terms.len(),
                warmup_fingerprint,
            };
            let path = crate::unknown_terms_log::log_path(&state_dir);
            if let Err(error) = crate::unknown_terms_log::append_record(
                &path,
                &record,
                crate::unknown_terms_log::DEFAULT_MAX_BYTES,
            ) {
                tracing::warn!(error = %error, "daily unknown-terms log append failed");
            }
        }
    }
    tracing::info!(
        channel = %channel.id,
        messages = messages.len(),
        truncated,
        unknown_terms = unknown_terms.len(),
        warmup_chars = warmup.chars().count(),
        model_ms,
        "daily Discuss summary filed"
    );
    let held = daily
        .channels
        .get_mut(channel.id.as_str())
        .expect("the attempt just filed this channel");
    held.outcome = "summarised".to_owned();
    held.failure = None;
    held.last_success_ms = Some(until_ms);
    held.unknown_terms = unknown_terms.clone();

    // The summary stands before the glossary cycle spends anything else, so
    // a crash during a lookup doesn't leave the receipt calling the day old.
    save_state(path, daily)?;
    learn_terms(state, channel, until_ms, &messages, &unknown_terms, daily).await;
    // A posted glossary question is filed at once. Losing it to a crash
    // would let a later day ask the same channel the same thing again.
    save_state(path, daily)?;
    Ok(())
}

fn note_glossary_failure(state: &AppState, held: &mut ChannelState, why: String) {
    // Bounded, because this file is a standing receipt rather than a log.
    if held.glossary_failures.len() < 10 {
        held.glossary_failures
            .push(crate::diagnostics::redacted(&why, state));
    }
}

async fn resolve_pending(
    state: &AppState,
    channel: &ChannelInfo,
    now_ms: i64,
    daily: &mut DailyState,
) {
    let Some(pending) = daily
        .channels
        .get(channel.id.as_str())
        .and_then(|held| held.pending_question.clone())
    else {
        return;
    };
    let mut unresolved = Vec::new();
    for term in &pending.terms {
        match api::extract_glossary_reply(
            state,
            Scope::Read,
            channel.id.as_str(),
            term,
            pending.question_id.as_deref(),
            pending.asked_ms,
        )
        .await
        {
            Ok(Some(_)) => {
                if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                    if !held.learned_terms.contains(term) {
                        held.learned_terms.push(term.clone());
                    }
                }
            }
            Ok(None) => unresolved.push(term.clone()),
            Err(why) => {
                unresolved.push(term.clone());
                if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                    note_glossary_failure(
                        state,
                        held,
                        format!("extracting {term:?} from the agent reply failed: {why}"),
                    );
                }
            }
        }
    }
    if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
        held.pending_question = if unresolved.is_empty()
            || now_ms.saturating_sub(pending.asked_ms) >= PENDING_QUESTION_MS
        {
            None
        } else {
            Some(PendingQuestion {
                terms: unresolved,
                ..pending
            })
        };
    }
}

async fn learn_terms(
    state: &AppState,
    channel: &ChannelInfo,
    now_ms: i64,
    messages: &[Message],
    unknown_terms: &[String],
    daily: &mut DailyState,
) {
    let cap = state.config.summaries.daily_glossary_terms;
    if cap == 0 {
        return;
    }
    let reviewed = api::reviewed_glossary_entries(state, Some(channel.id.as_str()));
    let learned = api::dynamic_glossary_entries(state);
    let candidates: Vec<String> = unknown_terms
        .iter()
        .filter(|term| {
            !term.trim().is_empty()
                && term.chars().count() <= crate::glossary_dynamic::MAX_SELECTION_CHARS
                && term.split_whitespace().count() <= crate::glossary_dynamic::MAX_TERM_WORDS
                && !reviewed
                    .iter()
                    .any(|held| held.term.eq_ignore_ascii_case(term))
                && crate::glossary_dynamic::find(&learned, term).is_none()
        })
        .take(cap)
        .cloned()
        .collect();
    let mut unresolved = Vec::new();
    for term in candidates {
        let context = messages
            .iter()
            .find(|message| {
                message
                    .content
                    .to_lowercase()
                    .contains(&term.to_lowercase())
            })
            .map(|message| {
                message
                    .content
                    .chars()
                    .take(crate::glossary_dynamic::MAX_CONTEXT_CHARS)
                    .collect::<String>()
            })
            .unwrap_or_default();
        let body = crate::contract::GlossaryLookupRequest {
            selected: term.clone(),
            message_id: None,
            context: Some(context.clone()),
        };
        let mut record = crate::glossary_lookup_log::LookupRecord {
            v: crate::glossary_lookup_log::RECORD_VERSION,
            ts: jiff::Timestamp::now().to_string(),
            engine: crate::glossary_lookup_log::ENGINE.to_owned(),
            channel: channel.id.as_str().to_owned(),
            selected: term.clone(),
            context,
            ..crate::glossary_lookup_log::LookupRecord::default()
        };
        match api::glossary_lookup_answer(state, channel.id.as_str(), &body, None, &mut record)
            .await
        {
            Ok(answer) if answer.state == "found" => {
                if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                    if !held.learned_terms.contains(&answer.term) {
                        held.learned_terms.push(answer.term);
                    }
                }
            }
            Ok(_) => unresolved.push(term),
            Err(error) => {
                unresolved.push(term.clone());
                if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                    note_glossary_failure(
                        state,
                        held,
                        format!("deeper search for {term:?} failed: {}", error.summary()),
                    );
                }
            }
        }
    }
    if unresolved.is_empty() || !state.config.summaries.daily_ask_coding_agent {
        return;
    }
    if daily
        .channels
        .get(channel.id.as_str())
        .is_some_and(|held| held.pending_question.is_some())
    {
        return;
    }
    ask_coding_agent(state, channel, now_ms, unresolved, daily).await;
}

async fn ask_coding_agent(
    state: &AppState,
    channel: &ChannelInfo,
    now_ms: i64,
    terms: Vec<String>,
    daily: &mut DailyState,
) {
    if !channel.writable {
        if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
            note_glossary_failure(
                state,
                held,
                "the coding agent wasn't asked, because this channel isn't writable".to_owned(),
            );
        }
        return;
    }
    let list = terms
        .iter()
        .map(|term| format!("- {term}"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!(
        "The daily Discuss summary couldn't define these terms from the channel history or \
         fetched documents. Please define each one in one sentence, in a single reply, so \
         the glossary can learn them for future summaries:\n\n{list}"
    );
    // One deterministic key per channel and attempt, so a lost answer can't
    // make a later retry of this same post speak twice where the provider
    // supports idempotent posts. There is no retry here in any case.
    let key = format!("daily-glossary:{}:{now_ms}", channel.id);
    match crate::ops::reply_scoped(
        state,
        channel.id.as_str(),
        &text,
        None,
        None,
        false,
        false,
        None,
        Some(&key),
    )
    .await
    {
        Ok((_, posted, _)) => {
            if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                held.pending_question = Some(PendingQuestion {
                    question_id: Some(posted.id.as_str().to_owned()),
                    asked_ms: now_ms,
                    terms,
                });
            }
        }
        Err(error) => {
            if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
                note_glossary_failure(
                    state,
                    held,
                    format!("asking the coding agent failed: {error}"),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_attempt_still_uses_the_days_turn() {
        let failed = ChannelState {
            last_attempt_ms: Some(1_000_000),
            outcome: "failed".to_owned(),
            failure: Some("the model refused".to_owned()),
            ..ChannelState::default()
        };
        assert!(!due(Some(&failed), 1_000_000 + DAILY_INTERVAL_MS - 1));
        assert!(due(Some(&failed), 1_000_000 + DAILY_INTERVAL_MS));
        assert!(due(None, 0));
    }

    #[test]
    fn state_round_trips_and_a_malformed_file_is_refused() {
        let dir = crate::testing::TempDir::new("daily-state");
        let path = dir.path().join("daily-summaries/state.json");
        let mut daily = DailyState {
            v: 1,
            channels: BTreeMap::new(),
        };
        daily.channels.insert(
            "c1".to_owned(),
            ChannelState {
                last_attempt_ms: Some(42),
                outcome: "failed".to_owned(),
                ..ChannelState::default()
            },
        );
        save_state(&path, &daily).expect("file the state");
        assert_eq!(load_state(&path).expect("read it back"), daily);
        std::fs::write(&path, "not json").expect("break it");
        assert!(
            load_state(&path).is_err(),
            "guessing at broken state would spend calls the bound prevents"
        );
    }
}
