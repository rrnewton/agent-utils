//! Every configuration check this server can make, re-run on demand and returned structured.
//!
//! # Why this exists
//!
//! [`crate::probe`] already told the causes of an unreachable channel apart — five of them, each
//! with a remedy naming the click that fixes it — and then printed the answer to a console, once,
//! at startup, and threw it away. Everything downstream of that was blind. The phone app could
//! not say why a digest was empty; a reader could not tell "ElevenLabs rejected my key" from
//! "the agent id is from another workspace" from "the server never had a key at all", because all
//! three arrive at a page as the same failed request. The knowledge existed and could not be got
//! at, which is the specific defect this module closes.
//!
//! # What it is not
//!
//! It is not a health check. `/healthz` answers "this process is alive" and deliberately says
//! nothing about the configuration, because it is unauthenticated. This is the opposite: it is
//! authenticated, it says a great deal about the configuration, and it is worth nothing as a
//! liveness signal because it is *supposed* to answer 200 while reporting that six things are
//! broken.
//!
//! # Three rules
//!
//! * **No credential, ever.** Not the bot token, not the API key, not the read or write token,
//!   and not a fragment of one. Every string in the finished report goes through
//!   [`crate::elevenlabs::redact_all`] against every secret the deployment holds — see
//!   [`redacted`]. That is belt and braces on top of the vendor error types, which already redact
//!   at construction, and it is deliberate: a vendor is free to echo a credential back inside an
//!   error body, and this route's whole job is to show error bodies to somebody.
//! * **Bounded.** These are LIVE vendor calls made in response to somebody pressing a button. Each
//!   one gets [`CHECK_BUDGET`] and the report as a whole gets [`TOTAL_BUDGET`]; a vendor that does
//!   not answer becomes [`Diagnosis::TimedOut`] — a failed check with a reason — and never a
//!   request that hangs.
//! * **Read-only.** Nothing here writes. The storage check proves writability by taking the write
//!   lock and rolling back, precisely so that a READ-scope caller does not cause a durable write;
//!   see [`crate::store::StateStore::check_writable`].
//!
//! Beside the checks, sections that are not checks: `summaries`, a copy of the summary route's
//! counters, which are held in memory and are numbers only, and, on a server whose configuration
//! has a `[message_cache]` table, `message_cache`, the message cache in numbers (`#208
//! persistent-cache`).
//!
//! # What has actually been exercised
//!
//! Every path below has been driven against this repository's in-memory Discord and in-memory
//! ElevenLabs, including a fake that says no in each distinguishable way. **None of it has met
//! live Discord or live ElevenLabs.** The endpoint shapes and the status codes come from the
//! vendors' documentation, exactly as the rest of this crate's vendor knowledge does.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Secret;
use crate::elevenlabs::{
    configured_voice, redact_all, speech_key, AgentProfile, ModelProfile, SignedUrlError,
    SpeechError,
};
use crate::probe::{self, Diagnosis};
use crate::speech::{Catalogue, DefaultStanding};
use crate::state::AppState;
use crate::store::StoreError;

/// How long any ONE check may take before it is reported as a timeout.
///
/// Five seconds is chosen against what a person will sit through, not against what a vendor
/// might need: this route exists to be pressed by somebody wondering why nothing works, and an
/// answer that takes half a minute to say "the network is down" has told them the same thing the
/// spinner already did.
pub const CHECK_BUDGET: Duration = Duration::from_secs(5);

/// How long the WHOLE report may take.
///
/// Necessary as well as [`CHECK_BUDGET`], not instead of it: the number of checks grows with the
/// number of configured channels, so a per-check bound alone would let twenty dead channels add
/// up to a hundred seconds. When this is spent the remaining checks are reported as timeouts
/// immediately, which is honest — they did not run, and saying so beats omitting them.
pub const TOTAL_BUDGET: Duration = Duration::from_secs(20);

/// How a check came out, in the three words an interface can colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The check established what it set out to establish.
    Pass,
    /// It passed, and something about the answer is worth saying out loud anyway.
    Warn,
    /// It did not pass. There is always a remedy.
    Fail,
}

impl Status {
    /// Read the status off a diagnosis.
    #[must_use]
    pub fn of(diagnosis: &Diagnosis) -> Self {
        if diagnosis.is_failure() {
            Self::Fail
        } else if diagnosis.is_warning() {
            Self::Warn
        } else {
            Self::Pass
        }
    }
}

/// One finished check, as it goes over the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    /// Stable machine-readable identifier, e.g. `discord.channel`. A client branches on this;
    /// it never branches on the prose.
    ///
    /// A chat provider's checks are named for its kind: `discord.token`, `discord.channel` and
    /// `discord.heads` for Discord and every Discord-protocol bridge, `slack.token`,
    /// `slack.channel` and `slack.heads` for Slack. `#325 provider-diagnostics-ids`: a Slack
    /// deployment's checks used to be reported under the Discord ids.
    pub id: &'static str,
    /// What was being checked, in words.
    pub title: String,
    /// Which thing of that kind, when there is more than one — a channel snowflake, say.
    pub subject: Option<String>,
    /// Pass, warn, or fail.
    pub status: Status,
    /// The headline, from the shared vocabulary in [`crate::probe`].
    pub summary: String,
    /// The evidence: an account name, a vendor's own error body, a store's reason.
    pub detail: Option<String>,
    /// What to do about it. Absent only when there is nothing to do.
    ///
    /// **Present on every failure.** That is asserted by a test, because a diagnostic that
    /// reports a red row and then says nothing about it is the thing this route was built to
    /// replace.
    pub remedy: Option<String>,
    /// True when nothing was called because a setting is absent.
    ///
    /// Kept apart from an ordinary failure because "the vendor said no" and "you never gave us a
    /// key" look identical in a list of red rows and are fixed completely differently.
    pub unconfigured: bool,
}

/// Every check, and the arithmetic over them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DiagnosticsReport {
    /// True when nothing failed. Warnings do not clear it and do not set it.
    pub ok: bool,
    /// How many passed, warnings included.
    pub passed: usize,
    /// How many are warnings.
    pub warned: usize,
    /// How many failed.
    pub failed: usize,
    /// The checks, in the order they were run, which is the order they are worth reading.
    pub checks: Vec<CheckReport>,
    /// The whole-report deadline, so a reader can tell a slow vendor from a broken one.
    pub budget_seconds: u64,
    /// How long the run actually took.
    pub took_ms: u64,
    /// How the summary route has spent its requests since this server started: numbers only, no
    /// key, id or text. `#208 persistent-cache`; see [`crate::summarize::counters`].
    pub summaries: crate::summarize::counters::SummaryCounts,
    /// Each channel whose provider has `recent_view_shadow` on, with what the shadow has counted
    /// since this process started: Flat reads, and where they disagreed with `/messages`. `#208
    /// persistent-cache`; see [`crate::recent_view`]. Counts only, no message text or id. Absent
    /// when no provider has the shadow on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recent_view_shadow: Vec<crate::recent_view::ChannelTally>,
    /// How long each provider's operations and Web API calls have taken since the process
    /// started, how many upstream requests each operation sent, how big the messages read were,
    /// and which bulk reads each provider answers itself. Numbers and names only: no channel,
    /// message or text.
    /// Not a check, and never a failure. `#208 persistent-cache`; see [`crate::upstream_profile`].
    pub upstream: crate::upstream_profile::UpstreamReport,
    /// The message cache: whether one is open, what the file holds and its writer has done (drops
    /// and batch durations included), each provider's standing, and what the shadow counted the
    /// cache would have served. Numbers, provider keys and words this server chooses: no channel
    /// id, message id or text. Absent on a server whose configuration has no `[message_cache]`
    /// table. `#208 persistent-cache`; see [`crate::cache::sink::Sink::report`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_cache: Option<crate::cache::sink::CacheReport>,
    /// How the backfill stands: the mode and its intervals, and for each cached channel (by label
    /// and id, as the channel checks name it) what the cache holds, whether its whole history is
    /// held, and how far and how fast the full walk has gone. Absent with no `[message_cache]`
    /// table or no file open. `#595 cache-full-history`; see [`crate::backfill::history`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_history: Option<crate::backfill::HistoryReport>,
    /// Summariser fallback-chain and loud-failure health, with thread-naming starvation
    /// folded in: the ONE health surface (`#1564`, agreed with `#1563`).
    pub summarizer_health: crate::summarize::health::SummarizerHealthReport,
}

/// The one summariser health report: the backend's fallback state merged with thread-naming
/// starvation counters. `#1564`.
#[must_use]
pub fn summarizer_health(state: &AppState) -> crate::summarize::health::SummarizerHealthReport {
    // Taken before the computation: a slower read that started earlier can
    // never publish its standing over a faster recovery's (liaison 1756).
    let generation = state.live.next_summaries_generation();
    let mut base = state.summarizer.summarizer_health().unwrap_or(
        crate::summarize::health::SummarizerHealthReport {
            overall: "ok".to_owned(),
            headline: None,
            per_kind: Vec::new(),
            thread_naming: crate::summarize::health::ThreadNamingHealth {
                state: "ok".to_owned(),
                ..Default::default()
            },
            exhausted_backends: Vec::new(),
        },
    );
    if base.overall == "ok" {
        if let Some(reason) = state.summarizer.unavailable_reason() {
            base.overall = "unconfigured".to_owned();
            base.headline = Some(format!("Summaries are off: no model configured ({reason})"));
        } else if !state.summarizer.names_threads() && state.catchup_summarizer.is_none() {
            base.overall = "unconfigured".to_owned();
            base.headline = Some(
                "Summaries are off: no model configured for thread summaries and Discuss \
                 (configure [summaries.llm])"
                    .to_owned(),
            );
        }
    }
    let report =
        crate::summarize::health::merge_thread_naming(base, state.thread_names.health_counts());
    // `#2722 vibe-talk-summaries-health-live-push`: a health read that finds the
    // standing changed (a gateway block, a kind going loud or recovering,
    // thread-naming starvation) pushes it to every open page at once; the hub
    // dedups on overall plus class and drops a publish older than its last, so
    // an unchanged read pushes nothing. The backends' own listener (attached
    // in `main`) covers a change no read has noticed yet.
    state.live.publish_summaries_health(
        crate::contract::LiveSummariesHealthEvent {
            overall: report.overall.clone(),
            headline: report.headline.clone(),
        },
        generation,
    );
    report
}

/// Redact every secret this deployment holds out of a string.
///
/// The last line of defence rather than the only one: the vendor error types redact at
/// construction, and this catches anything that arrived by a path nobody thought about — a store
/// backend error quoting a connection string, a transport error quoting a URL somebody put a
/// token in.
///
/// Built from [`secrets_of`] rather than from its own list, so that a test asserting "none of
/// these appears" and the code doing the removing cannot disagree about what "these" are. A
/// second, hand-maintained list here is exactly how a credential added later comes to be the one
/// that is not redacted.
#[must_use]
pub fn redacted(text: &str, state: &AppState) -> String {
    redact_all(text, &secrets_of(state))
}

/// A whole-report deadline, and the per-call budget derived from it.
struct Deadline {
    started: Instant,
    total: Duration,
}

impl Deadline {
    fn new(total: Duration) -> Self {
        Self {
            started: Instant::now(),
            total,
        }
    }

    /// What the next call gets: the per-check budget, or whatever is left of the total, whichever
    /// is smaller. Zero once the total is spent, which turns every remaining check into a
    /// timeout rather than an omission.
    fn budget(&self) -> Duration {
        self.total
            .saturating_sub(self.started.elapsed())
            .min(CHECK_BUDGET)
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Run `work` inside the deadline, turning an elapsed budget into a diagnosis rather than a hang.
async fn within<T, F>(deadline: &Deadline, work: F) -> Result<T, Diagnosis>
where
    F: std::future::Future<Output = T>,
{
    let budget = deadline.budget();
    tokio::time::timeout(budget, work)
        .await
        .map_err(|_elapsed| Diagnosis::TimedOut(budget.as_secs()))
}

/// Turn an ElevenLabs failure into the shared vocabulary.
///
/// `not_found` is passed in because a 404 means different things on the two endpoints this is
/// used for: on the agent lookup it is "this account has no such agent", and on the account
/// lookup it is a vendor that moved an endpoint. Guessing one for both would send an operator to
/// change an agent id that was correct.
fn classify_elevenlabs(error: &SignedUrlError, not_found: Diagnosis) -> Diagnosis {
    match error {
        SignedUrlError::NotConfigured(setting) => Diagnosis::NotConfigured(setting),
        SignedUrlError::Transport(detail) => Diagnosis::Unreachable(detail.clone()),
        SignedUrlError::Shape(detail) => Diagnosis::Unintelligible(detail.clone()),
        SignedUrlError::OutOfCredits => Diagnosis::UnexpectedStatus {
            status: 401,
            body: crate::elevenlabs::OUT_OF_CREDITS.to_owned(),
        },
        SignedUrlError::Status { status, body } => match status {
            401 | 403 => Diagnosis::KeyRejected,
            404 => not_found,
            429 => Diagnosis::RateLimited,
            other => Diagnosis::UnexpectedStatus {
                status: *other,
                body: body.clone(),
            },
        },
    }
}

/// Turn a store failure into the shared vocabulary.
fn classify_store(error: &StoreError) -> Diagnosis {
    match error {
        StoreError::Unavailable(setting) => Diagnosis::NotConfigured(setting),
        other => Diagnosis::StorageUnusable(other.to_string()),
    }
}

/// One check before it is redacted and serialized.
struct Check {
    id: &'static str,
    title: String,
    subject: Option<String>,
    /// The display name of the chat provider a chat check is about.
    provider: Option<String>,
    /// Whether that provider talks to Discord's own API (`#3471`).
    discord_itself: bool,
    diagnosis: Diagnosis,
}

impl Check {
    fn new(id: &'static str, title: impl Into<String>, diagnosis: Diagnosis) -> Self {
        Self {
            id,
            title: title.into(),
            subject: None,
            provider: None,
            discord_itself: false,
            diagnosis,
        }
    }

    fn about(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    fn for_provider(mut self, provider: &str, discord_itself: bool) -> Self {
        self.provider = Some(provider.to_owned());
        self.discord_itself = discord_itself;
        self
    }

    fn finish(self, state: &AppState) -> CheckReport {
        // Display names and remedies describe the actual backend, including compatible provider
        // adapters.
        let provider = if self.id.starts_with("discord.") || self.id.starts_with("slack.") {
            // `#3471`: every chat check carries its backend's name; one that somehow
            // doesn't gets the generic words, never the router's list of services.
            self.provider.as_deref().unwrap_or("the chat provider")
        } else if self.id.starts_with("elevenlabs.") {
            "ElevenLabs"
        } else {
            "the provider"
        };
        let remedy = self.diagnosis.remedy_for(provider, self.discord_itself);
        CheckReport {
            id: self.id,
            title: self.title,
            subject: self.subject,
            status: Status::of(&self.diagnosis),
            summary: self.diagnosis.headline_for(provider),
            detail: self
                .diagnosis
                .detail()
                .map(|detail| redacted(&detail, state)),
            remedy: (!remedy.is_empty()).then(|| redacted(&remedy, state)),
            unconfigured: self.diagnosis.is_unconfigured(),
        }
    }
}

/// Run every check and assemble the report.
///
/// Sequential rather than concurrent, deliberately. These calls go to two vendors that both rate
/// limit, the Discord half shares one token's budget with everything else this server does, and
/// the whole run is bounded anyway — so firing them all at once would buy a couple of seconds at
/// the cost of a route that can rate-limit the deployment it was asked to diagnose.
pub async fn run(state: &AppState) -> DiagnosticsReport {
    let deadline = Deadline::new(TOTAL_BUDGET);
    let mut checks = Vec::new();

    checks.extend(chat_token(state, &deadline).await);
    checks.extend(chat_channels(state, &deadline).await);
    checks.extend(chat_heads(state, &deadline).await);

    checks.push(read_aloud_selection(state));
    checks.push(read_aloud_failures(state));

    // `#552 wit-tts-provider`. Only a Wit.ai deployment spends this call:
    // it proves the token file's token is accepted and says how many
    // voices the Settings picker will list.
    if state.speech.describe().backend == "wit" {
        checks.extend(wit_token(state, &deadline).await);
    }

    // `#561 local-tts-provider`. Only a local deployment spends this call:
    // it proves the sidecar is up and says how many voices it offers.
    if state.speech.describe().backend == "local" {
        checks.extend(local_sidecar(state, &deadline).await);
    }

    checks.push(elevenlabs_key(state, &deadline).await);
    // One vendor call answers both of these, and the voice check reads the agent's verdict as
    // well as its profile — so the voice row is BUILT first and PUSHED second, which is the
    // cheapest way to keep reading order without cloning a diagnosis to satisfy the borrow.
    let (agent, profile) = elevenlabs_agent(state, &deadline).await;
    let voice = elevenlabs_voice(state, &deadline, profile.as_ref(), &agent).await;
    checks.push(
        Check::new("elevenlabs.agent", "ElevenLabs agent", agent)
            .about(state.config.elevenlabs.agent_id.clone().unwrap_or_default()),
    );
    checks.extend(voice);

    checks.push(summaries(state));
    checks.push(storage(state, &deadline).await);

    let checks: Vec<CheckReport> = checks
        .into_iter()
        .map(|check| check.finish(state))
        .collect();
    let failed = checks.iter().filter(|c| c.status == Status::Fail).count();
    let warned = checks.iter().filter(|c| c.status == Status::Warn).count();
    DiagnosticsReport {
        ok: failed == 0,
        passed: checks.len() - failed,
        warned,
        failed,
        checks,
        budget_seconds: TOTAL_BUDGET.as_secs(),
        took_ms: deadline.elapsed_ms(),
        summaries: state.summary_counters.snapshot(),
        recent_view_shadow: crate::recent_view::report(state),
        // Read after the checks, so the calls this report just made are counted too.
        upstream: upstream(state),
        summarizer_health: summarizer_health(state),
        message_cache: state.message_cache.report().await,
        cache_history: {
            let state = state.clone();
            tokio::task::spawn_blocking(move || crate::backfill::history(&state))
                .await
                .ok()
                .flatten()
        },
    }
}

/// The `upstream` section: each provider's timings, with which bulk reads it answers itself, as
/// its client says for its first channel (the clients answer the same for every channel). From
/// memory: no provider is asked anything. remote-ops-audit §4.1 `#287 bulk-reads`.
fn upstream(state: &AppState) -> crate::upstream_profile::UpstreamReport {
    let mut report = state.providers.profile().report();
    let channels = state.all_channels();
    for provider in &mut report.providers {
        let Some(entry) = state.providers.entry(&provider.provider) else {
            continue;
        };
        provider.reads = channels
            .iter()
            .find(|channel| state.providers.key_for(&channel.id).as_deref() == Some(&entry.key))
            .map(|channel| entry.client.read_caps(&channel.id).into());
    }
    report
}

/// Identify the selected playback path without claiming that audio played on the device.
fn read_aloud_selection(state: &AppState) -> Check {
    let provider = state.speech.describe();
    let playback = match provider.playback {
        crate::speech::Playback::Browser => {
            "the browser uses the device's speech engine and selects a voice it reports as local; \
             no ElevenLabs credentials are needed for this read-aloud mode. The server cannot \
             verify browser voice availability or audible playback: open the message view, \
             enable Read, and tap a message on the device"
        }
        crate::speech::Playback::Audio => {
            "the server generates audio through this provider; this check confirms the selected \
             backend only and does not synthesize or play audio"
        }
    };
    Check::new(
        "read_aloud",
        "Read-aloud backend selection",
        Diagnosis::Confirmed(format!("{} selected: {playback}", provider.label)),
    )
    .about(provider.backend)
}

/// The configured backend's own listing. A chain answers with the first list it gets, and one from
/// a later voice says nothing about the first except that it did not answer with one.
async fn own_catalogue(
    state: &AppState,
    deadline: &Deadline,
) -> Result<Result<Catalogue, crate::speech::SpeechError>, Diagnosis> {
    let listed = within(deadline, state.speech.catalogue()).await?;
    let first = state.speech.describe().backend;
    match &listed {
        Ok(found) if !found.voices.is_empty() && found.source != first => {
            Err(Diagnosis::Unreachable(format!(
                "{first} listed no voices; the next one in the chain, {}, answered instead",
                found.source
            )))
        }
        _ => Ok(listed),
    }
}

/// Whether the voice used when the reader chooses none is one the provider lists. `#693
/// voice-settings-validation`.
///
/// Judged from the listing the row above already asked for. A listing that failed says nothing
/// about the voice, so it is reported as unchecked and never as a missing voice.
fn catalogue_voice(
    id: &'static str,
    title: &'static str,
    setting: &'static str,
    listed: &Result<Result<Catalogue, crate::speech::SpeechError>, Diagnosis>,
) -> Check {
    let unverified = |why: &str| Diagnosis::Unverified(why.to_owned());
    let diagnosis = match listed {
        Ok(Ok(listed)) => match &listed.default {
            None => unverified("the provider listed no voices to compare the configured one with"),
            Some(default) => {
                let name = default.name.as_deref().unwrap_or_default();
                match default.standing {
                    DefaultStanding::Listed => {
                        Diagnosis::Confirmed(format!("{setting} names {name}, which is listed"))
                    }
                    DefaultStanding::Missing => Diagnosis::UnknownVoice {
                        setting,
                        detail: format!(
                            "{setting} names {name}, which is not among the {} listed voices",
                            listed.voices.len()
                        ),
                    },
                    DefaultStanding::Unset => unverified(&format!(
                        "{setting} is not set, so reading works only with a voice chosen in \
                         Settings"
                    )),
                }
            }
        },
        Ok(Err(_)) | Err(_) => {
            unverified("the voices could not be listed, so the configured one was not compared")
        }
    };
    Check::new(id, title, diagnosis)
}

/// Whether the Wit.ai app token is accepted, and how many voices it lists.
///
/// Calls the provider's catalogue rather than synthesizing: the cheapest
/// authenticated Wit.ai call, and the one whose answer the Settings
/// picker shows. `#552 wit-tts-provider`.
async fn wit_token(state: &AppState, deadline: &Deadline) -> [Check; 2] {
    let listed = own_catalogue(state, deadline).await;
    let voice = catalogue_voice("wit.voice", "Wit.ai voice", "wit.voice", &listed);
    let diagnosis = match listed {
        Err(timed_out) => timed_out,
        Ok(Ok(listed)) => Diagnosis::Confirmed(format!(
            "Wit.ai accepted the app token and lists {} voices for the Settings picker",
            listed.voices.len()
        )),
        Ok(Err(error)) => match &error {
            crate::speech::SpeechError::NotConfigured { .. } => {
                Diagnosis::NotConfigured("wit.token_file")
            }
            crate::speech::SpeechError::Backend { code, .. } if *code == "wit_unreachable" => {
                Diagnosis::Unreachable(error.to_string())
            }
            crate::speech::SpeechError::Backend { code, .. } if *code == "wit_rate_limited" => {
                Diagnosis::RateLimited
            }
            crate::speech::SpeechError::Backend { code, .. } if *code == "wit_unauthorized" => {
                Diagnosis::UnexpectedStatus {
                    status: 401,
                    body: error.to_string(),
                }
            }
            crate::speech::SpeechError::Backend { .. } => {
                Diagnosis::Unintelligible(error.to_string())
            }
            other => Diagnosis::Unintelligible(other.to_string()),
        },
    };
    [
        Check::new("wit.token", "Wit.ai app token", diagnosis),
        voice,
    ]
}

/// Whether the local speech sidecar is up, and how many voices it offers.
///
/// Calls the provider's catalogue rather than synthesizing: the cheapest
/// sidecar call, and the one whose answer the Settings picker shows.
/// `#561 local-tts-provider`.
async fn local_sidecar(state: &AppState, deadline: &Deadline) -> [Check; 2] {
    let listed = own_catalogue(state, deadline).await;
    let voice = catalogue_voice("local_tts.voice", "Local voice", "local_tts.voice", &listed);
    let diagnosis = match listed {
        Err(timed_out) => timed_out,
        Ok(Ok(listed)) => Diagnosis::Confirmed(format!(
            "the local speech sidecar is up and lists {} voices for the Settings picker",
            listed.voices.len()
        )),
        Ok(Err(error)) => match &error {
            crate::speech::SpeechError::NotConfigured { .. } => {
                Diagnosis::NotConfigured("local_tts.endpoint")
            }
            crate::speech::SpeechError::Backend { code, .. }
                if *code == "local_tts_unreachable" =>
            {
                Diagnosis::Unreachable(error.to_string())
            }
            crate::speech::SpeechError::Backend { .. } => {
                Diagnosis::Unintelligible(error.to_string())
            }
            other => Diagnosis::Unintelligible(other.to_string()),
        },
    };
    [
        Check::new("local_tts.sidecar", "Local speech sidecar", diagnosis),
        voice,
    ]
}

/// `#548 cloud-read-failures`. Reads the page stopped because the voice failed them — silence, no
/// audio, an error answer — as the page reported them since this server started: the count and the
/// last, with what the reader was told.
fn read_aloud_failures(state: &AppState) -> Check {
    let (count, last) = state.speech_tickets.failures();
    let diagnosis = match last {
        None => Diagnosis::Confirmed(
            "no read-aloud has been reported failed since this server started".to_owned(),
        ),
        Some(last) => {
            let at = jiff::Timestamp::try_from(last.at)
                .map(|at| at.to_string())
                .unwrap_or_else(|_| "an unknown time".to_owned());
            // Informative, not a failed check: a read that failed earlier says nothing certain
            // about the voice now, and anyone holding a speech ticket can report one.
            Diagnosis::Confirmed(format!(
                "{count} read-aloud(s) failed on the page since this server started; the last at \
                 {at} ({}): {}",
                last.reason, last.detail
            ))
        }
    };
    Check::new(
        "read_aloud_failures",
        "Read-aloud failures reported by the page",
        diagnosis,
    )
}

/// Which of a chat provider's checks a row is. `#325 provider-diagnostics-ids`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatCheck {
    /// Whether the provider accepted its credential, and whose it is.
    Token,
    /// Whether one configured channel can be read.
    Channel,
    /// Whether the provider's native head read answers.
    Heads,
}

/// The id of a chat provider's check, named for the provider's kind: `slack.` for a Slack
/// provider, `discord.` for Discord and every Discord-protocol bridge, and for a channel whose
/// provider the configuration does not name, the deployment's default provider's.
/// `#325 provider-diagnostics-ids`.
fn chat_check_id(state: &AppState, provider_key: Option<&str>, check: ChatCheck) -> &'static str {
    let slack = provider_key
        .or_else(|| state.config.default_provider_key())
        .and_then(|key| state.config.provider(key))
        .is_some_and(|provider| matches!(provider.kind, crate::config::ProviderKind::Slack(_)));
    match (slack, check) {
        (true, ChatCheck::Token) => "slack.token",
        (true, ChatCheck::Channel) => "slack.channel",
        (true, ChatCheck::Heads) => "slack.heads",
        (false, ChatCheck::Token) => "discord.token",
        (false, ChatCheck::Channel) => "discord.channel",
        (false, ChatCheck::Heads) => "discord.heads",
    }
}

/// Did each chat provider accept its token at all, and whose token is it?
///
/// Asked WITHOUT naming a channel, which is the entire point: a bad token and an uninvited bot
/// are the two most common ways this deployment is wrong, and a channel read reports both as a
/// channel that cannot be read. One check per configured provider.
async fn chat_token(state: &AppState, deadline: &Deadline) -> Vec<Check> {
    let mut checks = Vec::new();
    let multi = state.providers.is_multi();
    for entry in state.providers.entries() {
        let provider = entry.client.provider_name();
        let diagnosis = match within(deadline, entry.client.identity()).await {
            Err(timed_out) => timed_out,
            // The account's name as the provider shows it to people: a Slack token's owner by
            // display name, not by a handle that may be a number (`#325 provider-diagnostics-ids`).
            Ok(Ok(identity)) => Diagnosis::Confirmed(format!(
                "{provider} accepted the token; it belongs to {} ({}); {}",
                identity.username,
                identity.id,
                // `#2723`: posting as the owner, as the expected bot, with no
                // owner configured to compare against, or naming the account.
                // `#3471`: this provider's own identity, never the default
                // provider's standing applied to every row.
                match crate::posting::relation_of(state, &identity) {
                    crate::posting::Relation::Owner => "posting as you".to_owned(),
                    crate::posting::Relation::Expected => {
                        format!("posting as {} (the expected account)", identity.username)
                    }
                    crate::posting::Relation::Unknown => {
                        format!(
                            "posting as {}; no owner account is configured",
                            identity.username
                        )
                    }
                    crate::posting::Relation::Other => {
                        format!("posting as {}, not you", identity.username)
                    }
                }
            )),
            Ok(Err(error)) => probe::classify(&error),
        };
        let check = Check::new(
            chat_check_id(state, Some(&entry.key), ChatCheck::Token),
            format!("{provider} token"),
            diagnosis,
        )
        .for_provider(provider, entry.client.is_discord_itself());
        checks.push(if multi {
            check.about(entry.key.as_str())
        } else {
            check
        });
    }
    checks
}

/// Can the bot read each configured channel? The five causes, told apart.
async fn chat_channels(state: &AppState, deadline: &Deadline) -> Vec<Check> {
    let channels = state.all_channels();
    let report =
        probe::probe_channels_within(state.chat.as_ref(), &channels, Some(deadline.budget())).await;
    report
        .outcomes
        .into_iter()
        .map(|outcome| {
            // `#3471`: the probe asked the backend that serves this channel.
            let provider = outcome.provider;
            Check::new(
                chat_check_id(
                    state,
                    outcome.channel.provider.as_deref(),
                    ChatCheck::Channel,
                ),
                format!("{provider} channel: {}", outcome.channel.label),
                outcome.diagnosis,
            )
            .for_provider(&provider, outcome.discord_itself)
            .about(outcome.channel.id.as_str())
        })
        .collect()
}

/// Does each provider that reads channel heads natively answer them? remote-ops-audit W12
/// `#287 bulk-reads`. One check, and one call, per such provider; none for a provider whose heads
/// are emulated, so a deployment without native heads sees no new row and no new call. See
/// [`probe::check_heads`].
async fn chat_heads(state: &AppState, deadline: &Deadline) -> Vec<Check> {
    let multi = state.providers.is_multi();
    probe::check_heads(
        &state.providers,
        &state.all_channels(),
        Some(deadline.budget()),
    )
    .await
    .into_iter()
    .map(|check| {
        let row = Check::new(
            chat_check_id(state, Some(&check.key), ChatCheck::Heads),
            format!("{} channel heads", check.provider),
            check.diagnosis,
        )
        .for_provider(&check.provider, check.discord_itself);
        if multi {
            row.about(check.key)
        } else {
            row
        }
    })
    .collect()
}

/// Was the ElevenLabs API key accepted, and which account did it reach?
async fn elevenlabs_key(state: &AppState, deadline: &Deadline) -> Check {
    let diagnosis = match speech_key(&state.config.elevenlabs) {
        Err(SpeechError::NotConfigured(setting)) => Diagnosis::NotConfigured(setting),
        // `speech_key` returns exactly one variant on failure; anything else here would be a
        // change in that function, and reporting it as unconfigured would be a lie.
        Err(other) => Diagnosis::Unintelligible(other.to_string()),
        Ok(_key) => {
            match within(deadline, state.elevenlabs.account(&state.config.elevenlabs)).await {
                Err(timed_out) => timed_out,
                Ok(Ok(account)) => Diagnosis::Confirmed(account.describe()),
                // A 404 here is not an unknown agent — no agent was named — so it is reported as the
                // unexpected status it is rather than sending the operator to fix an agent id.
                Ok(Err(error)) => classify_elevenlabs(
                    &error,
                    Diagnosis::UnexpectedStatus {
                        status: 404,
                        body: "ElevenLabs has no account endpoint at the configured api_base"
                            .to_owned(),
                    },
                ),
            }
        }
    };
    Check::new("elevenlabs.api_key", "ElevenLabs API key", diagnosis)
}

/// Does the configured agent exist, and does it report a voice?
///
/// Hands the profile back as well as the check, so the voice check below can reuse the one call
/// rather than spending a second vendor request to learn the same thing.
async fn elevenlabs_agent(
    state: &AppState,
    deadline: &Deadline,
) -> (Diagnosis, Option<AgentProfile>) {
    let config = &state.config.elevenlabs;
    match within(deadline, state.elevenlabs.agent_profile(config)).await {
        Err(timed_out) => (timed_out, None),
        Ok(Ok(profile)) => match &profile.voice_id {
            Some(voice) => (
                Diagnosis::Confirmed(format!(
                    "agent {}{} exists and speaks in voice {voice}",
                    profile.agent_id,
                    profile
                        .name
                        .as_ref()
                        .map_or_else(String::new, |name| format!(" (\"{name}\")")),
                )),
                Some(profile),
            ),
            // The agent is REAL and has no voice. Reported against the agent as well as against
            // the voice, because the fix is on the agent.
            None => (Diagnosis::NoVoice, Some(profile)),
        },
        Ok(Err(error)) => (classify_elevenlabs(&error, Diagnosis::UnknownAgent), None),
    }
}

/// Does a voice resolve — either configured outright, or borrowed from the agent?
///
/// No vendor call of its own: it is a question about how two settings combine, and the answer is
/// already in hand. `elevenlabs.voice_id` is OPTIONAL, and this check is the thing that makes
/// that claim checkable rather than a sentence in a README.
///
/// `agent` is the diagnosis the agent check reached, and it is taken for one specific reason. If
/// the agent lookup TIMED OUT, or the key was rejected, then this check knows nothing about
/// whether a voice would have resolved — and answering [`Diagnosis::NoVoice`] there would print
/// "give the agent a voice" over a network failure, which is a wrong instruction, not merely an
/// unhelpful one. So the real cause is carried down instead, and the row says what actually went
/// wrong.
///
/// `#693 voice-settings-validation`. The voice that resolves is then looked up, and so is the
/// agent's model when it names one: a voice deleted from the account used to pass here and fail at
/// the first read. Both look-ups are free. The model gets a row of its own.
async fn elevenlabs_voice(
    state: &AppState,
    deadline: &Deadline,
    profile: Option<&AgentProfile>,
    agent: &Diagnosis,
) -> Vec<Check> {
    let config = &state.config.elevenlabs;
    let resolves = match (
        configured_voice(config),
        profile.and_then(|p| p.voice_id.as_deref()),
    ) {
        // An explicitly named voice needs no agent at all, so it resolves even when the agent
        // check went red. That is not optimism: read-aloud really does work in this state.
        (Some(named), _) => Diagnosis::Confirmed(format!(
            "elevenlabs.voice_id names {named} explicitly, so ElevenLabs synthesis uses that voice"
        )),
        (None, Some(borrowed)) => Diagnosis::Confirmed(format!(
            "elevenlabs.voice_id is unset, so ElevenLabs synthesis borrows the agent's own voice, \
             {borrowed} — which is the intended default and needs no setting"
        )),
        // Nothing configured, and nothing to borrow. Either the agent genuinely has no voice —
        // in which case `agent` is already `NoVoice` and repeating it is right — or the agent
        // could not be read at all, in which case THAT is the fault and this row must say so.
        (None, None) => agent.clone(),
    };
    let row = |diagnosis| Check::new("elevenlabs.voice", "ElevenLabs voice", diagnosis);
    let voice_id = configured_voice(config).or(profile.and_then(|p| p.voice_id.as_deref()));
    let (Diagnosis::Confirmed(source), Some(voice_id)) = (&resolves, voice_id) else {
        return vec![row(resolves)];
    };
    let model = profile.and_then(|p| p.model_id.as_deref());
    let (voice, models) = tokio::join!(
        within(deadline, state.elevenlabs.voice_profile(config, voice_id)),
        async {
            match model {
                Some(_) => Some(within(deadline, state.elevenlabs.models(config)).await),
                None => None,
            }
        }
    );
    let judged = match &voice {
        Ok(Ok(_)) => resolves.clone(),
        Ok(Err(error)) if unknown_voice(error) => Diagnosis::UnknownVoice {
            setting: "elevenlabs.voice_id",
            detail: format!("{source}; ElevenLabs has no voice {voice_id} on this account"),
        },
        other => Diagnosis::Unverified(format!(
            "{source}; whether ElevenLabs still has it could not be checked: {}",
            not_looked_up(other)
        )),
    };
    let mut rows = vec![row(judged)];
    if let (Some(model), Some(models)) = (model, models) {
        let recommended = match &voice {
            Ok(Ok(profile)) => profile.recommended_models.as_slice(),
            _ => &[],
        };
        rows.push(Check::new(
            "elevenlabs.model",
            "ElevenLabs model",
            elevenlabs_model(model, &models, recommended),
        ));
    }
    rows
}

/// Can `model` speak, and is the voice made for it?
///
/// Only a listing that answered can call a model unusable. A model outside the voice's recommended
/// ones still speaks, so that is a warning.
fn elevenlabs_model(
    model: &str,
    models: &Result<Result<Vec<ModelProfile>, SignedUrlError>, Diagnosis>,
    recommended: &[String],
) -> Diagnosis {
    let listed = match models {
        Ok(Ok(listed)) if !listed.is_empty() => listed,
        Ok(Ok(_)) => {
            return Diagnosis::Unverified(format!(
                "the agent speaks with {model}; ElevenLabs listed no models to compare it with"
            ))
        }
        other => {
            return Diagnosis::Unverified(format!(
                "the agent speaks with {model}; the models could not be listed: {}",
                not_looked_up(other)
            ))
        }
    };
    match listed.iter().find(|listed| listed.model_id == model) {
        None => Diagnosis::UnusableModel(format!(
            "the agent speaks with {model}, which ElevenLabs does not list for this account"
        )),
        Some(found) if found.speaks == Some(false) => Diagnosis::UnusableModel(format!(
            "the agent speaks with {model}, which ElevenLabs lists as unable to speak text"
        )),
        Some(_) if !recommended.is_empty() && !recommended.iter().any(|id| id == model) => {
            Diagnosis::Unverified(format!(
                "the agent speaks with {model}, which is not among the models ElevenLabs \
                 recommends for this voice ({}); it may sound different or be refused",
                recommended.join(", ")
            ))
        }
        Some(_) => Diagnosis::Confirmed(format!("the agent speaks with {model}, which is listed")),
    }
}

/// Whether a refused look-up says the voice does not exist, rather than that nobody could look.
fn unknown_voice(error: &SignedUrlError) -> bool {
    matches!(error, SignedUrlError::Status { status, body }
        if *status == 404 || (*status == 400 && body.contains("voice_not_found")))
}

/// Why a look-up settled nothing, in a few words. A key may be allowed to speak and not to look
/// things up, which is no fault: a rejected key is the key row's to report.
fn not_looked_up<T>(answer: &Result<Result<T, SignedUrlError>, Diagnosis>) -> String {
    match answer {
        Ok(Err(SignedUrlError::Status {
            status: 401 | 403, ..
        })) => "this key may not look it up".to_owned(),
        Ok(Err(error)) => error.to_string(),
        Err(late) => late.headline().to_owned(),
        Ok(Ok(_)) => String::new(),
    }
}

/// Can this deployment summarise anything at all?
///
/// With `[summaries.llm]` configured, the answer is about that section's files; otherwise it is
/// about the ElevenLabs agent, as below.
///
/// No vendor call of its own — the key and the agent already have rows above, and asking a third
/// time would spend a request to learn the same thing. What this row adds is the CONSEQUENCE,
/// which neither of those rows states: there is exactly one summariser and it is the ElevenLabs
/// agent, so a deployment without credentials does not get shorter summaries, it gets none, and
/// every long row in the app shows as failed. Before the extractive backend was removed the
/// honest answer here was "summaries still work, without a model", and a reader who remembers
/// that needs to be told it changed.
///
/// [`crate::elevenlabs::credentials`] rather than `speech_key`: a summary needs the agent id as
/// well as the account key, and read-aloud does not.
fn summaries(state: &AppState) -> Check {
    // `#233 llm-summarizer`. With `[summaries.llm]` the ElevenLabs credentials are irrelevant to
    // summaries, and judging them here would paint a working deployment red. What can be known
    // without a model call is whether the files it reads are there.
    if let Some(llm) = &state.config.summaries.llm {
        let diagnosis = match crate::summarize::messages_api::unusable_file(llm) {
            Some((setting, _why)) => Diagnosis::NotConfigured(setting),
            None => Diagnosis::Confirmed(format!(
                "summaries and thread names are produced by {} ({}, model {}), under policy \
                 version {}",
                state.summarizer.describe(),
                // `#1027 vibe-talk-spark-summarizer`: the gateway backend has no dialect to
                // name; naming the placeholder it carries would describe a wire never spoken.
                match llm.backend {
                    crate::config::LlmBackend::MessagesApi => llm.dialect.as_str(),
                    crate::config::LlmBackend::MetaGateway => llm.backend.as_str(),
                    crate::config::LlmBackend::ClaudeSession
                    | crate::config::LlmBackend::CodexSession
                    | crate::config::LlmBackend::MuseExec
                    | crate::config::LlmBackend::GeminiApi => llm.backend.as_str(),
                },
                llm.model,
                state.summary_version
            )),
        };
        return Check::new("summaries", "Message summaries", diagnosis);
    }
    let diagnosis = match crate::elevenlabs::credentials(&state.config.elevenlabs) {
        Err(SignedUrlError::NotConfigured(setting)) => Diagnosis::NotConfigured(setting),
        // `credentials` returns exactly one variant on failure. Anything else is a change in that
        // function, and calling it unconfigured would be a guess.
        Err(other) => Diagnosis::Unintelligible(other.to_string()),
        Ok(_) => Diagnosis::Confirmed(format!(
            "summaries are produced by {}, under policy version {}",
            state.summarizer.describe(),
            state.summary_version
        )),
    };
    Check::new("summaries", "Message summaries", diagnosis)
}

/// Can the durable store be written to? Without writing to it.
async fn storage(state: &AppState, deadline: &Deadline) -> Check {
    let diagnosis = match within(deadline, state.store.check_writable()).await {
        Err(timed_out) => timed_out,
        Ok(Ok(evidence)) => Diagnosis::Confirmed(evidence),
        Ok(Err(error)) => classify_store(&error),
    };
    Check::new("storage", "Durable storage", diagnosis)
}

/// Every secret a deployment holds, for the tests that assert none of them can appear.
///
/// Exposed so a test does not have to rebuild the list and quietly miss the one that leaked.
#[must_use]
pub fn secrets_of(state: &AppState) -> Vec<Secret> {
    let mut secrets: Vec<Secret> = state
        .config
        .providers
        .iter()
        .map(|provider| provider.token().clone())
        .collect();
    secrets.push(state.config.auth.read_token.clone());
    secrets.push(state.config.auth.write_token.clone());
    if let Some(token) = &state.config.ingest.token {
        secrets.push(token.clone());
    }
    if let Some(token) = &state.config.auth.voice_token {
        secrets.push(token.clone());
    }
    if let Some(test) = &state.config.auth.test_token {
        secrets.push(test.token.clone());
    }
    if let Some(key) = &state.config.elevenlabs.api_key {
        secrets.push(key.clone());
    }
    secrets
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::testing;

    struct NamedChat(std::sync::Arc<crate::discord::fake::FakeDiscord>);

    #[async_trait::async_trait]
    impl crate::chat::ChatClient for NamedChat {
        fn provider_name(&self) -> &str {
            "Google Chat"
        }

        async fn identity(&self) -> Result<crate::chat::ChatIdentity, crate::chat::ChatError> {
            self.0.identity().await
        }

        async fn fetch_page(
            &self,
            channel: &crate::model::ChannelId,
            limit: u16,
            before: Option<&crate::model::MessageId>,
            after: Option<&crate::model::MessageId>,
        ) -> Result<Vec<crate::model::Message>, crate::chat::ChatError> {
            self.0.fetch_page(channel, limit, before, after).await
        }

        async fn post_message(
            &self,
            _channel: &crate::model::ChannelId,
            _content: &str,
            _reply_to: Option<&crate::model::MessageId>,
        ) -> Result<crate::model::Message, crate::chat::ChatError> {
            panic!("diagnostics must never post")
        }
    }

    #[tokio::test]
    async fn chat_checks_take_their_platform_name_from_the_backend() {
        let (mut state, fake) = testing::state();
        state.replace_chat(std::sync::Arc::new(NamedChat(std::sync::Arc::clone(&fake))));
        for rejected in [false, true] {
            if rejected {
                fake.revoke_token();
            }
            let report = run(&state).await;
            for check in report
                .checks
                .iter()
                .filter(|check| check.id.starts_with("discord."))
            {
                assert!(check.title.starts_with("Google Chat"), "{check:?}");
                let text = format!(
                    "{} {} {:?} {:?}",
                    check.title, check.summary, check.detail, check.remedy
                );
                assert!(!text.contains("Discord"), "{text}");
                assert!(!text.contains("Reset Token"), "{text}");
            }
        }
        let rate_limited =
            Check::new("elevenlabs.key", "ElevenLabs key", Diagnosis::RateLimited).finish(&state);
        assert!(rate_limited.summary.starts_with("ElevenLabs"));
    }

    /// A voice with a catalogue, or one that is down.
    struct Listing(&'static str, Result<Catalogue, crate::speech::SpeechError>);

    #[async_trait::async_trait]
    impl crate::speech::SpeechProvider for Listing {
        fn describe(&self) -> crate::speech::Description {
            crate::speech::Description {
                backend: self.0,
                label: self.0.to_owned(),
                playback: crate::speech::Playback::Audio,
                local_only: false,
                pacing: None,
                chain: Vec::new(),
            }
        }

        async fn speak(
            &self,
            _text: &str,
            _speed: Option<f64>,
        ) -> Result<crate::speech::Speech, crate::speech::SpeechError> {
            unreachable!("a check never speaks")
        }

        async fn catalogue(&self) -> Result<Catalogue, crate::speech::SpeechError> {
            self.1.clone()
        }
    }

    /// `#693 voice-settings-validation`: the configured voice is judged from its own backend's
    /// list alone. Neither an outage nor a later voice's list in the chain says it is missing.
    #[tokio::test]
    async fn only_the_backends_own_list_can_call_its_voice_missing() {
        let listed = |source, name: &str, configured| {
            Ok(Catalogue::new(
                source,
                vec![crate::speech::VoiceInfo {
                    name: name.to_owned(),
                    locale: "en".to_owned(),
                    gender: None,
                    styles: Vec::new(),
                }],
                configured,
            ))
        };
        let down = || {
            Err(crate::speech::SpeechError::Backend {
                code: "wit_unreachable",
                detail: "down".to_owned(),
            })
        };
        let local = || Listing("local", listed("local", "heart", Some("heart")));
        for (voices, token, voice) in [
            (
                vec![Listing("wit", listed("wit", "remi", Some("remi")))],
                Status::Pass,
                Status::Pass,
            ),
            (
                vec![Listing("wit", listed("wit", "remi", Some("gone"))), local()],
                Status::Pass,
                Status::Fail,
            ),
            (
                vec![Listing("wit", listed("wit", "remi", None))],
                Status::Pass,
                Status::Warn,
            ),
            (vec![Listing("wit", down())], Status::Fail, Status::Warn),
            (
                vec![Listing("wit", down()), local()],
                Status::Fail,
                Status::Warn,
            ),
        ] {
            let (mut state, _discord) = testing::state();
            state.speech = Arc::new(crate::chain::ChainSpeech::new(
                voices
                    .into_iter()
                    .map(|one| Arc::new(one) as Arc<dyn crate::speech::SpeechProvider>)
                    .collect(),
            ));
            let rows = wit_token(&state, &Deadline::new(TOTAL_BUDGET)).await;
            let found = rows.map(|row| Status::of(&row.diagnosis));
            assert_eq!(found, [token, voice]);
        }
    }

    #[tokio::test]
    async fn a_correctly_wired_deployment_reports_every_check_green() {
        let (state, _discord) = testing::state();
        let report = run(&state).await;
        assert!(report.ok, "{:#?}", report.checks);
        assert_eq!(report.failed, 0);
        // One token check, two channels, read-aloud selection and failures, key, agent, voice,
        // summaries, storage.
        assert_eq!(report.checks.len(), 10, "{:#?}", report.checks);
    }

    #[tokio::test]
    async fn a_deployment_with_no_credentials_is_told_it_cannot_summarise_at_all() {
        // The row exists because the consequence changed and nothing else in this report says so:
        // there is one summariser, it is the ElevenLabs agent, and without credentials the answer
        // is not "shorter summaries" but "no summaries, and every long row shows as failed".
        let (state, _discord, _vendor) =
            testing::state_from_toml(&testing::config_toml_without_elevenlabs());
        let report = run(&state).await;
        let row = report
            .checks
            .iter()
            .find(|c| c.id == "summaries")
            .unwrap_or_else(|| panic!("no summaries row at all: {:#?}", report.checks));
        assert_eq!(row.status, Status::Fail, "{row:#?}");
        assert!(
            row.unconfigured,
            "an absent setting must not be reported as a vendor that said no: {row:#?}"
        );
        assert!(
            row.remedy
                .as_deref()
                .is_some_and(|r| r.contains("elevenlabs.api_key")),
            "the remedy has to name the setting to add: {row:#?}"
        );

        // A key with NO AGENT. This is not the same absence: read-aloud works in this state, so a
        // check written against `speech_key` — which is what the key row above uses — would call
        // this green while every summary still failed. A summary needs an agent to ask.
        let keyed = testing::config_toml_without_elevenlabs()
            + "\n[elevenlabs]\napi_key = \"xi-a-key-with-nothing-to-ask\"\n";
        let (state, _discord, _vendor) = testing::state_from_toml(&keyed);
        let report = run(&state).await;
        let row = report
            .checks
            .iter()
            .find(|c| c.id == "summaries")
            .expect("a summaries row");
        assert_eq!(row.status, Status::Fail, "{row:#?}");
        assert!(
            row.remedy
                .as_deref()
                .is_some_and(|r| r.contains("elevenlabs.agent_id")),
            "a key with no agent to ask cannot summarise, and the row has to name the agent id \
             rather than the key that is already there: {row:#?}"
        );

        // THE CONTROL. The same row, on a wired deployment, passes and says which summariser —
        // without it, "the row is red" is satisfied by a row that is always red.
        let (wired, _discord) = testing::state();
        let report = run(&wired).await;
        let row = report
            .checks
            .iter()
            .find(|c| c.id == "summaries")
            .expect("a summaries row");
        assert_eq!(row.status, Status::Pass, "{row:#?}");
        assert!(
            row.detail
                .as_deref()
                .is_some_and(|d| d.contains(wired.summarizer.describe())),
            "a passing row still has to say WHICH summariser answers, in that summariser's own \
             words: {row:#?}"
        );
    }

    #[tokio::test]
    async fn every_failing_check_says_what_to_do_about_it() {
        // The property the whole route exists for. A red row with no remedy is the "unavailable"
        // this replaces.
        let (state, discord) = testing::state();
        discord.revoke_token();
        let report = run(&state).await;
        assert!(!report.ok);
        for check in report.checks.iter().filter(|c| c.status == Status::Fail) {
            let remedy = check.remedy.as_deref().unwrap_or("");
            assert!(
                remedy.len() > 20,
                "{} has no usable remedy: {check:#?}",
                check.id
            );
        }
    }

    #[test]
    fn a_status_is_read_off_the_shared_vocabulary_rather_than_invented() {
        assert_eq!(
            Status::of(&Diagnosis::Confirmed("fine".to_owned())),
            Status::Pass
        );
        assert_eq!(Status::of(&Diagnosis::NoVoice), Status::Fail);
        assert_eq!(
            Status::of(&Diagnosis::Readable {
                messages: 1,
                suspect_message_content_intent: true
            }),
            Status::Warn
        );
    }

    #[test]
    fn a_404_is_classified_differently_on_the_two_endpoints_it_can_arrive_from() {
        // An agent lookup's 404 means "wrong agent id"; the account lookup's does not, and telling
        // an operator to fix an agent id that was never sent is worse than saying nothing.
        let not_found = SignedUrlError::Status {
            status: 404,
            body: "{}".to_owned(),
        };
        assert_eq!(
            classify_elevenlabs(&not_found, Diagnosis::UnknownAgent),
            Diagnosis::UnknownAgent
        );
        assert!(matches!(
            classify_elevenlabs(
                &not_found,
                Diagnosis::UnexpectedStatus {
                    status: 404,
                    body: String::new()
                }
            ),
            Diagnosis::UnexpectedStatus { .. }
        ));
    }

    #[test]
    fn a_missing_setting_is_kept_apart_from_a_vendor_refusal() {
        assert!(Diagnosis::NotConfigured("elevenlabs.api_key").is_unconfigured());
        assert!(!Diagnosis::KeyRejected.is_unconfigured());
        assert!(Diagnosis::NotConfigured("elevenlabs.api_key").is_failure());
    }

    #[test]
    fn summarizer_health_reports_unconfigured_when_no_model_is_configured() {
        let (state, _discord) = testing::state();
        let report = summarizer_health(&state);
        assert_eq!(report.overall, "unconfigured");
        let headline = report
            .headline
            .as_deref()
            .expect("unconfigured summarizer must carry a visible headline");
        assert!(
            headline.starts_with("Summaries are off: no model configured"),
            "unexpected headline: {headline}"
        );
    }
}
