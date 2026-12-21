//! A warm persistent Codex (`codex app-server`) session as a summariser.
//!
//! Keeps a pool of `codex app-server` JSON-RPC stdio processes warm across turns, following the
//! same `initialize` / `initialized` handshake that `agent_usage::codex::probe_app_server` uses,
//! then running `thread/start` (ephemeral, read-only sandbox, approvals never) and `turn/start`
//! per request. Defaults to Codex's cheapest model (`gpt-5.4-mini`) with per-kind overrides via
//! `[summaries.llm.models]`. Sessions recycle after `recycle_turns` or `recycle_tokens` and
//! respawn on death.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{Mutex, Semaphore};

use crate::config::{LlmConfig, SummaryKind};

use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "codex_session";

struct CodexSession {
    program: String,
    model: String,
    effort: Option<String>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: i64,
    thread_id: Option<String>,
    turns: u64,
    tokens: u64,
}

impl CodexSession {
    fn spawn(program: String, model: String, effort: Option<String>) -> Result<Self, SummaryError> {
        let mut session = Self {
            program,
            model,
            effort,
            child: None,
            stdin: None,
            stdout: None,
            next_id: 1,
            thread_id: None,
            turns: 0,
            tokens: 0,
        };
        session.start()?;
        Ok(session)
    }

    fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn send_json(&mut self, value: &Value) -> Result<(), SummaryError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| SummaryError::Transport("codex app-server stdin closed".to_owned()))?;
        writeln!(stdin, "{value}")
            .and_then(|()| stdin.flush())
            .map_err(|error| {
                SummaryError::Transport(format!("codex app-server write failed: {error}"))
            })
    }

    fn read_json(&mut self) -> Result<Value, SummaryError> {
        let stdout = self
            .stdout
            .as_mut()
            .ok_or_else(|| SummaryError::Transport("codex app-server stdout closed".to_owned()))?;
        let mut raw = String::new();
        loop {
            raw.clear();
            let read = stdout.read_line(&mut raw).map_err(|error| {
                SummaryError::Transport(format!("codex app-server read failed: {error}"))
            })?;
            if read == 0 {
                return Err(SummaryError::Transport(
                    "codex app-server ended mid-turn".to_owned(),
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                return Ok(value);
            }
        }
    }

    fn wait_for_reply(&mut self, target_id: i64) -> Result<Value, SummaryError> {
        loop {
            let msg = self.read_json()?;
            if msg.get("id").and_then(Value::as_i64) != Some(target_id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("codex app-server refused the request")
                    .to_owned();
                return Err(SummaryError::Refused(message));
            }
            return msg.get("result").cloned().ok_or_else(|| {
                SummaryError::Shape("codex app-server reply had no result".to_owned())
            });
        }
    }

    fn start(&mut self) -> Result<(), SummaryError> {
        let mut child = Command::new(&self.program)
            .args(["app-server"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                SummaryError::NotConfigured(Box::leak(
                    format!("summaries.llm.codex_program ({error})").into_boxed_str(),
                ))
            })?;
        self.stdin = child.stdin.take();
        self.stdout = child.stdout.take().map(BufReader::new);
        self.child = Some(child);
        self.thread_id = None;
        if self.stdin.is_none() || self.stdout.is_none() {
            return Err(SummaryError::Transport(
                "codex app-server closed stdio at startup".to_owned(),
            ));
        }
        // Same JSON-RPC handshake as `agent_usage::codex::probe_app_server`.
        let init_id = self.alloc_id();
        self.send_json(&json!({
            "method": "initialize",
            "id": init_id,
            "params": {
                "clientInfo": {
                    "name": "vibe-talk",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        }))?;
        let _ = self.wait_for_reply(init_id)?;
        self.send_json(&json!({"method": "initialized"}))?;

        let thread_start_id = self.alloc_id();
        let mut params = json!({
            "model": self.model,
            "sandbox": "read-only",
            "approvalPolicy": "never",
            "ephemeral": true,
        });
        if let Some(effort) = &self.effort {
            params["reasoningEffort"] = Value::String(effort.clone());
        }
        self.send_json(&json!({
            "method": "thread/start",
            "id": thread_start_id,
            "params": params,
        }))?;
        let result = self.wait_for_reply(thread_start_id)?;
        let thread_id = result
            .pointer("/thread/id")
            .or_else(|| result.get("threadId"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                SummaryError::Shape(
                    "codex app-server thread/start returned no thread id".to_owned(),
                )
            })?
            .to_owned();
        self.thread_id = Some(thread_id);
        Ok(())
    }

    fn alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn complete(&mut self, prompt: &str) -> Result<String, SummaryError> {
        if !self.alive() || self.thread_id.is_none() {
            self.stop();
            self.start()?;
        }
        let thread_id = self
            .thread_id
            .clone()
            .ok_or_else(|| SummaryError::Transport("codex thread not initialized".to_owned()))?;
        let turn_id = self.alloc_id();
        self.send_json(&json!({
            "method": "turn/start",
            "id": turn_id,
            "params": {
                "threadId": thread_id,
                "input": [{ "type": "text", "text": prompt }],
            }
        }))?;
        let mut text = String::new();
        let mut deltas = String::new();
        loop {
            let msg = self.read_json()?;
            if msg.get("id").and_then(Value::as_i64) == Some(turn_id) {
                if let Some(err) = msg.get("error") {
                    let message = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("codex app-server refused turn/start")
                        .to_owned();
                    return Err(SummaryError::Refused(message));
                }
                continue;
            }
            let Some(method) = msg.get("method").and_then(Value::as_str) else {
                continue;
            };
            let params = msg.get("params").unwrap_or(&Value::Null);
            match method {
                "item/agentMessage/delta" => {
                    if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                        deltas.push_str(delta);
                    }
                }
                "item/completed" => {
                    if let Some(item) = params.get("item") {
                        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                        if kind.eq_ignore_ascii_case("agentMessage")
                            || kind.eq_ignore_ascii_case("agent_message")
                        {
                            if let Some(content) = item.get("text").and_then(Value::as_str) {
                                text.push_str(content);
                            }
                        }
                    }
                }
                "turn/completed" => {
                    let status = params
                        .pointer("/turn/status")
                        .or_else(|| params.get("status"))
                        .and_then(Value::as_str)
                        .unwrap_or("completed");
                    if status == "failed" || status == "error" {
                        let reason = params
                            .pointer("/turn/error/message")
                            .or_else(|| params.pointer("/error/message"))
                            .or_else(|| params.get("error"))
                            .and_then(Value::as_str)
                            .unwrap_or("codex turn failed")
                            .to_owned();
                        return Err(SummaryError::Refused(reason));
                    }
                    if let Some(tokens) = params
                        .pointer("/turn/usage/totalTokens")
                        .or_else(|| params.pointer("/usage/total_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.tokens = self.tokens.saturating_add(tokens);
                    }
                    self.turns = self.turns.saturating_add(1);
                    let final_text = if !text.trim().is_empty() {
                        text
                    } else {
                        deltas
                    };
                    if final_text.trim().is_empty() {
                        return Err(SummaryError::Shape(
                            "codex session answered with no text".to_owned(),
                        ));
                    }
                    return Ok(final_text);
                }
                "error" => {
                    let reason = params
                        .get("message")
                        .or_else(|| params.pointer("/error/message"))
                        .and_then(Value::as_str)
                        .unwrap_or("codex session returned an error")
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
        self.thread_id = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Pool {
    config: LlmConfig,
    slots: Semaphore,
    idle: Mutex<HashMap<String, Vec<CodexSession>>>,
}

impl Pool {
    async fn complete(&self, model: &str, prompt: &str) -> Result<String, SummaryError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| SummaryError::Transport("codex session pool closed".to_owned()))?;
        let pooled = {
            let mut idle = self.idle.lock().await;
            idle.get_mut(model).and_then(Vec::pop)
        };
        let program = self.config.codex_program.clone();
        let model_owned = model.to_owned();
        let effort = self.config.effort.clone();
        let prompt = prompt.to_owned();
        let (session, result) = tokio::task::spawn_blocking(move || {
            let mut session = match pooled {
                Some(session) => session,
                None => match CodexSession::spawn(program, model_owned, effort) {
                    Ok(session) => session,
                    Err(error) => return (None, Err(error)),
                },
            };
            let result = session.complete(&prompt);
            (Some(session), result)
        })
        .await
        .map_err(|error| SummaryError::Transport(format!("codex session task failed: {error}")))?;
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

/// The `codex_session` summariser: a warm pool of `codex app-server` sessions behind [`Summarizer`].
pub struct CodexSessionSummarizer {
    config: LlmConfig,
    pool: Arc<Pool>,
    policy: String,
    health: Arc<super::health::SummarizerHealth>,
}

impl CodexSessionSummarizer {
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
impl Summarizer for CodexSessionSummarizer {
    fn summarizer_health(&self) -> Option<super::health::SummarizerHealthReport> {
        Some(self.health.report(std::time::Instant::now()))
    }

    fn attach_health_listener(&self, listener: super::health::HealthListener) {
        self.health.set_listener(listener);
    }

    fn describe(&self) -> &'static str {
        "Codex session"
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
            backend: crate::config::LlmBackend::CodexSession,
            codex_program: program,
            model: crate::config::DEFAULT_CODEX_SESSION_MODEL.to_owned(),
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
        let summarizer = CodexSessionSummarizer::new(config("/nonexistent/codex".to_owned()));
        let error = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .unwrap_err();
        assert!(matches!(error, SummaryError::NotConfigured(_)), "{error}");
    }

    #[tokio::test]
    async fn warm_app_server_serves_multiple_turns_and_surfaces_quota_errors() {
        let dir = std::env::temp_dir().join(format!("vibe-talk-fake-codex-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake-codex.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             turns=0\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"method\":\"initialize\"'*)\n\
                   printf '{\"id\":1,\"result\":{\"ok\":true}}\\n'\n\
                   ;;\n\
                 *'\"method\":\"thread/start\"'*)\n\
                   printf '{\"id\":2,\"result\":{\"thread\":{\"id\":\"thr-1\"}}}\\n'\n\
                   ;;\n\
                 *'\"method\":\"turn/start\"'*)\n\
                   turns=$((turns + 1))\n\
                   if [ \"$turns\" -eq 1 ]; then\n\
                     printf '{\"method\":\"item/completed\",\"params\":{\"item\":{\"type\":\"agentMessage\",\"text\":\"Warm codex summary.\"}}}\\n'\n\
                     printf '{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"status\":\"completed\",\"usage\":{\"totalTokens\":55}}}}\\n'\n\
                   else\n\
                     printf '{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"status\":\"failed\",\"error\":{\"message\":\"rate limit exceeded: out of tokens\"}}}}\\n'\n\
                   fi\n\
                   ;;\n\
               esac\n\
             done\n",
        )
        .expect("write fake codex");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let summarizer = CodexSessionSummarizer::new(config(script.to_string_lossy().into_owned()));
        let first = summarizer
            .summarize(&SummaryRequest::new(&sample_message(), &[], 160))
            .await
            .expect("first turn succeeds");
        assert_eq!(first.text, "Warm codex summary.");
        let second = summarizer
            .complete_prompt("sys", "prompt")
            .await
            .unwrap_err();
        assert!(matches!(second, SummaryError::Refused(_)), "{second}");
        assert!(second.to_string().contains("out of tokens"));
    }
}
