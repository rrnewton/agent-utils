//! Loud summariser health and fallback-chain state. `#1564 summarizer-loud-failure-and-fallback-chain`.
//!
//! One tracker per backend instance, shared by every kind it serves. It decides the ORDER a
//! request tries its kind's configured chain in (skipping cooled models), records each outcome,
//! and turns sustained failure LOUD: an ERROR log under the stable target `summarizer_health`
//! (the deploy watch greps that target) plus the `summarizer_health` section of
//! `GET /api/v1/diagnostics` and the page banner. A single failure never goes loud.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::SummaryError;
use crate::config::SummaryKind;

/// Consecutive all-chain failures that turn a kind loud.
pub const LOUD_CONSECUTIVE: u32 = 3;
/// Outcomes kept in the sliding failure-rate window.
pub const WINDOW_LEN: usize = 20;
/// Least attempts in the window before the rate can turn a kind loud.
pub const WINDOW_MIN_ATTEMPTS: usize = 5;
/// Failure rate (strictly over half counts as `>=` half here via count) that turns a kind loud.
pub const WINDOW_LOUD_FAILURES: usize = 10;
/// How long window entries count, in seconds.
pub const WINDOW_SECONDS: u64 = 600;
/// Consecutive successes that clear a loud kind.
pub const RECOVER_SUCCESSES: u32 = 2;

/// Why a kind is failing, kept in the health state so the headline never sends the owner
/// chasing the model when the cause is upstream starvation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReasonClass {
    /// The model or its gateway refused, errored, or answered unusably.
    Model,
    /// Upstream reads starved (rate limits), so naming/summaries could not be fed.
    UpstreamStarvation,
    /// Calls timed out.
    Timeout,
}

impl ReasonClass {
    /// The headline word for this cause.
    #[must_use]
    pub fn headline(self) -> &'static str {
        match self {
            Self::Model => "model or gateway error",
            // `#3471 provider-name-from-backend`: this classifies a summariser failure
            // from its error text alone, so no chat backend is known here — naming one
            // blamed Slack for a model gateway's 429, on every deployment.
            Self::UpstreamStarvation => "rate limit",
            Self::Timeout => "model timeout",
        }
    }
}

/// Classify a failure for the health state.
#[must_use]
pub fn classify(error: &SummaryError) -> ReasonClass {
    let text = error.to_string().to_ascii_lowercase();
    if text.contains("rate limit") || text.contains("429") || text.contains("starv") {
        ReasonClass::UpstreamStarvation
    } else if text.contains("timed out")
        || text.contains("timeout")
        || text.contains("did not answer within")
        || text.contains("deadline")
    {
        ReasonClass::Timeout
    } else {
        ReasonClass::Model
    }
}

/// The headline for an agent-identity block, in the owner's words. `#2723
/// vibe-talk-summaries-agent-cert-named`, reworked on observed outcomes: this is
/// what the page and `healthz` say when the gateway's own answer names its
/// agent-identity enforcement, and nothing else earns this sentence.
pub const AGENT_IDENTITY_HEADLINE: &str =
    "summaries blocked: the AI gateway requires an agent identity for this request";

/// A gateway failure as the health surface names it, from the response the gateway
/// actually gave (`#2723`, observed outcomes only — never from a configured path).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservedFailure {
    /// A 403 whose body or reason names the agent-identity enforcement.
    AgentIdentity,
    /// Any other HTTP failure, by status.
    Http(u16),
}

/// Classify a failure from its words: the status line, gateway error code and body
/// a backend folded into its error (`describe_failure`'s one line). `None` when the
/// failure is not an HTTP answer at all (a timeout, an unusable answer).
#[must_use]
pub fn classify_observed(error: &SummaryError) -> Option<ObservedFailure> {
    classify_observed_text(&error.to_string())
}

/// [`classify_observed`] on an error's kept words (a kind's `last_error`).
///
/// The agent-identity class needs BOTH the enforcement words and the 403 status:
/// a refusal that merely quotes the phrase, at any other status, is that status's
/// own failure and not this block.
#[must_use]
pub fn classify_observed_text(text: &str) -> Option<ObservedFailure> {
    let flat = text.to_ascii_lowercase();
    let status = http_status(&flat);
    let enforcement = flat.contains("agentic identity enforcement")
        || flat.contains("agent identity enforcement")
        || flat.contains("agent-identity enforcement");
    if enforcement && status == Some(403) {
        return Some(ObservedFailure::AgentIdentity);
    }
    status.map(ObservedFailure::Http)
}

/// The first `HTTP <status>` in a folded failure line. Byte-wise, never a str
/// slice: failure text can hold non-ASCII words before the status, and slicing a
/// str at a byte offset that is not a char boundary panics.
fn http_status(flat: &str) -> Option<u16> {
    let bytes = flat.as_bytes();
    for at in 0..bytes.len().saturating_sub(5) {
        if bytes[at..at + 5] == *b"http " {
            let digits: Vec<u8> = bytes[at + 5..]
                .iter()
                .copied()
                .take_while(u8::is_ascii_digit)
                .collect();
            if digits.len() == 3 {
                return std::str::from_utf8(&digits).ok()?.parse().ok();
            }
        }
    }
    None
}

/// The one user-facing reason for a failure, categorised and naming no raw
/// gateway body: the raw words stay in the server's logs, and every surface a
/// person reads (healthz, the banner, diagnostics) shows only this.
#[must_use]
pub fn plain_reason_text(text: &str) -> String {
    let flat = text.to_ascii_lowercase();
    match classify_observed_text(text) {
        Some(ObservedFailure::AgentIdentity) => AGENT_IDENTITY_HEADLINE.to_owned(),
        Some(ObservedFailure::Http(401)) => {
            "the gateway does not accept this server's identity (HTTP 401)".to_owned()
        }
        Some(ObservedFailure::Http(403)) => {
            "the gateway refused this request (HTTP 403)".to_owned()
        }
        Some(ObservedFailure::Http(429)) => {
            "the gateway is rate limiting this server (HTTP 429)".to_owned()
        }
        Some(ObservedFailure::Http(status @ 500..=599)) => {
            format!("the gateway is unavailable (HTTP {status})")
        }
        Some(ObservedFailure::Http(status @ 400..=499)) => {
            format!("the gateway refused this request (HTTP {status})")
        }
        Some(ObservedFailure::Http(status)) => {
            format!("the gateway answered with an error (HTTP {status})")
        }
        None if flat.contains("timed out")
            || flat.contains("timeout")
            || flat.contains("did not answer within")
            || flat.contains("deadline") =>
        {
            "the model did not answer in time".to_owned()
        }
        None if flat.contains("declined") => "the model declined to answer".to_owned(),
        None => "the summariser could not complete this request".to_owned(),
    }
}

/// Whether an error says the model itself is gone (withdrawn, renamed, never existed).
#[must_use]
pub fn is_withdrawn(error: &SummaryError) -> bool {
    let text = error.to_string().to_ascii_lowercase();
    text.contains("withdrawn")
        || text.contains("no such model")
        || text.contains("model not found")
        || (text.contains("model") && text.contains("deprecated"))
        || (text.contains("model") && text.contains("unavailable"))
}

/// One kind's health, as diagnostics reports it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KindHealth {
    /// The kind's configuration key (`message`, `thread_name`, ...).
    pub kind: String,
    /// The configured chain, primary first.
    pub chain: Vec<String>,
    /// The model currently serving this kind.
    pub active_model: String,
    /// `ok` or `degraded` (loud).
    pub state: String,
    /// Why it is loud, when it is.
    pub reason: Option<ReasonClass>,
    /// Consecutive requests that failed on every chain model.
    pub consecutive_failures: u32,
    /// Attempts inside the rate window.
    pub window_attempts: usize,
    /// Failures inside the rate window.
    pub window_failures: usize,
    /// The last failure's words, when any.
    pub last_error: Option<String>,
}

/// Thread-naming starvation counters, folded into the one health report by diagnostics.
/// Filled from `ThreadNames`; `#1563` owns their production.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ThreadNamingHealth {
    /// Threads due now and still unnamed.
    pub unnamed_due: u64,
    /// Of those, unnamed for over an hour.
    pub overdue_unnamed: u64,
    /// Channels whose naming reads are paused after provider failures.
    pub paused_channels: u64,
    /// Longest run of consecutive channel pauses.
    pub max_consecutive_pauses: u64,
    /// `ok` or `degraded` (loud at `overdue_unnamed > 0` or `max_consecutive_pauses >= 3`).
    pub state: String,
}

impl ThreadNamingHealth {
    /// Whether naming starvation is loud.
    #[must_use]
    pub fn loud(&self) -> bool {
        self.state == "degraded"
    }
}

/// A configured summarizer backend currently benched for quota exhaustion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExhaustedBackend {
    /// Backend slug (e.g. `codex_session`, `claude_session`, `gemini_api`).
    pub backend: String,
    /// Configured model name for this backend entry.
    pub model: String,
    /// Seconds remaining until this backend's quota cooldown ends.
    pub reset_in_secs: u64,
}

/// The one health report: diagnostics' `summarizer_health`, the page banner's source.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SummarizerHealthReport {
    /// `ok` or `degraded`.
    pub overall: String,
    /// One line naming the active cause and the model in use, when degraded.
    pub headline: Option<String>,
    /// Per-kind model health.
    pub per_kind: Vec<KindHealth>,
    /// Thread-naming starvation, folded in by diagnostics.
    pub thread_naming: ThreadNamingHealth,
    /// Structured list of backends currently benched for quota exhaustion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exhausted_backends: Vec<ExhaustedBackend>,
}

#[derive(Debug)]
struct KindState {
    chain: Vec<String>,
    active: String,
    cooled_until: HashMap<String, Instant>,
    consecutive_failures: u32,
    consecutive_successes: u32,
    window: VecDeque<(Instant, bool)>,
    loud: bool,
    reason: Option<ReasonClass>,
    last_error: Option<String>,
}

impl KindState {
    fn new(chain: &[String]) -> Self {
        Self {
            chain: chain.to_vec(),
            active: chain.first().cloned().unwrap_or_default(),
            cooled_until: HashMap::new(),
            consecutive_failures: 0,
            consecutive_successes: 0,
            window: VecDeque::new(),
            loud: false,
            reason: None,
            last_error: None,
        }
    }

    fn prune(&mut self, now: Instant) {
        while let Some((at, _)) = self.window.front() {
            if now.duration_since(*at) > Duration::from_secs(WINDOW_SECONDS)
                || self.window.len() > WINDOW_LEN
            {
                self.window.pop_front();
            } else {
                break;
            }
        }
        while self.window.len() > WINDOW_LEN {
            self.window.pop_front();
        }
    }

    fn failures(&self) -> usize {
        self.window.iter().filter(|(_, ok)| !ok).count()
    }

    fn evaluate_loud(&mut self) -> bool {
        // Approved rate rule: >=50% failures over the last WINDOW_LEN attempts, with at
        // least WINDOW_MIN_ATTEMPTS in the window. One blip can trip neither rule.
        let rate_loud =
            self.window.len() >= WINDOW_MIN_ATTEMPTS && self.failures() * 2 >= self.window.len();
        let loud = self.consecutive_failures >= LOUD_CONSECUTIVE || rate_loud;
        if loud && !self.loud {
            self.loud = true;
            return true;
        }
        false
    }
}

/// One health standing as a change listener hears it (`#2722`): the report at the
/// moment the standing changed.
pub type HealthListener = std::sync::Arc<dyn Fn(SummarizerHealthReport) + Send + Sync + 'static>;

/// Shared fallback + health state for one backend instance.
pub struct SummarizerHealth {
    cooldown: Duration,
    kinds: Mutex<HashMap<SummaryKind, KindState>>,
    listener: Mutex<Option<HealthListener>>,
    /// An observed agent-identity block stands until a success clears it (`#2723`).
    agent_blocked: Mutex<bool>,
}

impl std::fmt::Debug for SummarizerHealth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SummarizerHealth")
            .field("cooldown", &self.cooldown)
            .finish_non_exhaustive()
    }
}

impl SummarizerHealth {
    /// A tracker that skips a failed model for `cooldown`.
    #[must_use]
    pub fn new(cooldown: Duration) -> Self {
        Self {
            cooldown,
            kinds: Mutex::new(HashMap::new()),
            listener: Mutex::new(None),
            agent_blocked: Mutex::new(false),
        }
    }

    /// Hear every change of standing from now on (`#2722
    /// vibe-talk-summaries-health-live-push`): the listener is called with the new
    /// report when a kind's class appears or clears, and not for an outcome that
    /// leaves the standing as it was. One listener; a later one replaces it.
    pub fn set_listener(&self, listener: HealthListener) {
        *self
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(listener);
    }

    /// Call the listener with the standing after every outcome (`#2722`, liaison
    /// 1756): a thread-naming recovery can ride on an outcome that leaves this
    /// backend's own standing unchanged, so the tracker does not dedup here.
    /// The hub dedups on overall plus class, so an unchanged standing costs one
    /// comparison and pushes nothing.
    fn notify_if_changed(&self) {
        let listener = self
            .listener
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(listener) = listener {
            listener(self.report(Instant::now()));
        }
    }

    /// Note an observed failure's block standing; log the flip, once each way.
    fn note_observed(&self, error: &SummaryError) {
        if !matches!(
            classify_observed(error),
            Some(ObservedFailure::AgentIdentity)
        ) {
            return;
        }
        let mut blocked = self
            .agent_blocked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*blocked {
            *blocked = true;
            drop(blocked);
            // The raw gateway answer lives here and nowhere user-facing: this
            // flip log (once per flip) is its one home (`#2723` (e)).
            tracing::error!(
                target: "summarizer_health",
                error = %error,
                "{AGENT_IDENTITY_HEADLINE}"
            );
        }
    }

    /// A success clears an observed block; log that flip, once.
    fn note_recovered(&self) {
        let mut blocked = self
            .agent_blocked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *blocked {
            *blocked = false;
            drop(blocked);
            tracing::info!(
                target: "summarizer_health",
                "summaries are no longer blocked: the gateway answered"
            );
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SummaryKind, KindState>> {
        self.kinds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The models to try for this request, chain order, cooled ones skipped. When every
    /// model is cooled, the one whose cool-down ends first.
    #[must_use]
    pub fn order(&self, kind: SummaryKind, chain: &[String], now: Instant) -> Vec<String> {
        let mut kinds = self.lock();
        let state = kinds.entry(kind).or_insert_with(|| KindState::new(chain));
        state.chain = chain.to_vec();
        if !chain.contains(&state.active) {
            state.active = chain.first().cloned().unwrap_or_default();
        }
        let ready: Vec<String> = chain
            .iter()
            .filter(|model| {
                state
                    .cooled_until
                    .get(*model)
                    .is_none_or(|until| *until <= now)
            })
            .cloned()
            .collect();
        if !ready.is_empty() {
            return ready;
        }
        chain
            .iter()
            .min_by_key(|model| state.cooled_until.get(*model).copied())
            .cloned()
            .into_iter()
            .collect()
    }

    /// Note that `from` failed and the request is switching to `to`. Logs the switch.
    pub fn note_switch(&self, kind: SummaryKind, from: &str, to: &str, error: &SummaryError) {
        tracing::warn!(
            target: "summarizer_fallback",
            kind = kind.as_str(),
            from_model = from,
            to_model = to,
            withdrawn = is_withdrawn(error),
            error = %error,
            "summariser falling back to the next model in the chain"
        );
        let mut kinds = self.lock();
        if let Some(state) = kinds.get_mut(&kind) {
            state
                .cooled_until
                .insert(from.to_owned(), Instant::now() + self.cooldown);
        }
    }

    /// Cool a model that just failed (without a switch, e.g. the last in the chain).
    pub fn cool(&self, kind: SummaryKind, model: &str, now: Instant) {
        let mut kinds = self.lock();
        if let Some(state) = kinds.get_mut(&kind) {
            state
                .cooled_until
                .insert(model.to_owned(), now + self.cooldown);
        }
    }

    /// Record a success on `model`: it becomes active and counts toward recovery.
    pub fn record_success(&self, kind: SummaryKind, model: &str, now: Instant) {
        {
            let mut kinds = self.lock();
            let Some(state) = kinds.get_mut(&kind) else {
                return;
            };
            state.cooled_until.remove(model);
            state.active = model.to_owned();
            state.consecutive_failures = 0;
            state.consecutive_successes += 1;
            state.window.push_back((now, true));
            state.prune(now);
            if state.loud && state.consecutive_successes >= RECOVER_SUCCESSES {
                state.loud = false;
                state.reason = None;
                tracing::info!(
                    target: "summarizer_health",
                    kind = kind.as_str(),
                    model = model,
                    "summariser recovered; health cleared"
                );
            }
        }
        self.note_recovered();
        self.notify_if_changed();
    }

    /// Record a request that failed on every model it tried. Returns true when this
    /// outcome turned the kind loud (and the ERROR line was logged).
    pub fn record_all_failed(&self, kind: SummaryKind, error: &SummaryError, now: Instant) -> bool {
        let turned_loud = {
            let mut kinds = self.lock();
            let Some(state) = kinds.get_mut(&kind) else {
                return false;
            };
            state.consecutive_failures += 1;
            state.consecutive_successes = 0;
            state.reason = Some(classify(error));
            state.last_error = Some(error.to_string());
            state.window.push_back((now, false));
            state.prune(now);
            if state.evaluate_loud() {
                tracing::error!(
                    target: "summarizer_health",
                    kind = kind.as_str(),
                    active_model = %state.active,
                    chain = %state.chain.join(","),
                    consecutive_failures = state.consecutive_failures,
                    reason = ?state.reason,
                    error = %error,
                    "summariser failing loudly: summaries degraded"
                );
                true
            } else {
                false
            }
        };
        self.note_observed(error);
        self.notify_if_changed();
        turned_loud
    }

    /// The per-kind report (without thread naming, which diagnostics folds in).
    #[must_use]
    pub fn report(&self, now: Instant) -> SummarizerHealthReport {
        let mut kinds = self.lock();
        let mut per_kind = Vec::new();
        let mut headline: Option<String> = None;
        let mut overall = "ok";
        for kind in SummaryKind::ALL {
            let Some(state) = kinds.get_mut(&kind) else {
                continue;
            };
            state.prune(now);
            let state_word = if state.loud { "degraded" } else { "ok" };
            if state.loud {
                overall = "degraded";
                if headline.is_none() {
                    headline = Some(match state.reason {
                        Some(ReasonClass::UpstreamStarvation) => {
                            "thread names delayed: rate limit".to_owned()
                        }
                        _ if state.active != state.chain.first().cloned().unwrap_or_default() => {
                            format!(
                                "using {} for {}: {} failed: {}",
                                state.active,
                                kind.as_str(),
                                state.chain.first().cloned().unwrap_or_default(),
                                plain_reason_text(state.last_error.as_deref().unwrap_or_default())
                            )
                        }
                        _ => format!(
                            "summaries degraded for {}: {} failed: {}",
                            kind.as_str(),
                            state.chain.first().cloned().unwrap_or_default(),
                            plain_reason_text(state.last_error.as_deref().unwrap_or_default())
                        ),
                    });
                }
            }
            per_kind.push(KindHealth {
                kind: kind.as_str().to_owned(),
                chain: state.chain.clone(),
                active_model: state.active.clone(),
                state: state_word.to_owned(),
                reason: state.reason,
                consecutive_failures: state.consecutive_failures,
                window_attempts: state.window.len(),
                window_failures: state.failures(),
                // Categorised only (`#2723` (e)): the raw gateway words stay in
                // the server's logs, never on a surface a person reads.
                last_error: state.last_error.as_deref().map(plain_reason_text),
            });
        }
        // `#2723`: an observed agent-identity block is the standing, whatever the
        // per-kind thresholds say: it names the headline until a success clears it.
        let blocked = *self
            .agent_blocked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if blocked {
            overall = "degraded";
            headline = Some(AGENT_IDENTITY_HEADLINE.to_owned());
        }
        SummarizerHealthReport {
            overall: overall.to_owned(),
            headline,
            per_kind,
            thread_naming: ThreadNamingHealth {
                state: "ok".to_owned(),
                ..ThreadNamingHealth::default()
            },
            exhausted_backends: Vec::new(),
        }
    }
}

/// Fold thread-naming starvation into the one report (diagnostics' merge step).
pub fn merge_thread_naming(
    mut report: SummarizerHealthReport,
    naming: ThreadNamingHealth,
) -> SummarizerHealthReport {
    report.thread_naming = naming;
    if report.thread_naming.loud() && report.overall == "ok" {
        report.overall = "degraded".to_owned();
        report.headline = Some(format!(
            "thread names delayed: {} threads unnamed, naming paused on {} channels",
            report.thread_naming.unnamed_due, report.thread_naming.paused_channels
        ));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(text: &str) -> SummaryError {
        SummaryError::Transport(text.to_owned())
    }

    fn health() -> (SummarizerHealth, Vec<String>) {
        (
            SummarizerHealth::new(Duration::from_secs(300)),
            vec!["primary".to_owned(), "backup".to_owned()],
        )
    }

    #[test]
    fn one_blip_never_goes_loud() {
        let (health, chain) = health();
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        assert!(!health.record_all_failed(SummaryKind::Message, &err("boom"), now));
        health.record_success(SummaryKind::Message, "primary", now);
        let report = health.report(now);
        assert_eq!(report.overall, "ok");
        assert!(report.headline.is_none());
    }

    #[test]
    fn three_consecutive_all_chain_failures_go_loud_and_recover() {
        let (health, chain) = health();
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        assert!(!health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        assert!(!health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        assert!(health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        let report = health.report(now);
        assert_eq!(report.overall, "degraded");
        assert!(report.headline.as_deref().unwrap_or("").contains("primary"));
        health.record_success(SummaryKind::Message, "backup", now);
        assert_eq!(
            health.report(now).overall,
            "degraded",
            "one success must not clear"
        );
        health.record_success(SummaryKind::Message, "backup", now);
        assert_eq!(health.report(now).overall, "ok");
    }

    #[test]
    fn cooled_primary_is_skipped_then_retried_after_cooldown() {
        let (health, chain) = health();
        let now = Instant::now();
        assert_eq!(health.order(SummaryKind::Message, &chain, now), chain);
        health.cool(SummaryKind::Message, "primary", now);
        assert_eq!(
            health.order(SummaryKind::Message, &chain, now),
            vec!["backup".to_owned()]
        );
        let later = now + Duration::from_secs(301);
        assert_eq!(health.order(SummaryKind::Message, &chain, later), chain);
    }

    #[test]
    fn the_listener_hears_every_outcome_and_the_hub_dedups() {
        // Liaison 1756: the tracker calls the listener on EVERY outcome (a
        // thread-naming recovery can ride on one that changes nothing here);
        // dedup on overall plus class is the hub's job, tested in live.rs.
        let (health, chain) = health();
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let heard = std::sync::Arc::clone(&seen);
        health.set_listener(std::sync::Arc::new(move |report| {
            heard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((report.overall, report.headline));
        }));
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        assert!(!health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        assert!(!health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        assert!(health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now));
        health.record_success(SummaryKind::Message, "primary", now);
        health.record_success(SummaryKind::Message, "primary", now);
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            seen.len(),
            5,
            "every outcome reached the listener: {seen:?}"
        );
        assert_eq!(seen[2].0, "degraded");
        assert_eq!(seen[4], ("ok".to_owned(), None));
    }

    #[test]
    fn a_real_listener_publishes_a_failure_then_a_recovery_to_the_hub() {
        // Liaison 1756 wiring proof, in process: a backend outcome -> the real
        // listener -> a real LiveHub -> a subscriber hears degraded, then ok.
        let (health, chain) = health();
        let hub = std::sync::Arc::new(crate::live::LiveHub::new());
        let mut heard = hub.subscribe_summaries_health();
        let publish = std::sync::Arc::clone(&hub);
        let generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        health.set_listener(std::sync::Arc::new(move |report| {
            let next = generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            publish.publish_summaries_health(
                crate::contract::LiveSummariesHealthEvent {
                    overall: report.overall,
                    headline: report.headline,
                },
                next,
            );
        }));
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        for _ in 0..3 {
            health.record_all_failed(SummaryKind::Message, &err("gateway refused"), now);
        }
        let mut saw_degraded = false;
        while let Ok(event) = heard.try_recv() {
            saw_degraded |= event.overall == "degraded";
        }
        assert!(saw_degraded, "the failure was never published as degraded");
        health.record_success(SummaryKind::Message, "primary", now);
        health.record_success(SummaryKind::Message, "primary", now);
        let mut last = None;
        while let Ok(event) = heard.try_recv() {
            last = Some(event);
        }
        assert_eq!(
            last.map(|event| event.overall),
            Some("ok".to_owned()),
            "the recovery was published"
        );
    }

    #[test]
    fn other_http_failures_get_plain_reasons_and_keep_the_loud_threshold() {
        for (words, reason) in [
            (
                "HTTP 403: Forbidden: no access to this model",
                "the gateway refused this request (HTTP 403)",
            ),
            (
                "HTTP 401: Unauthorized",
                "the gateway does not accept this server's identity (HTTP 401)",
            ),
            (
                "HTTP 500: Internal Server Error",
                "the gateway is unavailable (HTTP 500)",
            ),
        ] {
            let (health, chain) = health();
            let now = Instant::now();
            let _ = health.order(SummaryKind::Message, &chain, now);
            let failure = SummaryError::Refused(words.to_owned());
            assert!(
                !matches!(
                    classify_observed(&failure),
                    Some(ObservedFailure::AgentIdentity)
                ),
                "{words} is not the agent-identity enforcement"
            );
            health.record_all_failed(SummaryKind::Message, &failure, now);
            assert_eq!(
                health.report(now).overall,
                "ok",
                "one {words} blip is not loud yet"
            );
            health.record_all_failed(SummaryKind::Message, &failure, now);
            health.record_all_failed(SummaryKind::Message, &failure, now);
            let report = health.report(now);
            assert_eq!(report.overall, "degraded");
            assert!(
                report.headline.as_deref().unwrap_or("").contains(reason),
                "headline for {words} is not the plain reason: {:?}",
                report.headline
            );
            assert!(
                !report
                    .headline
                    .as_deref()
                    .unwrap_or("")
                    .contains("Forbidden")
                    && !report
                        .headline
                        .as_deref()
                        .unwrap_or("")
                        .contains("Unauthorized"),
                "the raw gateway body leaked into the headline: {:?}",
                report.headline
            );
        }
        assert_eq!(classify_observed(&err("did not answer within 30s")), None);
    }

    #[test]
    fn non_ascii_failure_words_never_panic_the_classifiers() {
        // Review MUST 1: a curly quote before the status used to panic every
        // health read by slicing a str at a byte offset.
        let (health, chain) = health();
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        let flowery = SummaryError::Refused("I can’t reach it: HTTP 500: it’s broken".to_owned());
        assert_eq!(
            classify_observed(&flowery),
            Some(ObservedFailure::Http(500))
        );
        for _ in 0..3 {
            health.record_all_failed(SummaryKind::Message, &flowery, now);
        }
        let report = health.report(now);
        assert_eq!(report.overall, "degraded");
        assert!(report
            .headline
            .as_deref()
            .unwrap_or("")
            .contains("the gateway is unavailable (HTTP 500)"));
    }

    #[test]
    fn the_agent_identity_class_requires_the_403_status() {
        // Liaison 1743 (d): the enforcement words at another status are that
        // status's own failure, not the agent-identity block.
        let at_500 =
            SummaryError::Refused("HTTP 500: agentic identity enforcement exploded".to_owned());
        assert_eq!(classify_observed(&at_500), Some(ObservedFailure::Http(500)));
        let at_403 = SummaryError::Refused("HTTP 403: agentic identity enforcement".to_owned());
        assert_eq!(
            classify_observed(&at_403),
            Some(ObservedFailure::AgentIdentity)
        );
    }

    #[test]
    fn a_fallback_headline_carries_no_raw_gateway_body() {
        // Review MUST 2 + liaison 1743 (e): while a backup serves and the kind
        // is still loud, the headline used to carry the primary's raw answer.
        let (health, chain) = health();
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        let raw =
            SummaryError::Refused("HTTP 500: gateway exploded in a plume of raw detail".to_owned());
        for _ in 0..3 {
            health.record_all_failed(SummaryKind::Message, &raw, now);
        }
        health.record_success(SummaryKind::Message, "backup", now);
        let report = health.report(now);
        assert_eq!(
            report.overall, "degraded",
            "one success does not clear loud"
        );
        let headline = report.headline.as_deref().unwrap_or("");
        assert!(headline.contains("using backup for message"), "{headline}");
        assert!(
            !headline.contains("plume"),
            "raw body in headline: {headline}"
        );
        assert!(headline.contains("the gateway is unavailable (HTTP 500)"));
        assert!(report.per_kind[0]
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("the gateway is unavailable (HTTP 500)"));
    }

    #[test]
    fn a_block_as_the_first_outcome_after_attach_is_pushed() {
        // Review MUST 3: attach takes its baseline from the standing now, so a
        // first outcome that blocks is a change, not a silent starting point.
        let (health, chain) = health();
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let heard = std::sync::Arc::clone(&seen);
        health.set_listener(std::sync::Arc::new(move |report| {
            heard
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(report.overall);
        }));
        let now = Instant::now();
        let _ = health.order(SummaryKind::Message, &chain, now);
        health.record_all_failed(
            SummaryKind::Message,
            &SummaryError::Refused("HTTP 403: agentic identity enforcement".to_owned()),
            now,
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            *seen,
            vec!["degraded".to_owned()],
            "the block was never pushed"
        );
    }

    #[test]
    fn withdrawn_and_starvation_reasons_are_kept_apart() {
        assert!(is_withdrawn(&err("model not found: small-elk")));
        assert_eq!(
            classify(&err("rate limit (429) from provider")),
            ReasonClass::UpstreamStarvation
        );
        assert_eq!(classify(&err("gateway refused")), ReasonClass::Model);
    }
}
