//! A warm persistent Antigravity (`agy`) session as a summariser.
//!
//! Keeps a pool of `agy -p --input-format stream-json --output-format stream-json` processes
//! warm across turns, reusing `claude_stream_session::protocol`'s NDJSON framing (`input_line`,
//! `parse_line`, `random_uuid`) rather than duplicating the wire protocol. Slash commands are
//! disabled (`--disable-slash-commands`) and the model defaults to the cheapest Gemini tier
//! (`gemini-4-hydrogen-low`), with per-kind overrides via `[summaries.llm.models]`. Sessions
//! recycle after `recycle_turns` or `recycle_tokens` and respawn on death.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;

use async_trait::async_trait;
use claude_stream_session::protocol;
use tokio::sync::{Mutex, Semaphore};

use crate::config::{LlmConfig, SummaryKind};

use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "agy_session";

struct AgySession {
    program: String,
    model: String,
    effort: Option<String>,
    session_id: String,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    turns: u64,
    tokens: u64,
}

impl AgySession {
    fn spawn(program: String, model: String, effort: Option<String>) -> Result<Self, SummaryError> {
        let session_id = protocol::random_uuid()
            .map_err(|error| SummaryError::Transport(format!("agy session id: {error}")))?;
        let mut session = Self {
            program,
            model,
            effort,
            session_id,
            child: None,
            stdin: None,
            stdout: None,
            turns: 0,
            tokens: 0,
        };
        session.start()?;
        Ok(session)
    }

    fn start(&mut self) -> Result<(), SummaryError> {
        let mut argv = vec![
            "-p".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--disable-slash-commands".to_owned(),
            "--model".to_owned(),
            self.model.clone(),
        ];
        if let Some(effort) = &self.effort {
            argv.push("--effort".to_owned());
            argv.push(effort.clone());
        }
        let mut child = Command::new(&self.program)
            .args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                SummaryError::NotConfigured(Box::leak(
                    format!("summaries.llm.agy_program ({error})").into_boxed_str(),
                ))
            })?;
        self.stdin = child.stdin.take();
        self.stdout = child.stdout.take().map(BufReader::new);
        self.child = Some(child);
        if self.stdin.is_none() || self.stdout.is_none() {
            return Err(SummaryError::Transport(
                "agy session closed stdio at startup".to_owned(),
            ));
        }
        Ok(())
    }

    fn alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn complete(&mut self, prompt: &str) -> Result<String, SummaryError> {
        if !self.alive() {
            self.stop();
            self.start()?;
        }
        let uuid = protocol::random_uuid()
            .map_err(|error| SummaryError::Transport(format!("agy turn id: {error}")))?;
        let line = protocol::input_line(&uuid, prompt, &self.session_id);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| SummaryError::Transport("agy session stdin closed".to_owned()))?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|error| SummaryError::Transport(format!("agy session write: {error}")))?;
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| SummaryError::Transport("agy session stdout closed".to_owned()))?;
        let mut text = String::new();
        let mut raw = String::new();
        loop {
            raw.clear();
            let read = stdout
                .read_line(&mut raw)
                .map_err(|error| SummaryError::Transport(format!("agy session read: {error}")))?;
            if read == 0 {
                return Err(SummaryError::Transport(
                    "agy session ended mid-turn".to_owned(),
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                continue;
            };
            match value.get("type").and_then(serde_json::Value::as_str) {
                Some("assistant") => {
                    if let Some(blocks) = value
                        .pointer("/message/content")
                        .and_then(serde_json::Value::as_array)
                    {
                        for block in blocks {
                            if block.get("type").and_then(serde_json::Value::as_str) == Some("text")
                            {
                                if let Some(chunk) =
                                    block.get("text").and_then(serde_json::Value::as_str)
                                {
                                    text.push_str(chunk);
                                }
                            }
                        }
                    }
                }
                Some("result") => {
                    let is_error = value
                        .get("is_error")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                        || value.get("subtype").and_then(serde_json::Value::as_str)
                            == Some("error");
                    if is_error {
                        let reason = value
                            .get("result")
                            .or_else(|| value.get("error"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("agy session returned an error")
                            .to_owned();
                        return Err(SummaryError::Refused(reason));
                    }
                    if text.is_empty() {
                        if let Some(result_text) = value
                            .get("result")
                            .or_else(|| value.get("response"))
                            .and_then(serde_json::Value::as_str)
                        {
                            text.push_str(result_text);
                        }
                    }
                    self.turns = self.turns.saturating_add(1);
                    if let Some(tokens) = usage_tokens(&value) {
                        self.tokens = self.tokens.saturating_add(tokens);
                    }
                    if text.trim().is_empty() {
                        return Err(SummaryError::Shape(
                            "agy session answered with no text".to_owned(),
                        ));
                    }
                    return Ok(text);
                }
                Some("error") => {
                    let reason = value
                        .get("message")
                        .or_else(|| value.get("error"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("agy session returned an error")
                        .to_owned();
                    return Err(SummaryError::Refused(reason));
                }
                _ => {}
            }
        }
    }

    fn stop(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for AgySession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn usage_tokens(value: &serde_json::Value) -> Option<u64> {
    let usage = value.get("usage")?;
    if let Some(total) = usage
        .get("total_tokens")
        .and_then(serde_json::Value::as_u64)
    {
        return Some(total);
    }
    let input = usage
        .get("input_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let sum = input.saturating_add(output);
    (sum > 0).then_some(sum)
}

struct Pool {
    config: LlmConfig,
    slots: Semaphore,
    idle: Mutex<HashMap<String, Vec<AgySession>>>,
}

impl Pool {
    async fn complete(&self, model: &str, prompt: &str) -> Result<String, SummaryError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| SummaryError::Transport("agy session pool closed".to_owned()))?;
        let pooled = {
            let mut idle = self.idle.lock().await;
            idle.get_mut(model).and_then(Vec::pop)
        };
        let program = self.config.agy_program.clone();
        let model_owned = model.to_owned();
        let effort = self.config.effort.clone();
        let prompt = prompt.to_owned();
        let (session, result) = tokio::task::spawn_blocking(move || {
            let mut session = match pooled {
                Some(session) => session,
                None => match AgySession::spawn(program, model_owned, effort) {
                    Ok(session) => session,
                    Err(error) => return (None, Err(error)),
                },
            };
            let result = session.complete(&prompt);
            (Some(session), result)
        })
        .await
        .map_err(|error| SummaryError::Transport(format!("agy session task failed: {error}")))?;
        let text = result?;
        if let Some(session) = session {
            let recycle = session.turns >= self.config.recycle_turns
                || session.tokens >= self.config.recycle_tokens;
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

/// The `agy_session` summariser: a warm pool of `agy` stream-json sessions behind [`Summarizer`].
pub struct AgySessionSummarizer {
    config: LlmConfig,
    pool: Arc<Pool>,
    policy: String,
    health: Arc<super::health::SummarizerHealth>,
}

impl AgySessionSummarizer {
    /// Build the summariser; processes start lazily on first use per model.
    #[must_use]
    pub fn new(config: LlmConfig) -> Self {
        let policy = format!(
            "{PROMPT}\nbackend={BACKEND}\nmodel={}\neffort={}",
            config.model,
            config.effort.as_deref().unwrap_or("")
        );
        let pool = Arc::new(Pool {
            slots: Semaphore::new(config.pool_size as usize),
            idle: Mutex::new(HashMap::new()),
            config: config.clone(),
        });
        let health = Arc::new(super::health::SummarizerHealth::new(
            std::time::Duration::from_secs(config.fallback_cooldown_seconds),
        ));
        Self {
            config,
            pool,
            policy,
            health,
        }
    }

    async fn complete(&self, kind: SummaryKind, prompt: &str) -> Result<String, SummaryError> {
        let chain = self.config.chain_for(kind);
        let order = self.health.order(kind, &chain, std::time::Instant::now());
        let mut last: Option<SummaryError> = None;
        for (index, model) in order.iter().enumerate() {
            match self.pool.complete(model, prompt).await {
                Ok(text) => {
                    self.health
                        .record_success(kind, model, std::time::Instant::now());
                    return Ok(text);
                }
                Err(error) => {
                    self.health.cool(kind, model, std::time::Instant::now());
                    if let Some(next) = order.get(index + 1) {
                        self.health.note_switch(kind, model, next, &error);
                    }
                    last = Some(error);
                }
            }
        }
        let error = last.unwrap_or(SummaryError::NotConfigured("summaries.llm.models"));
        self.health
            .record_all_failed(kind, &error, std::time::Instant::now());
        Err(error)
    }
}

#[async_trait]
impl Summarizer for AgySessionSummarizer {
    fn summarizer_health(&self) -> Option<super::health::SummarizerHealthReport> {
        Some(self.health.report(std::time::Instant::now()))
    }

    fn attach_health_listener(&self, listener: super::health::HealthListener) {
        self.health.set_listener(listener);
    }

    fn describe(&self) -> &'static str {
        "Antigravity session"
    }

    fn backend(&self) -> &'static str {
        BACKEND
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
        let reply = self.complete(SummaryKind::ThreadName, &prompt).await?;
        parse_thread_answer(&reply, request.sentence_chars)
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        let combined = format!("{system}\n\n{prompt}");
        self.complete(SummaryKind::SideAgent, &combined).await
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let text = self
            .complete(SummaryKind::Message, request.prompt())
            .await?;
        let (text, cut_at) = super::agent::plain_uncut(&text, request.target_chars);
        Ok(Summary { text, cut_at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(program: String) -> LlmConfig {
        LlmConfig {
            backend: crate::config::LlmBackend::AgySession,
            agy_program: program,
            model: crate::config::DEFAULT_AGY_SESSION_MODEL.to_owned(),
            ..super::super::tests::llm()
        }
    }

    fn sample_message() -> crate::model::Message {
        crate::model::Message {
            edited_timestamp: None,
            thread: None,
            id: crate::model::MessageId("1".to_owned()),
            channel_id: crate::model::ChannelId("100".to_owned()),
            author: "a".to_owned(),
            author_id: crate::model::UserId("2".to_owned()),
            author_is_bot: false,
            content: "a long message that needs a summary".to_owned(),
            spoken_content: String::new(),
            content_html: String::new(),
            noise: false,
            labels: Vec::new(),
            plain_labels: Vec::new(),
            manual_labels: Vec::new(),
            timestamp: "2026-01-01T00:00:00Z".to_owned(),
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
    async fn missing_program_names_the_setting() {
        let summarizer = AgySessionSummarizer::new(config("/nonexistent/agy".to_owned()));
        let error = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .unwrap_err();
        assert!(matches!(error, SummaryError::NotConfigured(_)), "{error}");
    }

    #[tokio::test]
    async fn warm_session_serves_multiple_turns_and_surfaces_quota_errors() {
        let dir = std::env::temp_dir().join(format!("vibe-talk-fake-agy-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake-agy.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             count=0\n\
             while IFS= read -r _line; do\n\
               count=$((count + 1))\n\
               if [ \"$count\" -eq 1 ]; then\n\
                 printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Warm agy summary.\"}]}}\\n'\n\
                 printf '{\"type\":\"result\",\"is_error\":false,\"usage\":{\"total_tokens\":42}}\\n'\n\
               else\n\
                 printf '{\"type\":\"result\",\"is_error\":true,\"result\":\"429 out of tokens: weekly limit reached\"}\\n'\n\
               fi\n\
             done\n",
        )
        .expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let summarizer = AgySessionSummarizer::new(config(script.to_string_lossy().into_owned()));
        let first = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .expect("first turn succeeds");
        assert_eq!(first.text, "Warm agy summary.");
        let second = summarizer
            .complete_prompt("sys", "prompt")
            .await
            .unwrap_err();
        assert!(matches!(second, SummaryError::Refused(_)), "{second}");
        assert!(second.to_string().contains("out of tokens"));
    }
}
