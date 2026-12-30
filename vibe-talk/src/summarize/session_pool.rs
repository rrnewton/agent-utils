//! Shared warm-session pool, rate limiter, timeout enforcement, and fallback-chain retry loop
//! for CLI harness summarizers (`claude_session`, `codex_session`).
//!
//! Keeps all three harness backends DRY: one [`RateLimiter`] (default 15 req/min, burst 3),
//! one FIFO [`Semaphore`] bounding concurrent sessions, one idle per-model pool with turn/token
//! recycling, one `timeout_secs` deadline enforced on every turn, and one [`SummarizerHealth`]
//! fallback-chain loop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::{Mutex, Semaphore};

use crate::config::{LlmConfig, SummaryKind};

use super::rate_limit::{Priority, RateLimiter};
use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};

/// One warm CLI session process driven turn by turn.
pub trait WarmSession: Send + 'static {
    /// Complete one turn, enforcing `timeout` and killing the child process if it expires.
    ///
    /// # Errors
    ///
    /// [`SummaryError`] on spawn failure, timeout, refusal, transport death, or unusable shape.
    fn complete(&mut self, prompt: &str, timeout: Duration) -> Result<String, SummaryError>;
    /// Completed turns on this process (for recycling).
    fn turns(&self) -> u64;
    /// Cumulative tokens reported by this process (for recycling).
    fn tokens(&self) -> u64;
}

/// Factory for spawning warm sessions of one harness backend.
pub trait SessionFactory: Send + Sync + 'static {
    /// Concrete session type.
    type Session: WarmSession;
    /// Backend slug for cache keys (e.g. `"claude_session"`).
    fn backend(&self) -> &'static str;
    /// Short human-readable label (e.g. `"Claude session"`).
    fn describe(&self) -> &'static str;
    /// Spawn a new warm session for `model`, honouring `timeout` for any startup handshake.
    ///
    /// # Errors
    ///
    /// [`SummaryError`] if the harness binary is missing or fails to initialize.
    fn spawn(&self, model: &str, timeout: Duration) -> Result<Self::Session, SummaryError>;
}

/// Create (or reuse) an empty, non-writable sandbox working directory for warm harness sessions
/// so a session's CWD never exposes host or container files.
pub fn empty_sandbox_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vibe-talk-sandbox-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500));
    }
    dir
}

struct Pool<F: SessionFactory> {
    factory: Arc<F>,
    config: LlmConfig,
    limiter: RateLimiter,
    slots: Semaphore,
    idle: Mutex<HashMap<String, Vec<F::Session>>>,
}

impl<F: SessionFactory> Pool<F> {
    async fn complete(
        &self,
        model: &str,
        prompt: &str,
        priority: Priority,
    ) -> Result<String, SummaryError> {
        let timeout = Duration::from_secs(self.config.timeout_secs.max(1));
        self.limiter
            .acquire(priority, timeout)
            .await
            .map_err(|wait| {
                SummaryError::Transport(format!(
                    "local pacing limit: {} would wait {}s (past {}s deadline)",
                    self.factory.backend(),
                    wait.as_secs().max(1),
                    timeout.as_secs()
                ))
            })?;
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| SummaryError::Transport("session pool closed".to_owned()))?;
        let pooled = {
            let mut idle = self.idle.lock().await;
            idle.get_mut(model).and_then(Vec::pop)
        };
        let factory = Arc::clone(&self.factory);
        let model_owned = model.to_owned();
        let prompt = prompt.to_owned();
        let (session, result) = tokio::task::spawn_blocking(move || {
            let mut session = match pooled {
                Some(session) => session,
                None => match factory.spawn(&model_owned, timeout) {
                    Ok(session) => session,
                    Err(error) => return (None, Err(error)),
                },
            };
            let result = session.complete(&prompt, timeout);
            (Some(session), result)
        })
        .await
        .map_err(|error| SummaryError::Transport(format!("session task failed: {error}")))?;
        let text = result?;
        if let Some(session) = session {
            let recycle = session.turns() >= self.config.recycle_turns
                || session.tokens() >= self.config.recycle_tokens;
            if !recycle {
                self.idle
                    .lock()
                    .await
                    .entry(model.to_owned())
                    .or_default()
                    .push(session);
            }
        }
        Ok(text)
    }
}

/// Generic [`Summarizer`] backed by a pooled, rate-limited, timeout-bounded [`SessionFactory`].
pub struct SessionPoolSummarizer<F: SessionFactory> {
    config: LlmConfig,
    pool: Arc<Pool<F>>,
    policy: String,
    health: Arc<super::health::SummarizerHealth>,
}

impl<F: SessionFactory> SessionPoolSummarizer<F> {
    /// Build a pooled summariser; processes start lazily on first use per model.
    #[must_use]
    pub fn new(config: LlmConfig, factory: F) -> Self {
        let policy = format!(
            "{PROMPT}\nbackend={}\nmodel={}\neffort={}",
            factory.backend(),
            config.model,
            config.effort.as_deref().unwrap_or("")
        );
        let pool = Arc::new(Pool {
            factory: Arc::new(factory),
            limiter: RateLimiter::new(config.requests_per_minute, config.burst),
            slots: Semaphore::new(config.pool_size as usize),
            idle: Mutex::new(HashMap::new()),
            config: config.clone(),
        });
        let health = Arc::new(super::health::SummarizerHealth::new(Duration::from_secs(
            config.fallback_cooldown_seconds,
        )));
        Self {
            config,
            pool,
            policy,
            health,
        }
    }

    async fn complete_with_winner(
        &self,
        kind: SummaryKind,
        prompt: &str,
        priority: Priority,
    ) -> Result<(String, String), SummaryError> {
        let chain = self.config.chain_for(kind);
        let order = self.health.order(kind, &chain, Instant::now());
        let mut last: Option<SummaryError> = None;
        for (index, model) in order.iter().enumerate() {
            match self.pool.complete(model, prompt, priority).await {
                Ok(text) => {
                    self.health.record_success(kind, model, Instant::now());
                    return Ok((model.clone(), text));
                }
                Err(error) => {
                    self.health.cool(kind, model, Instant::now());
                    if let Some(next) = order.get(index + 1) {
                        self.health.note_switch(kind, model, next, &error);
                    }
                    last = Some(error);
                }
            }
        }
        let error = last.unwrap_or(SummaryError::NotConfigured("summaries.llm.models"));
        self.health.record_all_failed(kind, &error, Instant::now());
        Err(error)
    }

    async fn complete(
        &self,
        kind: SummaryKind,
        prompt: &str,
        priority: Priority,
    ) -> Result<String, SummaryError> {
        self.complete_with_winner(kind, prompt, priority)
            .await
            .map(|(_, text)| text)
    }
}

#[async_trait]
impl<F: SessionFactory> Summarizer for SessionPoolSummarizer<F> {
    fn summarizer_health(&self) -> Option<super::health::SummarizerHealthReport> {
        Some(self.health.report(Instant::now()))
    }

    fn attach_health_listener(&self, listener: super::health::HealthListener) {
        self.health.set_listener(listener);
    }

    fn describe(&self) -> &'static str {
        self.pool.factory.describe()
    }

    fn backend(&self) -> &'static str {
        self.pool.factory.backend()
    }

    fn policy_input(&self) -> &str {
        &self.policy
    }

    fn names_threads(&self) -> bool {
        true
    }

    async fn name_thread(&self, request: &ThreadRequest<'_>) -> Result<ThreadNaming, SummaryError> {
        let prompt = format!(
            "{THREAD_RULE}\n{THREAD_STYLE}\nKeep the sentence under {} characters.\n\n{}",
            request.sentence_chars,
            request.prompt()
        );
        let reply = self
            .complete(SummaryKind::ThreadName, &prompt, Priority::Background)
            .await?;
        parse_thread_answer(&reply, request.sentence_chars)
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        let combined = format!("{system}\n\n{prompt}");
        self.complete(SummaryKind::SideAgent, &combined, Priority::Interactive)
            .await
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<super::PromptCompletion, SummaryError> {
        let combined = format!("{system}\n\n{prompt}");
        let (model, text) = self
            .complete_with_winner(SummaryKind::SideAgent, &combined, Priority::Interactive)
            .await?;
        Ok(super::PromptCompletion {
            text,
            backend: self.backend().to_owned(),
            dialect: None,
            model: Some(model),
        })
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let text = self
            .complete(
                SummaryKind::Message,
                request.prompt(),
                Priority::Interactive,
            )
            .await?;
        let (text, cut_at) = super::agent::plain_uncut(&text, request.target_chars);
        Ok(Summary { text, cut_at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct HangingSession;

    impl WarmSession for HangingSession {
        fn complete(&mut self, _prompt: &str, timeout: Duration) -> Result<String, SummaryError> {
            std::thread::sleep(timeout + Duration::from_millis(50));
            Err(SummaryError::Transport(format!(
                "timed out after {}s",
                timeout.as_secs()
            )))
        }
        fn turns(&self) -> u64 {
            0
        }
        fn tokens(&self) -> u64 {
            0
        }
    }

    struct FastSession {
        turns: u64,
    }

    impl WarmSession for FastSession {
        fn complete(&mut self, _prompt: &str, _timeout: Duration) -> Result<String, SummaryError> {
            self.turns += 1;
            Ok("Fast summary.".to_owned())
        }
        fn turns(&self) -> u64 {
            self.turns
        }
        fn tokens(&self) -> u64 {
            10
        }
    }

    struct TestFactory {
        hang: bool,
    }

    impl SessionFactory for TestFactory {
        type Session = Box<dyn WarmSession>;
        fn backend(&self) -> &'static str {
            "test_session"
        }
        fn describe(&self) -> &'static str {
            "test session"
        }
        fn spawn(&self, _model: &str, _timeout: Duration) -> Result<Self::Session, SummaryError> {
            if self.hang {
                Ok(Box::new(HangingSession))
            } else {
                Ok(Box::new(FastSession { turns: 0 }))
            }
        }
    }

    impl WarmSession for Box<dyn WarmSession> {
        fn complete(&mut self, prompt: &str, timeout: Duration) -> Result<String, SummaryError> {
            (**self).complete(prompt, timeout)
        }
        fn turns(&self) -> u64 {
            (**self).turns()
        }
        fn tokens(&self) -> u64 {
            (**self).tokens()
        }
    }

    #[tokio::test]
    async fn pool_enforces_timeout_and_rate_limiter() {
        let mut cfg = super::super::tests::llm();
        cfg.timeout_secs = 1;
        cfg.requests_per_minute = 1;
        cfg.burst = 1;
        let fast = SessionPoolSummarizer::new(cfg.clone(), TestFactory { hang: false });
        // First call consumes the single burst token immediately.
        assert_eq!(
            fast.complete_prompt("sys", "first").await.unwrap(),
            "Fast summary."
        );
        // Second call within 1s at 1 req/min would wait 60s > 1s deadline -> refused immediately!
        let err = fast.complete_prompt("sys", "second").await.unwrap_err();
        assert!(
            err.to_string().contains("local pacing limit"),
            "expected local pacing limit refusal, got: {err}"
        );

        let hanging = SessionPoolSummarizer::new(cfg, TestFactory { hang: true });
        let err = hanging.complete_prompt("sys", "hang").await.unwrap_err();
        assert!(
            err.to_string().contains("timed out"),
            "expected timeout error, got: {err}"
        );
    }
}
