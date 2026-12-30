//! Multi-harness summariser failover across an ordered list of backends.
//!
//! Error classification separates three distinct failure modes:
//! - [`FailureKind::QuotaExhausted`]: explicit subscription quota / token-bucket exhaustion
//!   ("out of tokens", "quota", "usage limit", "weekly limit", "5-hour limit", "token bucket",
//!   "credit"). Marks the backend exhausted until its OWN exhausted meter reset timestamp (read
//!   via `agent_usage::{claude,codex}::read`), or `fallback_cooldown` if no meter is >= 99%.
//! - [`FailureKind::RateLimitOrOverload`]: transient HTTP 429 / "too many requests" / "rate limit"
//!   / "overloaded". Uses a short backoff ([`SHORT_RATE_LIMIT_BACKOFF`]) instead of benching
//!   until a 7-day meter reset.
//! - [`FailureKind::LocalLimit`]: local client-side pacing refusal (`"local pacing limit"`).
//!   Returns immediately without benching the backend or spilling over to the next subscription.
//! - [`FailureKind::Transient`]: any other failure (transport blip, unusable shape, spawn error).
//!   Fails over to the next backend for this request with a tiny retry backoff
//!   ([`TRANSIENT_BACKOFF`]) so it is never benched for a quota window.
//!
//! Public health headlines (served on unauthenticated `/healthz` as well as client-config) carry
//! ONLY classified plain text — never raw CLI error messages — so no credential, path, or
//! identity text can leak to unauthenticated callers. Raw error text stays in server logs.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;

use super::discuss::{DiscussExecutor, ToolSpec};
use super::health::{
    HealthListener, KindHealth, ReasonClass, SummarizerHealthReport, ThreadNamingHealth,
};
use super::threads::{ThreadNaming, ThreadRequest};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "failover";

/// Upper bound on how long a reported quota reset may hold a backend out of rotation (7 days).
const MAX_RESET_WAIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Short backoff for transient HTTP 429 / overload errors (never a 7-day meter reset).
pub const SHORT_RATE_LIMIT_BACKOFF: Duration = Duration::from_secs(30);
/// Short backoff for non-quota transient errors so the backend is quickly retried.
pub const TRANSIENT_BACKOFF: Duration = Duration::from_secs(10);

/// Classification of a backend failure for failover and benching decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// Subscription quota / token bucket exhausted: bench until this backend's own reset time.
    QuotaExhausted,
    /// Temporary 429 / overload / rate limit: short backoff only.
    RateLimitOrOverload,
    /// Local client-side pacing limit: do not bench or spill over to the next subscription.
    LocalLimit,
    /// Any other failure (transport, shape, spawn): fail over now, short retry backoff.
    Transient,
}

/// Classify a [`SummaryError`] into quota exhaustion, temporary rate-limit/overload, local limit,
/// or transient failure.
#[must_use]
pub fn classify_failure(error: &SummaryError) -> FailureKind {
    let flat = error.to_string().to_ascii_lowercase();
    if flat.contains("local pacing limit") || flat.contains("the summariser's rate limit") {
        FailureKind::LocalLimit
    } else if flat.contains("out of tokens")
        || flat.contains("quota")
        || flat.contains("usage limit")
        || flat.contains("weekly limit")
        || flat.contains("5-hour limit")
        || flat.contains("token bucket")
        || flat.contains("credit")
    {
        FailureKind::QuotaExhausted
    } else if flat.contains("rate limit")
        || flat.contains("rate_limit")
        || flat.contains("too many requests")
        || flat.contains("http 429")
        || flat.contains(" 429")
        || flat.starts_with("429")
        || flat.contains("overloaded")
    {
        FailureKind::RateLimitOrOverload
    } else {
        FailureKind::Transient
    }
}

/// Reads the next quota reset timestamp (Unix seconds) for a harness provider (`"claude"`,
/// `"codex"`). Abstracted behind a trait so unit tests can supply deterministic reset times
/// without touching live logins.
pub trait QuotaResetReader: Send + Sync {
    /// Return a future Unix timestamp when `provider`'s exhausted bucket resets, if known.
    fn next_reset_unix(&self, provider: &str, now_unix: i64) -> Option<i64>;
}

/// Extract a future reset timestamp from an `agent_usage::model::Sample`.
///
/// Only returns `sample.backoff_until` or the reset time of a meter that is ACTUALLY exhausted
/// (`used_pct >= 99.0`). Never falls back to an unrelated non-exhausted meter (which could bench
/// a backend for up to 7 days on a healthy window).
#[must_use]
pub fn reset_from_sample(sample: &agent_usage::model::Sample, now_unix: i64) -> Option<i64> {
    if let Some(backoff) = sample.backoff_until.filter(|&ts| ts > now_unix) {
        return Some(backoff);
    }
    sample
        .meters
        .iter()
        .filter(|meter| meter.used_pct >= 99.0)
        .filter_map(|meter| meter.resets_at)
        .filter(|&ts| ts > now_unix)
        .max()
}

/// Production quota-reset reader reusing `rs/agent-usage` (`agent_usage::claude::read`,
/// `agent_usage::codex::read`, and `agent_usage::paths::process_env`).
#[derive(Debug, Default)]
pub struct AgentUsageQuotaReader;

impl QuotaResetReader for AgentUsageQuotaReader {
    fn next_reset_unix(&self, provider: &str, now_unix: i64) -> Option<i64> {
        let env = &agent_usage::paths::process_env;
        let sample = match provider {
            "claude" => agent_usage::claude::read(env, now_unix),
            "codex" => agent_usage::codex::read(env, now_unix),
            _ => return None,
        };
        reset_from_sample(&sample, now_unix)
    }
}

/// One configured backend in a [`FailoverSummarizer`] chain.
pub struct FailoverBackend {
    /// Human-readable label for logs and health reports (e.g. `"claude_session:claude-haiku-5-5"`).
    pub label: String,
    /// Backend slug (e.g. `"codex_session"`, `"claude_session"`, `"gemini_api"`).
    pub backend_slug: &'static str,
    /// Configured model name for this entry.
    pub model: String,
    /// Quota-reader provider name (`"claude"`, `"codex"`), when applicable.
    pub provider: Option<&'static str>,
    /// The underlying summariser.
    pub summarizer: Arc<dyn Summarizer>,
}

#[derive(Debug, Clone)]
struct BackendStatus {
    benched_until: Option<Instant>,
    failure_kind: Option<FailureKind>,
    last_error_class: Option<&'static str>,
}

struct FailoverState {
    statuses: Vec<BackendStatus>,
    active_index: usize,
    all_benched: bool,
    listener: Option<HealthListener>,
}

/// Ordered failover across multiple [`Summarizer`] backends with quota-reset tracking.
pub struct FailoverSummarizer {
    backends: Vec<FailoverBackend>,
    quota_reader: Arc<dyn QuotaResetReader>,
    fallback_cooldown: Duration,
    policy: String,
    state: Mutex<FailoverState>,
}

impl FailoverSummarizer {
    /// Build a failover chain using the production [`AgentUsageQuotaReader`].
    #[must_use]
    pub fn new(backends: Vec<FailoverBackend>, fallback_cooldown: Duration) -> Self {
        Self::with_quota_reader(backends, Arc::new(AgentUsageQuotaReader), fallback_cooldown)
    }

    /// Build a failover chain with an injectable [`QuotaResetReader`] (for tests).
    #[must_use]
    pub fn with_quota_reader(
        backends: Vec<FailoverBackend>,
        quota_reader: Arc<dyn QuotaResetReader>,
        fallback_cooldown: Duration,
    ) -> Self {
        let labels: Vec<&str> = backends.iter().map(|b| b.label.as_str()).collect();
        let policy = format!("{PROMPT}\nbackend={BACKEND}\nchain={}", labels.join(">"));
        let statuses = vec![
            BackendStatus {
                benched_until: None,
                failure_kind: None,
                last_error_class: None,
            };
            backends.len()
        ];
        Self {
            backends,
            quota_reader,
            fallback_cooldown,
            policy,
            state: Mutex::new(FailoverState {
                statuses,
                active_index: 0,
                all_benched: false,
                listener: None,
            }),
        }
    }

    fn candidate_order(&self, now: Instant) -> Vec<usize> {
        let mut guard = self.state.lock().expect("failover state poisoned");
        let mut available = Vec::with_capacity(self.backends.len());
        for (idx, status) in guard.statuses.iter_mut().enumerate() {
            match status.benched_until {
                Some(until) if now < until => {}
                Some(_) => {
                    status.benched_until = None;
                    status.failure_kind = None;
                    available.push(idx);
                }
                None => available.push(idx),
            }
        }
        available
    }

    async fn resolve_backoff(&self, index: usize, kind: FailureKind) -> Duration {
        let fallback = self.fallback_cooldown.max(Duration::from_secs(1));
        match kind {
            FailureKind::LocalLimit => Duration::ZERO,
            FailureKind::Transient => TRANSIENT_BACKOFF.min(fallback),
            FailureKind::RateLimitOrOverload => SHORT_RATE_LIMIT_BACKOFF.min(fallback),
            FailureKind::QuotaExhausted => {
                let Some(provider) = self.backends[index].provider else {
                    return fallback;
                };
                let reader = Arc::clone(&self.quota_reader);
                let now_unix = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let reset_unix =
                    tokio::task::spawn_blocking(move || reader.next_reset_unix(provider, now_unix))
                        .await
                        .ok()
                        .flatten();
                match reset_unix {
                    Some(ts) if ts > now_unix => {
                        let secs = (ts - now_unix) as u64;
                        Duration::from_secs(secs).min(MAX_RESET_WAIT)
                    }
                    _ => fallback,
                }
            }
        }
    }

    fn record_success(&self, index: usize) {
        let listener = {
            let mut guard = self.state.lock().expect("failover state poisoned");
            let was_degraded = guard.all_benched || guard.active_index != index;
            guard.statuses[index].benched_until = None;
            guard.statuses[index].failure_kind = None;
            guard.statuses[index].last_error_class = None;
            guard.active_index = index;
            guard.all_benched = false;
            if was_degraded {
                guard.listener.clone()
            } else {
                None
            }
        };
        if let Some(listener) = listener {
            listener(self.health_report(Instant::now()));
        }
    }

    fn record_failure(
        &self,
        index: usize,
        next_index: Option<usize>,
        error: &SummaryError,
        kind: FailureKind,
        wait: Duration,
        now: Instant,
    ) {
        let from = &self.backends[index].label;
        let class_label = match kind {
            FailureKind::QuotaExhausted => "quota_exhausted",
            FailureKind::RateLimitOrOverload => "rate_limited",
            FailureKind::LocalLimit => "local_limit",
            FailureKind::Transient => "transient_error",
        };
        if let Some(next) = next_index {
            let to = &self.backends[next].label;
            tracing::warn!(
                target: "summarizer_health",
                from = %from,
                to = %to,
                failure_class = class_label,
                backoff_secs = wait.as_secs(),
                reason = %error,
                "summarizer backend failed; failing over to next backend"
            );
        } else {
            tracing::error!(
                target: "summarizer_health",
                from = %from,
                failure_class = class_label,
                backoff_secs = wait.as_secs(),
                reason = %error,
                "all configured summarizer backends are benched or failing"
            );
        }
        let listener = {
            let mut guard = self.state.lock().expect("failover state poisoned");
            guard.statuses[index].benched_until = Some(now + wait);
            guard.statuses[index].failure_kind = Some(kind);
            guard.statuses[index].last_error_class = Some(class_label);
            if let Some(next) = next_index {
                guard.active_index = next;
                guard.all_benched = false;
            } else {
                guard.all_benched = true;
            }
            guard.listener.clone()
        };
        if let Some(listener) = listener {
            listener(self.health_report(Instant::now()));
        }
    }

    fn health_report(&self, now: Instant) -> SummarizerHealthReport {
        let guard = self.state.lock().expect("failover state poisoned");
        let mut any_available = false;
        let mut any_quota_exhausted = false;
        let mut any_rate_limited = false;
        let mut soonest_wait: Option<Duration> = None;
        let mut exhausted_labels: Vec<String> = Vec::new();
        let mut exhausted_backends: Vec<super::health::ExhaustedBackend> = Vec::new();
        let mut soonest_quota_wait: Option<Duration> = None;
        for (idx, status) in guard.statuses.iter().enumerate() {
            match status.benched_until {
                Some(until) if now < until => {
                    let rem = until.saturating_duration_since(now);
                    soonest_wait = Some(match soonest_wait {
                        Some(best) => best.min(rem),
                        None => rem,
                    });
                    match status.failure_kind {
                        Some(FailureKind::QuotaExhausted) => {
                            any_quota_exhausted = true;
                            if let Some(b) = self.backends.get(idx) {
                                exhausted_labels.push(b.label.clone());
                                exhausted_backends.push(super::health::ExhaustedBackend {
                                    backend: b.backend_slug.to_owned(),
                                    model: b.model.clone(),
                                    reset_in_secs: rem.as_secs(),
                                });
                            }
                            soonest_quota_wait = Some(match soonest_quota_wait {
                                Some(best) => best.min(rem),
                                None => rem,
                            });
                        }
                        Some(FailureKind::RateLimitOrOverload) => any_rate_limited = true,
                        _ => {}
                    }
                }
                _ => {
                    any_available = true;
                }
            }
        }
        let chain: Vec<String> = self.backends.iter().map(|b| b.label.clone()).collect();
        let active_model = self
            .backends
            .get(guard.active_index)
            .map(|b| b.label.clone())
            .unwrap_or_default();
        if !any_available && !self.backends.is_empty() {
            let wait_text = soonest_wait
                .map(format_duration)
                .unwrap_or_else(|| "soon".to_owned());
            // Public headline (also served on unauthenticated /healthz): classified plain text
            // only, never raw CLI stderr/error strings.
            let headline = if any_quota_exhausted {
                format!(
                    "Summaries paused: all configured summarizer backends are out of tokens/quota \
                     (next reset in {wait_text})"
                )
            } else if any_rate_limited {
                format!(
                    "summaries degraded for failover: all configured summarizer backends are \
                     temporarily rate-limited (retrying in {wait_text})"
                )
            } else {
                format!(
                    "summaries degraded for failover: all configured summarizer backends failed \
                     (retrying in {wait_text})"
                )
            };
            return SummarizerHealthReport {
                overall: "degraded".to_owned(),
                headline: Some(headline),
                per_kind: vec![KindHealth {
                    kind: "failover".to_owned(),
                    chain,
                    active_model,
                    state: "degraded".to_owned(),
                    reason: Some(if any_quota_exhausted || any_rate_limited {
                        ReasonClass::UpstreamStarvation
                    } else {
                        ReasonClass::Model
                    }),
                    consecutive_failures: self.backends.len() as u32,
                    window_attempts: self.backends.len(),
                    window_failures: self.backends.len(),
                    last_error: guard
                        .statuses
                        .get(guard.active_index)
                        .and_then(|s| s.last_error_class.map(str::to_owned)),
                }],
                thread_naming: ThreadNamingHealth {
                    state: "ok".to_owned(),
                    ..Default::default()
                },
                exhausted_backends,
            };
        }
        let partial_headline = if !exhausted_labels.is_empty() {
            let wait_text = soonest_quota_wait
                .map(format_duration)
                .unwrap_or_else(|| "soon".to_owned());
            Some(format!(
                "Using {active_model} ({} out of tokens; next reset in {wait_text})",
                exhausted_labels.join(", ")
            ))
        } else {
            None
        };
        SummarizerHealthReport {
            overall: "ok".to_owned(),
            headline: partial_headline,
            per_kind: vec![KindHealth {
                kind: "failover".to_owned(),
                chain,
                active_model,
                state: "ok".to_owned(),
                reason: None,
                consecutive_failures: 0,
                window_attempts: 0,
                window_failures: 0,
                last_error: None,
            }],
            thread_naming: ThreadNamingHealth {
                state: "ok".to_owned(),
                ..Default::default()
            },
            exhausted_backends,
        }
    }

    fn all_benched_error(&self, now: Instant) -> SummaryError {
        let guard = self.state.lock().expect("failover state poisoned");
        let wait = guard
            .statuses
            .iter()
            .filter_map(|s| s.benched_until)
            .filter(|&until| until > now)
            .map(|until| until.saturating_duration_since(now))
            .min()
            .map(format_duration)
            .unwrap_or_else(|| "soon".to_owned());
        SummaryError::Refused(format!(
            "all configured summarizer backends are temporarily unavailable; next retry in {wait}"
        ))
    }

    async fn run_with_failover_indexed<T, F, Fut>(
        &self,
        mut call: F,
    ) -> Result<(usize, T), SummaryError>
    where
        F: FnMut(Arc<dyn Summarizer>) -> Fut,
        Fut: std::future::Future<Output = Result<T, SummaryError>>,
    {
        if self.backends.is_empty() {
            return Err(SummaryError::NotConfigured("summaries.llm.backends"));
        }
        let now = Instant::now();
        let order = self.candidate_order(now);
        if order.is_empty() {
            return Err(self.all_benched_error(now));
        }
        let mut last_error: Option<SummaryError> = None;
        for (pos, &idx) in order.iter().enumerate() {
            let backend = Arc::clone(&self.backends[idx].summarizer);
            match call(backend).await {
                Ok(value) => {
                    self.record_success(idx);
                    return Ok((idx, value));
                }
                Err(error) => {
                    let kind = classify_failure(&error);
                    if kind == FailureKind::LocalLimit {
                        // Local client-side pacing refusal: never bench this backend or spill
                        // traffic over to the next subscription.
                        return Err(error);
                    }
                    let wait = self.resolve_backoff(idx, kind).await;
                    let next_idx = order.get(pos + 1).copied();
                    self.record_failure(idx, next_idx, &error, kind, wait, Instant::now());
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| self.all_benched_error(Instant::now())))
    }

    async fn run_with_failover<T, F, Fut>(&self, call: F) -> Result<T, SummaryError>
    where
        F: FnMut(Arc<dyn Summarizer>) -> Fut,
        Fut: std::future::Future<Output = Result<T, SummaryError>>,
    {
        self.run_with_failover_indexed(call)
            .await
            .map(|(_, value)| value)
    }
}

fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs.div_ceil(60))
    } else {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    }
}

#[async_trait]
impl Summarizer for FailoverSummarizer {
    fn describe(&self) -> &'static str {
        "multi-harness failover"
    }

    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn active_backend(&self) -> String {
        let guard = self.state.lock().expect("failover state poisoned");
        self.backends
            .get(guard.active_index)
            .map(|b| b.backend_slug.to_owned())
            .unwrap_or_else(|| BACKEND.to_owned())
    }

    fn active_model(&self) -> Option<String> {
        let guard = self.state.lock().expect("failover state poisoned");
        self.backends
            .get(guard.active_index)
            .map(|b| b.model.clone())
    }

    fn policy_input(&self) -> &str {
        &self.policy
    }

    fn unavailable_reason(&self) -> Option<String> {
        if self.backends.is_empty() {
            return Some("summaries.llm.backends is empty".to_owned());
        }
        let reasons: Vec<String> = self
            .backends
            .iter()
            .filter_map(|b| b.summarizer.unavailable_reason())
            .collect();
        if reasons.len() == self.backends.len() {
            Some(reasons.join("; "))
        } else {
            None
        }
    }

    fn summarizer_health(&self) -> Option<SummarizerHealthReport> {
        Some(self.health_report(Instant::now()))
    }

    fn attach_health_listener(&self, listener: HealthListener) {
        self.state.lock().expect("failover state poisoned").listener = Some(listener);
    }

    fn names_threads(&self) -> bool {
        self.backends.iter().any(|b| b.summarizer.names_threads())
    }

    async fn name_thread(&self, request: &ThreadRequest<'_>) -> Result<ThreadNaming, SummaryError> {
        self.run_with_failover(|backend| async move { backend.name_thread(request).await })
            .await
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        self.run_with_failover(
            |backend| async move { backend.complete_prompt(system, prompt).await },
        )
        .await
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<super::PromptCompletion, SummaryError> {
        let (idx, inner) = self
            .run_with_failover_indexed(|backend| async move {
                backend.complete_prompt_with_meta(system, prompt).await
            })
            .await?;
        let winner = &self.backends[idx];
        Ok(super::PromptCompletion {
            text: inner.text,
            backend: winner.backend_slug.to_owned(),
            // Only the entry that answered knows its dialect, and an
            // Anthropic primary beside a Vertex fallback is exactly
            // the pair the slug alone can't tell apart (`#3457`).
            dialect: inner.dialect,
            model: inner.model,
        })
    }

    async fn complete_followup(
        &self,
        system: &str,
        prompt: &str,
        tools: &[ToolSpec],
        executor: &dyn DiscussExecutor,
    ) -> Result<String, SummaryError> {
        self.run_with_failover(|backend| async move {
            backend
                .complete_followup(system, prompt, tools, executor)
                .await
        })
        .await
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        self.run_with_failover(|backend| async move { backend.summarize(request).await })
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent_usage::model::{Meter, Sample, Status};

    use super::*;

    struct ScriptedBackend {
        name: &'static str,
        calls: AtomicUsize,
        outcome: Mutex<Result<String, SummaryError>>,
    }

    impl ScriptedBackend {
        fn ok(name: &'static str, reply: &str) -> Arc<Self> {
            Arc::new(Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(Ok(reply.to_owned())),
            })
        }

        fn refused(name: &'static str, error: &str) -> Arc<Self> {
            Arc::new(Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(Err(SummaryError::Refused(error.to_owned()))),
            })
        }

        fn transport_err(name: &'static str, error: &str) -> Arc<Self> {
            Arc::new(Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(Err(SummaryError::Transport(error.to_owned()))),
            })
        }

        fn set_ok(&self, reply: &str) {
            *self.outcome.lock().unwrap() = Ok(reply.to_owned());
        }

        fn set_refused(&self, error: &str) {
            *self.outcome.lock().unwrap() = Err(SummaryError::Refused(error.to_owned()));
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Summarizer for ScriptedBackend {
        fn describe(&self) -> &'static str {
            self.name
        }

        fn backend(&self) -> &'static str {
            self.name
        }

        fn names_threads(&self) -> bool {
            true
        }

        async fn name_thread(
            &self,
            _request: &ThreadRequest<'_>,
        ) -> Result<ThreadNaming, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &*self.outcome.lock().unwrap() {
                Ok(text) => Ok(ThreadNaming {
                    slug: "test-thread".to_owned(),
                    sentence: text.clone(),
                    cut_at: None,
                }),
                Err(SummaryError::Refused(e)) => Err(SummaryError::Refused(e.clone())),
                Err(SummaryError::Transport(e)) => Err(SummaryError::Transport(e.clone())),
                Err(other) => Err(SummaryError::Transport(other.to_string())),
            }
        }

        async fn complete_prompt(
            &self,
            _system: &str,
            _prompt: &str,
        ) -> Result<String, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &*self.outcome.lock().unwrap() {
                Ok(text) => Ok(text.clone()),
                Err(SummaryError::Refused(e)) => Err(SummaryError::Refused(e.clone())),
                Err(SummaryError::Transport(e)) => Err(SummaryError::Transport(e.clone())),
                Err(other) => Err(SummaryError::Transport(other.to_string())),
            }
        }

        async fn summarize(&self, _request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &*self.outcome.lock().unwrap() {
                Ok(text) => Ok(Summary {
                    text: text.clone(),
                    cut_at: None,
                }),
                Err(SummaryError::Refused(e)) => Err(SummaryError::Refused(e.clone())),
                Err(SummaryError::Transport(e)) => Err(SummaryError::Transport(e.clone())),
                Err(other) => Err(SummaryError::Transport(other.to_string())),
            }
        }
    }

    struct FixedQuotaReader {
        offset_secs: i64,
        calls: AtomicUsize,
    }

    impl FixedQuotaReader {
        fn new(offset_secs: i64) -> Arc<Self> {
            Arc::new(Self {
                offset_secs,
                calls: AtomicUsize::new(0),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl QuotaResetReader for FixedQuotaReader {
        fn next_reset_unix(&self, _provider: &str, now_unix: i64) -> Option<i64> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Some(now_unix + self.offset_secs)
        }
    }

    fn sample_message() -> crate::model::Message {
        crate::model::Message {
            system: None,
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("1".to_owned()),
            channel_id: crate::model::ChannelId("100".to_owned()),
            author: "alice".to_owned(),
            author_id: crate::model::UserId("2".to_owned()),
            author_is_bot: false,
            content: "a long message to summarize".to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            bridge_warning: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            timestamp: "2026-12-21T00:00:00Z".to_owned(),
            spoken_time: "midnight".to_owned(),
            reply_to: None,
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

    #[tokio::test]
    async fn quota_wall_fails_over_short_circuits_when_all_exhausted_and_never_leaks_raw_error() {
        let secret_token = "sk-secret-raw-cli-stderr-leak";
        let claude = ScriptedBackend::refused(
            "claude_session",
            &format!("out of tokens: weekly limit reached ({secret_token})"),
        );
        let codex = ScriptedBackend::ok("codex_session", "Codex summary.");
        let third = ScriptedBackend::ok("fallback_session", "Fallback summary.");
        let reader = FixedQuotaReader::new(600);
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    backend_slug: "claude_session",
                    model: "claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: claude.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    backend_slug: "codex_session",
                    model: "gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: codex.clone(),
                },
                FailoverBackend {
                    label: "fallback_session:small".to_owned(),
                    backend_slug: "fallback_session",
                    model: "small".to_owned(),
                    provider: None,
                    summarizer: third.clone(),
                },
            ],
            reader.clone(),
            Duration::from_secs(60),
        );

        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);

        // First call tries Claude (quota wall) -> fails over to Codex.
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Codex summary."
        );
        assert_eq!(failover.active_backend(), "codex_session");
        assert_eq!(failover.active_model().as_deref(), Some("gpt-5.4-mini"));
        let partial = failover.summarizer_health().unwrap();
        assert_eq!(partial.overall, "ok");
        assert!(
            partial.headline.as_deref().unwrap_or("").starts_with(
                "Using codex_session:gpt-5.4-mini (claude_session:claude-haiku-5-5 out of tokens"
            ),
            "partial exhaustion headline should name active and exhausted backends: {:?}",
            partial.headline
        );
        assert_eq!(claude.calls(), 1);
        assert_eq!(codex.calls(), 1);
        assert_eq!(reader.calls(), 1);

        // Second call skips exhausted Claude and goes straight to Codex.
        assert_eq!(
            failover.complete_prompt("sys", "discuss").await.unwrap(),
            "Codex summary."
        );
        assert_eq!(claude.calls(), 1);
        assert_eq!(codex.calls(), 2);

        // Codex hits quota -> fails over to third backend; then third hits quota -> all exhausted.
        codex.set_refused(&format!("quota exceeded ({secret_token})"));
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Fallback summary."
        );
        third.set_refused(&format!("usage limit reached ({secret_token})"));
        let _ = failover.summarize(&req).await.unwrap_err();

        // All-exhausted short-circuit: next call returns immediately WITHOUT invoking any backend.
        let calls_before = (claude.calls(), codex.calls(), third.calls());
        let short_circuit = failover.summarize(&req).await.unwrap_err();
        assert!(short_circuit
            .to_string()
            .contains("temporarily unavailable"));
        assert_eq!(
            (claude.calls(), codex.calls(), third.calls()),
            calls_before,
            "all-exhausted short-circuit must not call any backend"
        );

        // Public health headline (also served on unauthenticated /healthz) never leaks raw CLI text.
        let health = failover.summarizer_health().unwrap();
        assert_eq!(health.overall, "degraded");
        let headline = health.headline.as_deref().unwrap_or("");
        assert!(
            headline.starts_with(
                "Summaries paused: all configured summarizer backends are out of tokens/quota"
            ),
            "unexpected headline: {headline}"
        );
        assert!(
            !headline.contains(secret_token),
            "raw CLI error leaked into public health headline: {headline}"
        );
    }

    #[tokio::test]
    async fn overload_and_transient_errors_do_not_query_quota_reset() {
        let primary = ScriptedBackend::refused("claude_session", "HTTP 429 overloaded");
        let secondary = ScriptedBackend::ok("codex_session", "Secondary summary.");
        let reader = FixedQuotaReader::new(7 * 24 * 3600);
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    backend_slug: "claude_session",
                    model: "claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: primary.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    backend_slug: "codex_session",
                    model: "gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: secondary.clone(),
                },
            ],
            reader.clone(),
            Duration::from_secs(300),
        );

        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Secondary summary."
        );
        assert_eq!(
            reader.calls(),
            0,
            "429/overloaded must use short backoff, never query a 7-day quota meter reset"
        );

        // Non-quota transient transport error also never queries quota reset.
        let broken = ScriptedBackend::transport_err("claude_session", "connection reset by peer");
        let healthy = ScriptedBackend::ok("codex_session", "Healthy.");
        let reader2 = FixedQuotaReader::new(3600);
        let failover2 = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    backend_slug: "claude_session",
                    model: "claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: broken.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    backend_slug: "codex_session",
                    model: "gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: healthy.clone(),
                },
            ],
            reader2.clone(),
            Duration::from_secs(300),
        );
        assert_eq!(failover2.summarize(&req).await.unwrap().text, "Healthy.");
        assert_eq!(
            reader2.calls(),
            0,
            "non-quota transient errors must not query quota reset"
        );
    }

    #[tokio::test]
    async fn local_pacing_limit_does_not_bench_or_fail_over() {
        let primary = ScriptedBackend::transport_err(
            "claude_session",
            "local pacing limit: claude_session would wait 45s (past 30s deadline)",
        );
        let secondary = ScriptedBackend::ok("codex_session", "Should not be called.");
        let reader = FixedQuotaReader::new(600);
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    backend_slug: "claude_session",
                    model: "claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: primary.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    backend_slug: "codex_session",
                    model: "gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: secondary.clone(),
                },
            ],
            reader.clone(),
            Duration::from_secs(300),
        );
        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);
        let err = failover.summarize(&req).await.unwrap_err();
        assert!(err.to_string().contains("local pacing limit"));
        assert_eq!(primary.calls(), 1);
        assert_eq!(
            secondary.calls(),
            0,
            "local pacing refusal must not spill over to the next subscription"
        );
        assert_eq!(reader.calls(), 0);
        assert_eq!(
            failover.summarizer_health().unwrap().overall,
            "ok",
            "local pacing refusal must not bench or degrade the backend"
        );
        assert_eq!(
            classify_failure(&SummaryError::Transport(
                "the summariser's rate limit (15 a minute, burst 3) has no free call for another 12s"
                    .to_owned()
            )),
            FailureKind::LocalLimit,
            "HTTP backend local rate-limiter refusals must map to LocalLimit"
        );
        // Primary is NOT benched: once its local limiter allows a call, it serves immediately.
        primary.set_ok("Primary served.");
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Primary served."
        );
        assert_eq!(primary.calls(), 2);
        assert_eq!(secondary.calls(), 0);
    }

    #[tokio::test]
    async fn exhausted_backend_recovers_after_reset_elapses() {
        let claude = ScriptedBackend::refused("claude_session", "out of tokens");
        let codex = ScriptedBackend::ok("codex_session", "Codex fallback.");
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    backend_slug: "claude_session",
                    model: "claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: claude.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    backend_slug: "codex_session",
                    model: "gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: codex.clone(),
                },
            ],
            FixedQuotaReader::new(1),
            Duration::from_secs(1),
        );

        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Codex fallback."
        );
        assert_eq!(claude.calls(), 1);

        claude.set_ok("Claude recovered.");
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Claude recovered."
        );
        assert_eq!(claude.calls(), 2);
        assert_eq!(failover.summarizer_health().unwrap().overall, "ok");
    }

    #[test]
    fn agent_usage_quota_reader_uses_only_exhausted_meters_or_backoff() {
        let now = 1_700_000_000;
        // Healthy 5h meter (10% used) + healthy weekly meter (40% used, resets in 7d) -> None!
        let mut healthy = Sample::new("claude", now, Status::Ok);
        healthy.meters = vec![
            Meter {
                id: "session".into(),
                label: "5h".into(),
                used_pct: 10.0,
                resets_at: Some(now + 18_000),
                window_mins: Some(300),
            },
            Meter {
                id: "weekly".into(),
                label: "weekly".into(),
                used_pct: 40.0,
                resets_at: Some(now + 7 * 86_400),
                window_mins: Some(10_080),
            },
        ];
        assert_eq!(
            reset_from_sample(&healthy, now),
            None,
            "must never bench until an unrelated non-exhausted meter's reset"
        );

        // Exhausted 5h meter (100% used) + healthy weekly meter -> returns 5h reset, not weekly!
        let mut exhausted_5h = healthy.clone();
        exhausted_5h.meters[0].used_pct = 100.0;
        assert_eq!(reset_from_sample(&exhausted_5h, now), Some(now + 18_000));

        // Explicit backoff_until takes precedence.
        let mut backed_off = healthy.clone();
        backed_off.backoff_until = Some(now + 120);
        assert_eq!(reset_from_sample(&backed_off, now), Some(now + 120));
    }

    #[tokio::test]
    async fn failover_preserves_inner_override_model_and_explicit_unknown() {
        struct OverrideBackend {
            model: Option<&'static str>,
        }

        #[async_trait]
        impl Summarizer for OverrideBackend {
            fn describe(&self) -> &'static str {
                "override"
            }
            fn backend(&self) -> &'static str {
                "messages_api"
            }
            async fn summarize(&self, _req: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
                Ok(Summary {
                    text: "ok".to_owned(),
                    cut_at: None,
                })
            }
            async fn complete_prompt(&self, _s: &str, _p: &str) -> Result<String, SummaryError> {
                Ok("inner answer".to_owned())
            }
            async fn complete_prompt_with_meta(
                &self,
                _s: &str,
                _p: &str,
            ) -> Result<super::super::PromptCompletion, SummaryError> {
                Ok(super::super::PromptCompletion {
                    text: "inner answer".to_owned(),
                    backend: "messages_api".to_owned(),
                    dialect: Some("vertex".to_owned()),
                    model: self.model.map(str::to_owned),
                })
            }
        }

        let with_override = FailoverSummarizer::with_quota_reader(
            vec![FailoverBackend {
                label: "messages_api:default-model".to_owned(),
                backend_slug: "messages_api",
                model: "default-model".to_owned(),
                provider: None,
                summarizer: Arc::new(OverrideBackend {
                    model: Some("side-agent-fallback-model"),
                }),
            }],
            FixedQuotaReader::new(60),
            Duration::from_secs(60),
        );
        let done = with_override
            .complete_prompt_with_meta("sys", "prompt")
            .await
            .unwrap();
        assert_eq!(done.backend, "messages_api");
        // The dialect survives failover too (`#3457`). A Vertex entry
        // serving the primary's model isn't the primary, whatever
        // the slug says.
        assert_eq!(done.dialect.as_deref(), Some("vertex"));
        assert_eq!(
            done.winner().label(),
            "messages_api (vertex)/side-agent-fallback-model"
        );
        assert_eq!(done.model.as_deref(), Some("side-agent-fallback-model"));

        let with_unknown = FailoverSummarizer::with_quota_reader(
            vec![FailoverBackend {
                label: "messages_api:default-model".to_owned(),
                backend_slug: "messages_api",
                model: "default-model".to_owned(),
                provider: None,
                summarizer: Arc::new(OverrideBackend { model: None }),
            }],
            FixedQuotaReader::new(60),
            Duration::from_secs(60),
        );
        let done_unknown = with_unknown
            .complete_prompt_with_meta("sys", "prompt")
            .await
            .unwrap();
        assert_eq!(done_unknown.model, None);
    }
}
