//! Multi-harness summariser failover across an ordered list of backends.
//!
//! When one backend hits a quota / rate-limit / "out of tokens" wall, it is marked exhausted
//! until its provider's quota reset time (read via `agent_usage::{claude,codex,agy}::read`,
//! reusing the suite's existing quota readers rather than duplicating them) or a configured
//! backoff, and traffic immediately fails over to the next configured backend — logging every
//! switch loudly under `target: "summarizer_health"`. When every configured backend is
//! exhausted, [`FailoverSummarizer::summarizer_health`] surfaces `"Summaries paused: all
//! configured summarizer backends are out of tokens/quota ..."` so the UI shows it clearly.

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

/// Reads the next quota reset timestamp (Unix seconds) for a harness provider (`"claude"`,
/// `"codex"`, `"agy"`). Abstracted behind a trait so unit tests can supply deterministic reset
/// times without touching live logins.
pub trait QuotaResetReader: Send + Sync {
    /// Return a future Unix timestamp when `provider`'s exhausted bucket resets, if known.
    fn next_reset_unix(&self, provider: &str, now_unix: i64) -> Option<i64>;
}

/// Production quota-reset reader reusing `rs/agent-usage` (`agent_usage::claude::read`,
/// `agent_usage::codex::read`, `agent_usage::agy::read`, and `agent_usage::paths::process_env`).
#[derive(Debug, Default)]
pub struct AgentUsageQuotaReader;

impl QuotaResetReader for AgentUsageQuotaReader {
    fn next_reset_unix(&self, provider: &str, now_unix: i64) -> Option<i64> {
        let env = &agent_usage::paths::process_env;
        let sample = match provider {
            "claude" => agent_usage::claude::read(env, now_unix),
            "codex" => agent_usage::codex::read(env, now_unix),
            "agy" => agent_usage::agy::read(env, now_unix),
            _ => return None,
        };
        if let Some(backoff) = sample.backoff_until.filter(|&ts| ts > now_unix) {
            return Some(backoff);
        }
        // Prefer the reset time of an actually exhausted meter (>= 99% used); if none is
        // reported at >= 99% yet (e.g. lag between live refusal and meter snapshot), fall back
        // to the soonest future reset among all reported meters.
        let exhausted_reset = sample
            .meters
            .iter()
            .filter(|meter| meter.used_pct >= 99.0)
            .filter_map(|meter| meter.resets_at)
            .filter(|&ts| ts > now_unix)
            .max();
        if exhausted_reset.is_some() {
            return exhausted_reset;
        }
        sample
            .meters
            .iter()
            .filter_map(|meter| meter.resets_at)
            .filter(|&ts| ts > now_unix)
            .min()
    }
}

/// Whether a [`SummaryError`] indicates a quota wall, rate limit, or exhausted token bucket.
#[must_use]
pub fn is_quota_or_rate_limit(error: &SummaryError) -> bool {
    let flat = error.to_string().to_ascii_lowercase();
    flat.contains("out of tokens")
        || flat.contains("quota")
        || flat.contains("rate limit")
        || flat.contains("rate_limit")
        || flat.contains("usage limit")
        || flat.contains("weekly limit")
        || flat.contains("5-hour limit")
        || flat.contains("token bucket")
        || flat.contains("credit")
        || flat.contains("too many requests")
        || flat.contains("http 429")
        || flat.contains(" 429")
        || flat.starts_with("429")
        || flat.contains("overloaded")
        || flat.contains("exhausted")
}

/// One configured backend in a [`FailoverSummarizer`] chain.
pub struct FailoverBackend {
    /// Human-readable label for logs and health reports (e.g. `"claude_session:claude-haiku-5-5"`).
    pub label: String,
    /// Quota-reader provider name (`"claude"`, `"codex"`, `"agy"`), when applicable.
    pub provider: Option<&'static str>,
    /// The underlying summariser.
    pub summarizer: Arc<dyn Summarizer>,
}

#[derive(Debug, Clone)]
struct BackendStatus {
    exhausted_until: Option<Instant>,
    quota_exhausted: bool,
    last_error: Option<String>,
}

struct FailoverState {
    statuses: Vec<BackendStatus>,
    active_index: usize,
    all_exhausted: bool,
    last_error: Option<String>,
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
                exhausted_until: None,
                quota_exhausted: false,
                last_error: None,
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
                all_exhausted: false,
                last_error: None,
                listener: None,
            }),
        }
    }

    fn candidate_order(&self, now: Instant) -> Vec<usize> {
        let mut guard = self.state.lock().expect("failover state poisoned");
        let mut available = Vec::with_capacity(self.backends.len());
        let mut exhausted = Vec::new();
        for (idx, status) in guard.statuses.iter_mut().enumerate() {
            match status.exhausted_until {
                Some(until) if now < until => exhausted.push((until, idx)),
                Some(_) => {
                    // Reset / backoff elapsed: clear exhaustion so this backend is retried.
                    status.exhausted_until = None;
                    status.quota_exhausted = false;
                    available.push(idx);
                }
                None => available.push(idx),
            }
        }
        // Only try non-exhausted backends; if ALL are exhausted, we return empty so we don't
        // hammer exhausted subscriptions while waiting for their reset.
        available
    }

    async fn resolve_exhaustion_wait(&self, index: usize, quota_hit: bool) -> Duration {
        let fallback = self.fallback_cooldown.max(Duration::from_secs(1));
        if !quota_hit {
            return fallback;
        }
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

    fn record_success(&self, index: usize) {
        let listener = {
            let mut guard = self.state.lock().expect("failover state poisoned");
            let was_degraded = guard.all_exhausted || guard.active_index != index;
            guard.statuses[index].exhausted_until = None;
            guard.statuses[index].quota_exhausted = false;
            guard.statuses[index].last_error = None;
            guard.active_index = index;
            guard.all_exhausted = false;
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
        quota_hit: bool,
        wait: Duration,
        now: Instant,
    ) {
        let from = &self.backends[index].label;
        if let Some(next) = next_index {
            let to = &self.backends[next].label;
            tracing::warn!(
                target: "summarizer_health",
                from = %from,
                to = %to,
                quota_hit,
                exhausted_for_secs = wait.as_secs(),
                reason = %error,
                "summarizer backend failed; failing over to next backend"
            );
        } else {
            tracing::error!(
                target: "summarizer_health",
                from = %from,
                quota_hit,
                exhausted_for_secs = wait.as_secs(),
                reason = %error,
                "all configured summarizer backends are exhausted or failing"
            );
        }
        let listener = {
            let mut guard = self.state.lock().expect("failover state poisoned");
            guard.statuses[index].exhausted_until = Some(now + wait);
            guard.statuses[index].quota_exhausted = quota_hit;
            guard.statuses[index].last_error = Some(error.to_string());
            guard.last_error = Some(error.to_string());
            if let Some(next) = next_index {
                guard.active_index = next;
                guard.all_exhausted = false;
            } else {
                guard.all_exhausted = true;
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
        let mut soonest_wait: Option<Duration> = None;
        for status in &guard.statuses {
            match status.exhausted_until {
                Some(until) if now < until => {
                    let rem = until.saturating_duration_since(now);
                    soonest_wait = Some(match soonest_wait {
                        Some(best) => best.min(rem),
                        None => rem,
                    });
                    if status.quota_exhausted {
                        any_quota_exhausted = true;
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
            let err_tail = guard
                .last_error
                .as_deref()
                .map(|e| format!("; last error: {e}"))
                .unwrap_or_default();
            let headline = if any_quota_exhausted {
                format!(
                    "Summaries paused: all configured summarizer backends are out of tokens/quota \
                     (next reset in {wait_text}{err_tail})"
                )
            } else {
                format!(
                    "summaries degraded for failover: all configured summarizer backends failed \
                     (retrying in {wait_text}{err_tail})"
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
                    reason: Some(if any_quota_exhausted {
                        ReasonClass::UpstreamStarvation
                    } else {
                        ReasonClass::Model
                    }),
                    consecutive_failures: self.backends.len() as u32,
                    window_attempts: self.backends.len(),
                    window_failures: self.backends.len(),
                    last_error: guard.last_error.clone(),
                }],
                thread_naming: ThreadNamingHealth {
                    state: "ok".to_owned(),
                    ..Default::default()
                },
            };
        }
        SummarizerHealthReport {
            overall: "ok".to_owned(),
            headline: None,
            per_kind: vec![KindHealth {
                kind: "failover".to_owned(),
                chain,
                active_model,
                state: "ok".to_owned(),
                reason: None,
                consecutive_failures: 0,
                window_attempts: 0,
                window_failures: 0,
                last_error: guard.last_error.clone(),
            }],
            thread_naming: ThreadNamingHealth {
                state: "ok".to_owned(),
                ..Default::default()
            },
        }
    }

    fn all_exhausted_error(&self, now: Instant) -> SummaryError {
        let guard = self.state.lock().expect("failover state poisoned");
        let wait = guard
            .statuses
            .iter()
            .filter_map(|s| s.exhausted_until)
            .filter(|&until| until > now)
            .map(|until| until.saturating_duration_since(now))
            .min()
            .map(format_duration)
            .unwrap_or_else(|| "soon".to_owned());
        SummaryError::Refused(format!(
            "all configured summarizer backends are out of tokens/quota; next reset in {wait}"
        ))
    }

    async fn run_with_failover<T, F, Fut>(&self, mut call: F) -> Result<T, SummaryError>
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
            return Err(self.all_exhausted_error(now));
        }
        let mut last_error: Option<SummaryError> = None;
        for (pos, &idx) in order.iter().enumerate() {
            let backend = Arc::clone(&self.backends[idx].summarizer);
            match call(backend).await {
                Ok(value) => {
                    self.record_success(idx);
                    return Ok(value);
                }
                Err(error) => {
                    let quota_hit = is_quota_or_rate_limit(&error);
                    let wait = self.resolve_exhaustion_wait(idx, quota_hit).await;
                    let next_idx = order.get(pos + 1).copied();
                    self.record_failure(idx, next_idx, &error, quota_hit, wait, Instant::now());
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| self.all_exhausted_error(Instant::now())))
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

    use super::*;

    struct ScriptedBackend {
        name: &'static str,
        calls: AtomicUsize,
        outcome: Mutex<Result<String, String>>,
    }

    impl ScriptedBackend {
        fn ok(name: &'static str, reply: &str) -> Arc<Self> {
            Arc::new(Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(Ok(reply.to_owned())),
            })
        }

        fn err(name: &'static str, error: &str) -> Arc<Self> {
            Arc::new(Self {
                name,
                calls: AtomicUsize::new(0),
                outcome: Mutex::new(Err(error.to_owned())),
            })
        }

        fn set_ok(&self, reply: &str) {
            *self.outcome.lock().unwrap() = Ok(reply.to_owned());
        }

        fn set_err(&self, error: &str) {
            *self.outcome.lock().unwrap() = Err(error.to_owned());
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
                Err(error) => Err(SummaryError::Refused(error.clone())),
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
                Err(error) => Err(SummaryError::Refused(error.clone())),
            }
        }

        async fn summarize(&self, _request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match &*self.outcome.lock().unwrap() {
                Ok(text) => Ok(Summary {
                    text: text.clone(),
                    cut_at: None,
                }),
                Err(error) => Err(SummaryError::Refused(error.clone())),
            }
        }
    }

    struct FixedQuotaReader {
        offset_secs: i64,
    }

    impl QuotaResetReader for FixedQuotaReader {
        fn next_reset_unix(&self, _provider: &str, now_unix: i64) -> Option<i64> {
            Some(now_unix + self.offset_secs)
        }
    }

    fn sample_message() -> crate::model::Message {
        crate::model::Message {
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
    async fn fails_over_on_quota_wall_and_skips_exhausted_backend_until_reset() {
        let claude = ScriptedBackend::err("claude_session", "out of tokens: weekly limit reached");
        let codex = ScriptedBackend::ok("codex_session", "Codex summary.");
        let agy = ScriptedBackend::ok("agy_session", "Agy summary.");
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: claude.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: codex.clone(),
                },
                FailoverBackend {
                    label: "agy_session:gemini-4-hydrogen-low".to_owned(),
                    provider: Some("agy"),
                    summarizer: agy.clone(),
                },
            ],
            Arc::new(FixedQuotaReader { offset_secs: 600 }),
            Duration::from_secs(60),
        );

        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);

        // First call tries Claude (hits quota wall), fails over to Codex.
        let first = failover.summarize(&req).await.expect("codex answers");
        assert_eq!(first.text, "Codex summary.");
        assert_eq!(claude.calls(), 1);
        assert_eq!(codex.calls(), 1);
        assert_eq!(agy.calls(), 0);

        // Second call skips exhausted Claude and goes straight to Codex.
        let second = failover
            .complete_prompt("sys", "discuss")
            .await
            .expect("codex answers discuss");
        assert_eq!(second, "Codex summary.");
        assert_eq!(claude.calls(), 1, "exhausted claude must be skipped");
        assert_eq!(codex.calls(), 2);

        // Now Codex hits rate limit -> fails over to Agy.
        codex.set_err("HTTP 429 rate limit exceeded");
        let third = failover.summarize(&req).await.expect("agy answers");
        assert_eq!(third.text, "Agy summary.");
        assert_eq!(agy.calls(), 1);
        assert_eq!(
            failover.summarizer_health().unwrap().overall,
            "ok",
            "healthy while at least one backend serves"
        );

        // Now Agy also hits quota -> all backends exhausted; UI health headline surfaces it.
        agy.set_err("quota exhausted");
        let err = failover.summarize(&req).await.unwrap_err();
        assert!(err.to_string().contains("quota exhausted"));
        let health = failover.summarizer_health().unwrap();
        assert_eq!(health.overall, "degraded");
        let headline = health.headline.as_deref().unwrap_or("");
        assert!(
            headline.starts_with(
                "Summaries paused: all configured summarizer backends are out of tokens/quota"
            ),
            "unexpected headline: {headline}"
        );
    }

    #[tokio::test]
    async fn exhausted_backend_recovers_after_reset_elapses() {
        let claude = ScriptedBackend::err("claude_session", "out of tokens");
        let codex = ScriptedBackend::ok("codex_session", "Codex fallback.");
        let failover = FailoverSummarizer::with_quota_reader(
            vec![
                FailoverBackend {
                    label: "claude_session:claude-haiku-5-5".to_owned(),
                    provider: Some("claude"),
                    summarizer: claude.clone(),
                },
                FailoverBackend {
                    label: "codex_session:gpt-5.4-mini".to_owned(),
                    provider: Some("codex"),
                    summarizer: codex.clone(),
                },
            ],
            Arc::new(FixedQuotaReader { offset_secs: 1 }),
            Duration::from_secs(1),
        );

        let msg = sample_message();
        let req = SummaryRequest::new(&msg, &[], 160);
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Codex fallback."
        );
        assert_eq!(claude.calls(), 1);

        // Claude recovers after its 1-second reset window.
        claude.set_ok("Claude recovered.");
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(
            failover.summarize(&req).await.unwrap().text,
            "Claude recovered."
        );
        assert_eq!(claude.calls(), 2);
        assert_eq!(failover.summarizer_health().unwrap().overall, "ok");
    }
}
