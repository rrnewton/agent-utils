//! Unattended daily Discuss summaries and the glossary cycle they drive.
//! `#3233 vibe-talk-glossary-calibration`.
//!
//! The job stays off until `[summaries] daily_channels` names a channel.
//! Each named channel then gets at most four summary chunks plus a merge per 24 hours over
//! the prior day, and a failed attempt still uses that day's turn: the
//! attempt time is filed before the model is asked, so a broken backend
//! can't turn a 15-minute check into a retry storm. A success becomes the
//! channel's current Discuss summary, with the summary it replaced kept in
//! the timeline, and the job moves no read state that stood before it ran —
//! its fetch takes the read scope, which writes no read state of its own, so
//! covered messages keep their bits and the owner's undecided messages stay
//! undecided. A glossary question the job posts is new rather than moved:
//! the owner's standing mark-own setting decides where it starts, as it does
//! for every post this server makes (`#549 own-read-stored`).
//!
//! The glossary loop itself lives in [`crate::glossary_calibration`]
//! (`#3461`): answers in the weekly definition threads, the warm-up,
//! and learning from unknown terms through the same cache-and-documents
//! lookup a reader's WTF? press uses, capped per channel per day. This
//! module schedules those steps around the fetch and the model calls
//! and files the receipt they return, which names what calibration
//! spent and what it left unattempted.
//!
//! Enabling Daily enables the whole cycle, asking included, and
//! `daily_ask_coding_agent` is the kill switch rather than a second
//! opt-in (`#3455`). A deployment whose Daily state already exists was
//! enabled under the old default, though, so an absent key there keeps
//! asking off until an operator writes it. The state file records
//! which default it began under, which is what keeps an upgrade from
//! starting unattended posts on a live instance nobody touched.
//!
//! A run that summarised, found no substantive rows held, or couldn't prove a quiet period also writes one understanding
//! record (`#3447 daily-understanding-metric`, [`crate::understanding`]), so
//! the unknown-term count keeps the denominators it came from. The record is
//! written after the summary stands and a failure to write it never fails
//! the summary: a missing day reads as no data, which is honest, while a
//! lost summary wouldn't be.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::api;
use crate::auth::Scope;
use crate::model::{ChannelId, ChannelInfo};
use crate::state::AppState;

/// How long one channel waits between daily attempts, success or failure.
pub const DAILY_INTERVAL_MS: i64 = 24 * 60 * 60 * 1_000;
/// How often the scheduler looks for a due channel.
pub const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// The state file's directory under the deployment's state directory.
const STATE_SUBDIR: &str = "daily-summaries";
/// The state file itself. One file, because channels are its entries and
/// nothing fixed shares the directory with it.
const STATE_FILE: &str = "state.json";

pub use crate::glossary_calibration::PendingQuestion;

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
    /// Normalised terms already put to this channel, so an unanswered term
    /// doesn't become a weekly unattended post forever.
    #[serde(default)]
    pub asked_terms: Vec<String>,
    /// Envelope batches still waiting on their coding agent (`#3455`),
    /// oldest first. Each names the weekly thread it stands in, so a
    /// request survives its week and a late answer counts.
    #[serde(default)]
    pub pending_requests: Vec<crate::definition_requests::PendingDefinitionRequest>,
    /// How often each term has been asked, and what came of the last ask.
    #[serde(default)]
    pub definition_attempts: Vec<crate::definition_requests::TermAttempt>,
    /// Time between the previous period's end and this one's start.
    #[serde(default)]
    pub gap_ms: i64,
    /// What calibration spent and left unattempted on the last run
    /// (`#3461`). Absent fields read as a run from before the receipt,
    /// so an older state file keeps its questions and its attempt bound.
    #[serde(default)]
    pub calibration: crate::glossary_calibration::CalibrationReceipt,
}

/// The daily job's whole durable state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyState {
    /// State shape version.
    pub v: u32,
    /// One entry per channel id the job has attempted.
    pub channels: BTreeMap<String, ChannelState>,
    /// What an absent `daily_ask_coding_agent` means here. A state file
    /// this build creates records `true`, because enabling Daily
    /// enables the whole cycle; a file an older build wrote carries
    /// nothing, and that absence keeps asking off until an operator
    /// writes the key (`#3455`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asking_default: Option<bool>,
}

/// Whether asking is on, from the switch and the state file together.
/// An operator's written key always wins, in either direction.
#[must_use]
pub fn asking_enabled(state: &AppState, daily: &DailyState) -> bool {
    state
        .config
        .summaries
        .daily_ask_coding_agent
        .unwrap_or_else(|| daily.asking_default.unwrap_or(false))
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
    /// Quiet in cache, coverage can't prove silence.
    pub quiet_unproven: usize,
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
        Ok(text) => {
            let daily: DailyState = serde_json::from_str(&text).map_err(|error| {
                format!(
                    "daily summary state {} doesn't parse: {error}",
                    path.display()
                )
            })?;
            if daily.v != 1 {
                return Err(format!(
                    "daily summary state {} has version {}, not 1",
                    path.display(),
                    daily.v
                ));
            }
            Ok(daily)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DailyState {
            v: 1,
            channels: BTreeMap::new(),
            // A fresh deployment: naming daily channels is the opt-in
            // for the whole cycle. Only a run files this, so reading
            // health on a server that never ran Daily creates nothing.
            asking_default: Some(true),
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
    {
        use std::io::Write as _;
        let mut file = std::fs::File::create(&temporary)
            .map_err(|error| format!("daily summary state can't be written: {error}"))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("daily summary state can't be written: {error}"))?;
    }
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("daily summary state can't be filed: {error}")
    })?;
    std::fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| format!("daily summary state directory can't be synced: {error}"))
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

/// Whether the config names this channel for daily summaries.
#[must_use]
pub fn is_daily_channel(state: &AppState, channel_id: &str) -> bool {
    daily_channels(state)
        .iter()
        .any(|channel| channel.id.as_str() == channel_id)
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
        "unmatched": state.config.summaries.daily_channels.iter().filter(|pattern| {
            !state.all_channels().iter().any(|channel| {
                crate::catchup::channel_pattern_matches(pattern, channel.id.as_str())
                    || crate::catchup::channel_pattern_matches(pattern, &channel.label)
            })
        }).count(),
        "summarizer": state.catchup_summarizer.is_some(),
        "startup_ready": state.startup_probe.phase().is_ready(),
        "state_error": state_error,
        "attempted": held.len(),
        "quiet_unproven": held.iter().filter(|one| one.outcome == "quiet_unproven").count(),
        "failed": held.iter().filter(|one| one.outcome == "failed" || (one.last_attempt_ms.is_some() && one.outcome.is_empty())).count(),
        "glossary_failures": held.iter().map(|one| one.glossary_failures.len()).sum::<usize>(),
        "pending_questions": held.iter().filter(|one| one.pending_question.is_some()).count(),
        "pending_definition_requests": held.iter().map(|one| one.pending_requests.len()).sum::<usize>(),
        "ask_coding_agent": asking_enabled(state, &daily),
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
        ask_coding_agent = ?state.config.summaries.daily_ask_coding_agent,
        "daily Discuss summaries are ON: at most four summary chunks plus a merge per named channel per 24 hours"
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
                quiet_unproven = report.quiet_unproven,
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
    let began = std::time::Instant::now();
    let mut report = PassReport::default();
    for channel in channels {
        let now_ms =
            now_ms.saturating_add(i64::try_from(began.elapsed().as_millis()).unwrap_or(i64::MAX));
        if !due(daily.channels.get(channel.id.as_str()), now_ms) {
            continue;
        }
        report.due += 1;
        let held = daily
            .channels
            .entry(channel.id.as_str().to_owned())
            .or_default();
        held.gap_ms = held
            .period
            .map(|(_, end)| {
                now_ms
                    .saturating_sub(DAILY_INTERVAL_MS)
                    .saturating_sub(end)
                    .max(0)
            })
            .unwrap_or(0);
        held.last_attempt_ms = Some(now_ms);
        held.outcome.clear();
        held.period = Some((now_ms.saturating_sub(DAILY_INTERVAL_MS), now_ms));
        held.glossary_failures.clear();
        held.learned_terms.clear();
        // A fresh receipt rides with the attempt, so a crash can't leave
        // yesterday's spend standing under today's period.
        held.calibration = crate::glossary_calibration::CalibrationReceipt {
            term_cap: state.config.summaries.daily_glossary_terms,
            ..crate::glossary_calibration::CalibrationReceipt::default()
        };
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
            Ok(()) if held.outcome == "quiet_unproven" => report.quiet_unproven += 1,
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

/// Lift one channel's glossary fields out of Daily's record.
fn take_glossary(
    daily: &mut DailyState,
    channel_id: &str,
) -> crate::glossary_calibration::ChannelGlossary {
    let held = daily.channels.get_mut(channel_id).expect("attempt filed");
    crate::glossary_calibration::ChannelGlossary {
        pending_question: held.pending_question.take(),
        asked_terms: std::mem::take(&mut held.asked_terms),
        pending_requests: std::mem::take(&mut held.pending_requests),
        definition_attempts: std::mem::take(&mut held.definition_attempts),
        learned_terms: std::mem::take(&mut held.learned_terms),
        glossary_failures: std::mem::take(&mut held.glossary_failures),
    }
}

fn put_glossary(
    daily: &mut DailyState,
    channel_id: &str,
    glossary: &crate::glossary_calibration::ChannelGlossary,
) {
    if let Some(held) = daily.channels.get_mut(channel_id) {
        held.pending_question = glossary.pending_question.clone();
        held.asked_terms = glossary.asked_terms.clone();
        held.pending_requests = glossary.pending_requests.clone();
        held.definition_attempts = glossary.definition_attempts.clone();
        held.learned_terms = glossary.learned_terms.clone();
        held.glossary_failures = glossary.glossary_failures.clone();
    }
}

/// File the glossary fields calibration is holding, with learning's
/// receipt so far where learning handed one over. That receipt has to
/// land in the question intent's own save, because the post follows it
/// and a crash there can't leave a standing question under no learning.
fn persist_glossary(
    daily: &mut DailyState,
    channel_id: &str,
    path: &Path,
    glossary: &crate::glossary_calibration::ChannelGlossary,
    learning: Option<&crate::glossary_calibration::LearningReceipt>,
) -> Result<(), String> {
    put_glossary(daily, channel_id, glossary);
    if let (Some(held), Some(learning)) = (daily.channels.get_mut(channel_id), learning) {
        held.calibration.learning = Some(learning.clone());
    }
    save_state(path, daily)
}

/// Save one calibration step's receipt before the work that follows it.
/// A failed save is logged rather than failing the day, as the summary's
/// own receipt save already was; the attempt bound stands either way.
fn file_receipt(path: &Path, daily: &DailyState, channel_id: &str, step: &str) {
    if let Err(why) = save_state(path, daily) {
        tracing::error!(channel = %channel_id, why = %why, step, "daily receipt save failed");
    }
}

async fn run_channel(
    state: &AppState,
    channel: &ChannelInfo,
    until_ms: i64,
    path: &Path,
    daily: &mut DailyState,
) -> Result<(), String> {
    let from_ms = until_ms.saturating_sub(DAILY_INTERVAL_MS);
    let began = std::time::Instant::now();
    // Settled once, before either step: the switch and the state file
    // together, so pending and learning can't disagree mid-run.
    let asking = asking_enabled(state, daily);
    // Replies to an earlier glossary question first, so a definition the
    // coding agent already gave can warm up today's summary.
    let mut glossary = take_glossary(daily, channel.id.as_str());
    let pending_receipt = {
        let mut persist =
            |held: &crate::glossary_calibration::ChannelGlossary,
             learning: Option<&crate::glossary_calibration::LearningReceipt>| {
                persist_glossary(daily, channel.id.as_str(), path, held, learning)
            };
        let describe = |error| api::glossary_resolve_error(error).summary();
        let mut host = crate::glossary_calibration::Host {
            persist: &mut persist,
            describe_resolve_error: &describe,
            asking,
        };
        crate::glossary_calibration::pending_replies(
            state,
            channel,
            until_ms,
            &mut glossary,
            &mut host,
        )
        .await
    };
    put_glossary(daily, channel.id.as_str(), &glossary);
    let glossary_used = pending_receipt.term_budget_used;
    if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
        held.calibration.pending = pending_receipt;
    }
    // Before the fetch and the model calls, so a crash there doesn't
    // lose what reading the standing question spent or settled.
    file_receipt(path, daily, channel.id.as_str(), "pending");

    let agent = state
        .catchup_summarizer
        .clone()
        .ok_or_else(|| "the side agent went away".to_owned())?;
    // The period rides in the request (`#3451 summary-shared-homes`), so
    // the fetch applies it, judges whether its limit may have cut it, and
    // returns the coverage and period noise with the window. Daily keeps
    // the policy that's really its own: the limit, and the chunks below.
    let fetched = crate::read_reason::ReadReason::Discuss
        .scope(crate::ops::catchup_fetch(
            state,
            Scope::Read,
            crate::ops::CatchupWindowRequest::channel(
                channel.id.as_str(),
                crate::threads::TimelineView::Flat,
                state.config.summaries.daily_max_messages,
            )
            .in_period(crate::ops::CatchupPeriod { from_ms, until_ms }),
        ))
        .await
        .map_err(|error| error.to_string())?;
    let period_facts = fetched
        .period
        .clone()
        .expect("a period request returns its period facts");
    let coverage = period_facts.coverage;
    let period_noise_hidden = period_facts.noise_hidden;
    let messages = fetched.messages;
    // A period whose only traffic was a definition exchange isn't this
    // state (`#3467`): the cache demonstrably held the period, and
    // calling it quiet-unproven would blame ingest for a gate working
    // as intended. It falls to the empty path below, as an owner-only
    // day does, with the record naming what the gate left out.
    if messages.is_empty() && fetched.system_hidden == 0 {
        // Visible third state (#3458 owns proof): neither success nor silence.
        let held = daily
            .channels
            .get_mut(channel.id.as_str())
            .expect("attempt filed");
        held.outcome = "quiet_unproven".to_owned();
        held.failure = Some("cache holds nothing from this period, but coverage can't prove the channel quiet; ingest may be cold or stale".to_owned());
        held.messages = 0;
        let gap_ms = held.gap_ms;
        file_understanding(
            state,
            channel,
            crate::understanding::RunFacts {
                channel: channel.id.as_str().to_owned(),
                period: (from_ms, until_ms),
                outcome: "quiet_unproven".to_owned(),
                coverage,
                gap_ms,
                // An empty period never earns the message-limit reason, so
                // this is the walk's own answer, as this path always read.
                truncated: fetched.truncation.is_truncated(),
                noise_hidden: period_noise_hidden,
                system_hidden: fetched.system_hidden,
                glossary_cap: state.config.summaries.daily_glossary_terms,
                glossary_budget_remaining: state
                    .config
                    .summaries
                    .daily_glossary_terms
                    .saturating_sub(glossary_used),
                ..crate::understanding::RunFacts::default()
            },
        );
        return Ok(());
    }
    let owner = crate::owner::Owner::of(state);
    let substantive = messages
        .iter()
        .any(|message| !owner.is_owner(message.author_id.as_str()));
    let held = daily
        .channels
        .get_mut(channel.id.as_str())
        .expect("the attempt just filed this channel");
    held.messages = messages.len();
    let mut truncation = fetched.truncation.clone();
    held.truncated = truncation.is_truncated();
    let gap_ms = held.gap_ms;
    if !substantive {
        held.outcome = "empty".to_owned();
        held.failure = None;
        held.last_success_ms = Some(until_ms);
        held.unknown_terms.clear();
        let truncated = held.truncated;
        // An empty day is data. Skipping it would let a quiet week read as
        // a week nobody measured.
        file_understanding(
            state,
            channel,
            crate::understanding::RunFacts {
                channel: channel.id.as_str().to_owned(),
                period: (from_ms, until_ms),
                outcome: "empty".to_owned(),
                coverage: coverage.clone(),
                gap_ms,
                truncated,
                period_messages_held: messages.len(),
                noise_hidden: period_noise_hidden,
                system_hidden: fetched.system_hidden,
                period_words_held: messages
                    .iter()
                    .map(|m| crate::glossary::word_count(&crate::catchup::plain_body(m)))
                    .sum(),
                glossary_cap: state.config.summaries.daily_glossary_terms,
                glossary_budget_remaining: state
                    .config
                    .summaries
                    .daily_glossary_terms
                    .saturating_sub(glossary_used),
                ..crate::understanding::RunFacts::default()
            },
        );
        return Ok(());
    }
    // What the glossary held before the model answered. A term learned
    // afterwards helps a later summary, so it mustn't flatter this one.
    let definitions = crate::glossary_resolver::snapshot(state, channel.id.as_str())
        .await
        .definitions();
    let learned_before: Vec<String> = daily
        .channels
        .get(channel.id.as_str())
        .map(|held| held.learned_terms.clone())
        .unwrap_or_default();
    let learned_from_pending = learned_before.clone();

    let period = period_label(state, from_ms, until_ms);
    let built = crate::catchup::build_daily_context(&messages, &fetched.read, &owner, &period);
    let mut chunks =
        crate::catchup::chunk_daily_contexts(&messages, &fetched.read, &owner, &period);
    // Four chunks plus a merge is the hard call bound. A day past it keeps
    // its newest chunks and says so in the prompt and saved window. The cap
    // is Daily's prompt policy, but its reason joins the fetch's own, so
    // everything below reads one truncation.
    if chunks.len() > 4 {
        truncation.add(crate::ops::CatchupTruncationReason::ChunkCap);
        chunks = chunks.split_off(chunks.len() - 4);
    }
    let shown_ids: std::collections::HashSet<&str> = chunks
        .iter()
        .flat_map(|chunk| chunk.sent_ids.iter().map(|id| id.as_str()))
        .collect();
    let shown_count = shown_ids.len();
    let truncated = truncation.is_truncated();
    if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
        held.truncated = truncated;
    }
    let note = if truncated {
        "\n\nThe server couldn't show you the whole period: older messages stood outside its \
         bound. Say what the shown messages support, and don't claim the day was quiet before them."
    } else {
        ""
    };
    // The metric's own snapshot, so the warm-up and the record can't
    // disagree about a source that moved between two glossary reads.
    let warmup = crate::glossary_calibration::discuss_warmup_from(
        state,
        channel.id.as_str(),
        &built.prompt,
        &definitions,
    );
    if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
        held.calibration.warmup = Some(warmup.receipt());
    }
    file_receipt(path, daily, channel.id.as_str(), "warmup");
    let warmup_fingerprint = warmup.fingerprint;
    let warmup_terms: Vec<String> = warmup.kept.iter().map(|term| term.term.clone()).collect();
    let warmup = warmup.text;
    let prompt = if warmup.is_empty() {
        built.prompt.clone()
    } else {
        format!("{warmup}\n\n{}", built.prompt)
    };
    let system = crate::catchup::DAILY_SYSTEM_PROMPT;
    let model_began = std::time::Instant::now();
    let raw = if chunks.len() <= 1 {
        agent
            .complete_prompt(system, &format!("{prompt}{note}"))
            .await
            .map_err(|error| error.to_string())?
    } else {
        let mut answers = Vec::with_capacity(chunks.len());
        for (index, chunk) in chunks.iter().enumerate() {
            let _ = index;
            let prompt = if !warmup.is_empty() {
                format!("{warmup}\n\n{}{note}", chunk.prompt)
            } else {
                format!("{}{note}", chunk.prompt)
            };
            answers.push(
                agent
                    .complete_prompt(system, &prompt)
                    .await
                    .map_err(|error| error.to_string())?,
            );
        }
        agent
            .complete_prompt(
                system,
                &format!(
                    "{}{note}",
                    crate::catchup::merge_prompt(&answers, shown_count)
                ),
            )
            .await
            .map_err(|error| error.to_string())?
    };
    let model_ms = u64::try_from(model_began.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (raw, parsed_unknowns) = crate::catchup::split_unknown_terms(&raw);
    let unknown_terms = parsed_unknowns.terms.clone();
    if crate::catchup::product_ops_sections(&raw).is_none() {
        return Err(
            "the daily summary didn't keep exactly the '## Product changes' and \
             '## Ops and infrastructure' sections, so nothing was filed"
                .to_owned(),
        );
    }

    let provider = state.link_provider_key(channel);
    // Every period message is citable — read, owner and warnings included,
    // and messages in older chunks the cap discarded too, so this set is
    // wider than what the model read — while anything outside the period is
    // dropped even where the cache holds it. The prompt says never cite the
    // owner, and an unattended summary gets no benefit from keeping a
    // citation that broke the rule, so Daily alone drops one outright.
    let crate::catchup::AnswerPacket {
        text,
        cited_ids,
        trusted,
        footer_links,
    } = crate::catchup::answer_packet(
        &raw,
        &messages,
        &owner,
        crate::catchup::CiteScope {
            provider: &provider,
            channel: channel.id.as_str(),
            view: "flat",
            scope_thread: None,
        },
        crate::catchup::AnswerPolicies {
            outside: crate::catchup::OutsideCites::Drop,
            owner: crate::catchup::OwnerCites::Drop,
            footer: crate::catchup::Footer::Cited,
        },
    );
    let text_html = crate::render::body_html_catchup(
        &text,
        crate::render::markup_for(&state.config, channel),
        &trusted,
    );
    // Covered keeps its ordinary Discuss meaning: unread messages only.
    // The window counts the whole day, and staleness filters by period end.
    let covered_ids: Vec<_> = built
        .unread_ids
        .iter()
        .filter(|id| shown_ids.contains(id.as_str()))
        .cloned()
        .collect();
    let model = state
        .catchup_model
        .as_deref()
        .unwrap_or_else(|| agent.backend())
        .to_owned();
    let cited_messages = cited_ids.len();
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
            noise_hidden: fetched.noise_hidden,
            system_hidden: fetched.system_hidden,
            fetch_blocked: fetched.fetch_blocked,
        },
        covered_ids,
        cited_ids,
        cited_addresses: Some({
            let mut held: Vec<_> = trusted.iter().cloned().collect();
            held.sort();
            held
        }),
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
    let lock = state.discuss_record_lock(channel.id.as_str(), "");
    let _guard = lock.lock().await;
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
    drop(_guard);

    if state.config.summaries.catchup_unknown_terms_log {
        if let Some(state_dir) =
            crate::unknown_terms_log::state_dir_of(state.config.storage.path.as_deref())
        {
            let record = crate::unknown_terms_log::UnknownTermsRecord {
                time: jiff::Timestamp::now().to_string(),
                scope: format!("{}/daily", channel.id),
                model: model.clone(),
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
    if let Err(why) = save_state(path, daily) {
        tracing::error!(channel = %channel.id, why = %why, "daily receipt save failed after summary");
    }
    let mut glossary = take_glossary(daily, channel.id.as_str());
    let learning = {
        let mut persist =
            |held: &crate::glossary_calibration::ChannelGlossary,
             learning: Option<&crate::glossary_calibration::LearningReceipt>| {
                persist_glossary(daily, channel.id.as_str(), path, held, learning)
            };
        let describe = |error| api::glossary_resolve_error(error).summary();
        let mut host = crate::glossary_calibration::Host {
            persist: &mut persist,
            describe_resolve_error: &describe,
            asking,
        };
        crate::glossary_calibration::learn_after_summary(
            state,
            channel,
            crate::glossary_calibration::LearningRequest {
                now_ms: until_ms
                    .saturating_add(i64::try_from(began.elapsed().as_millis()).unwrap_or(i64::MAX)),
                messages: &messages,
                unknowns_reported: parsed_unknowns.reported,
                unknown_terms: &unknown_terms,
                unknown_terms_cut_by_parser: parsed_unknowns
                    .listed
                    .saturating_sub(unknown_terms.len()),
                term_budget_used: glossary_used,
                period: (from_ms, until_ms),
            },
            &mut glossary,
            &mut host,
        )
        .await
    };
    put_glossary(daily, channel.id.as_str(), &glossary);
    let cycle: Vec<(String, crate::understanding::TermOutcome)> = learning
        .outcomes
        .iter()
        .map(|held| (held.term.clone(), held.outcome.clone()))
        .collect();
    if let Some(held) = daily.channels.get_mut(channel.id.as_str()) {
        held.calibration.learning = Some(learning);
    }
    // The question path already saved its receipt so far; asking off, a
    // standing question and a day with nothing unresolved post nothing,
    // so this is the save that covers them before the metric files.
    file_receipt(path, daily, channel.id.as_str(), "learning");
    let newly_learned: Vec<String> = daily
        .channels
        .get(channel.id.as_str())
        .map(|held| {
            held.learned_terms
                .iter()
                .filter(|term| !learned_before.contains(term))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let shown: Vec<crate::catchup::ShownEntry> = chunks
        .iter()
        .flat_map(|chunk| chunk.shown.clone())
        .collect();
    file_understanding(
        state,
        channel,
        crate::understanding::RunFacts {
            channel: channel.id.as_str().to_owned(),
            period: (from_ms, until_ms),
            outcome: "summarised".to_owned(),
            model,
            prompt_fingerprint: crate::understanding::fingerprint(system),
            warmup_fingerprint,
            warmup_terms,
            coverage,
            truncated,
            gap_ms,
            chunks: chunks.len(),
            unknowns_source: if chunks.len() > 1 {
                "merge".to_owned()
            } else {
                "summary".to_owned()
            },
            unknowns_reported: parsed_unknowns.reported,
            unknowns_listed: parsed_unknowns.listed,
            unknowns_capped: parsed_unknowns.capped,
            period_messages_held: messages.len(),
            noise_hidden: period_noise_hidden,
            system_hidden: fetched.system_hidden,
            period_words_held: messages
                .iter()
                .map(|m| crate::glossary::word_count(&crate::catchup::plain_body(m)))
                .sum(),
            shown,
            summary: raw,
            cited_messages,
            unknown_terms,
            definitions,
            term_outcomes: cycle,
            glossary_cap: state.config.summaries.daily_glossary_terms,
            glossary_budget_remaining: state
                .config
                .summaries
                .daily_glossary_terms
                .saturating_sub(glossary_used),
            learned_from_pending,
            newly_learned,
        },
    );
    Ok(())
}

/// Write one run's understanding record, warning rather than failing. The
/// summary is the product; its metric mustn't be able to lose it.
fn file_understanding(
    state: &AppState,
    channel: &ChannelInfo,
    facts: crate::understanding::RunFacts,
) {
    let Some(state_dir) =
        crate::glossary_dynamic::state_dir_of(state.config.storage.path.as_deref())
    else {
        return;
    };
    let record = crate::understanding::record(&facts);
    if let Err(error) = crate::understanding::append(&state_dir, &record) {
        tracing::warn!(
            channel = %channel.id,
            error = %error,
            "daily understanding record wasn't filed; the day reads as no data"
        );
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
            asking_default: None,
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
        // A state file from before the calibration receipt keeps its
        // attempt bound and its standing question (`#3461`).
        let mut older: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("state")).expect("json");
        older["channels"]["c1"]
            .as_object_mut()
            .expect("channel")
            .remove("calibration");
        // And one from before the request loop (`#3455`), whose absent
        // asking default is the fact that keeps it off.
        older["channels"]["c1"]
            .as_object_mut()
            .expect("channel")
            .remove("pending_requests");
        older["channels"]["c1"]
            .as_object_mut()
            .expect("channel")
            .remove("definition_attempts");
        std::fs::write(&path, older.to_string()).expect("older state");
        assert_eq!(load_state(&path).expect("older state reads"), daily);
        std::fs::write(&path, "not json").expect("break it");
        assert!(
            load_state(&path).is_err(),
            "guessing at broken state would spend calls the bound prevents"
        );
    }
}
