//! A warm persistent Codex (`codex app-server`) session as a summariser.
//!
//! Uses [`super::session_pool::SessionPoolSummarizer`] and reuses
//! [`agent_usage::codex::app_server_initialize_messages`] and
//! [`agent_usage::codex::stop_process_group`] rather than duplicating the handshake or teardown.
//!
//! Disables shell, exec, multi-agent, sleep, MCP, and web-search tools via CLI flags and starts
//! threads with `sandbox: "read-only"`, `approvalPolicy: "never"`, `ephemeral: true`, in an empty
//! non-writable working directory.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::config::LlmConfig;

use super::session_pool::{empty_sandbox_dir, SessionFactory, SessionPoolSummarizer, WarmSession};
use super::SummaryError;

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "codex_session";

/// Maximum bytes of `codex app-server` stderr retained for diagnostics on failure.
const MAX_STDERR_BYTES: usize = 4096;

/// One warm `codex app-server` process.
pub struct CodexSession {
    program: String,
    model: String,
    effort: Option<String>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout_rx: Option<Receiver<String>>,
    stderr_buf: Arc<Mutex<String>>,
    next_id: i64,
    thread_id: Option<String>,
    turns: u64,
    tokens: u64,
}

impl CodexSession {
    fn spawn(
        program: String,
        model: String,
        effort: Option<String>,
        timeout: Duration,
    ) -> Result<Self, SummaryError> {
        let mut session = Self {
            program,
            model,
            effort,
            child: None,
            stdin: None,
            stdout_rx: None,
            stderr_buf: Arc::new(Mutex::new(String::new())),
            next_id: 1,
            thread_id: None,
            turns: 0,
            tokens: 0,
        };
        session.start(timeout)?;
        Ok(session)
    }

    fn stderr_snippet(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|buf| buf.trim().to_owned())
            .unwrap_or_default()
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

    fn read_json(&mut self, deadline: Instant, timeout: Duration) -> Result<Value, SummaryError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.stop();
                return Err(SummaryError::Transport(format!(
                    "codex app-server timed out after {}s",
                    timeout.as_secs()
                )));
            }
            let raw = {
                let rx = self.stdout_rx.as_ref().ok_or_else(|| {
                    SummaryError::Transport("codex app-server stdout closed".to_owned())
                })?;
                match rx.recv_timeout(remaining) {
                    Ok(line) => line,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.stop();
                        return Err(SummaryError::Transport(format!(
                            "codex app-server timed out after {}s",
                            timeout.as_secs()
                        )));
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        let stderr = self.stderr_snippet();
                        if !stderr.is_empty() {
                            tracing::warn!(
                                stderr = %stderr,
                                "codex app-server exited mid-turn"
                            );
                        }
                        return Err(SummaryError::Transport(
                            "codex app-server ended mid-turn".to_owned(),
                        ));
                    }
                }
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                return Ok(value);
            }
        }
    }

    fn wait_for_reply(
        &mut self,
        target_id: i64,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<Value, SummaryError> {
        loop {
            let msg = self.read_json(deadline, timeout)?;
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

    fn start(&mut self, timeout: Duration) -> Result<(), SummaryError> {
        let deadline = Instant::now() + timeout;
        let mut child = Command::new(&self.program)
            .args([
                "app-server",
                "--disable",
                "shell_tool",
                "--disable",
                "unified_exec",
                "--disable",
                "multi_agent",
                "--disable",
                "sleep_tool",
                "--disable",
                "defer_goal_tools",
                "--disable",
                "tool_suggest",
                "--disable",
                "mcp_connection_sharing",
                "--disable",
                "view_image",
                "--disable",
                "apps",
                "--disable",
                "plugins",
                "-c",
                "mcp_servers={}",
                "-c",
                "web_search=\"disabled\"",
            ])
            .current_dir(empty_sandbox_dir())
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                SummaryError::NotConfigured(Box::leak(
                    format!("summaries.llm.codex_program ({error})").into_boxed_str(),
                ))
            })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        self.child = Some(child);
        self.thread_id = None;
        if let Ok(mut buf) = self.stderr_buf.lock() {
            buf.clear();
        }
        if let Some(mut stderr) = stderr {
            let sink = Arc::clone(&self.stderr_buf);
            std::thread::spawn(move || {
                let mut text = String::new();
                {
                    let mut limited = stderr.by_ref().take(MAX_STDERR_BYTES as u64);
                    let _ = limited.read_to_string(&mut text);
                }
                if let Ok(mut buf) = sink.lock() {
                    *buf = text;
                }
                // Keep draining stderr until EOF so the pipe's read end stays open and
                // codex app-server never gets SIGPIPE/EPIPE after emitting >4 KiB of logs.
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            });
        }
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            self.stop();
            return Err(SummaryError::Transport(
                "codex app-server closed stdio at startup".to_owned(),
            ));
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line.clone()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        self.stdin = Some(stdin);
        self.stdout_rx = Some(rx);

        // Reuse `agent_usage::codex::app_server_initialize_messages`.
        let init_id = self.alloc_id();
        let init_msgs = agent_usage::codex::app_server_initialize_messages(
            "vibe-talk",
            env!("CARGO_PKG_VERSION"),
            init_id,
        );
        self.send_json(&init_msgs[0])?;
        let _ = self.wait_for_reply(init_id, deadline, timeout)?;
        self.send_json(&init_msgs[1])?;

        let thread_start_id = self.alloc_id();
        let params = json!({
            "model": self.model,
            "sandbox": "read-only",
            "approvalPolicy": "never",
            "ephemeral": true,
        });
        self.send_json(&json!({
            "method": "thread/start",
            "id": thread_start_id,
            "params": params,
        }))?;
        let result = self.wait_for_reply(thread_start_id, deadline, timeout)?;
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

    fn stop(&mut self) {
        self.stdin.take();
        self.stdout_rx.take();
        self.thread_id = None;
        if let Some(mut child) = self.child.take() {
            agent_usage::codex::stop_process_group(&mut child);
        }
    }
}

impl WarmSession for CodexSession {
    fn complete(&mut self, prompt: &str, timeout: Duration) -> Result<String, SummaryError> {
        let deadline = Instant::now() + timeout;
        if !self.alive() || self.thread_id.is_none() {
            self.stop();
            self.start(timeout)?;
        }
        let thread_id = self
            .thread_id
            .clone()
            .ok_or_else(|| SummaryError::Transport("codex thread not initialized".to_owned()))?;
        let turn_id = self.alloc_id();
        let mut turn_params = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": prompt }],
        });
        if let Some(effort) = &self.effort {
            turn_params["effort"] = Value::String(effort.clone());
        }
        self.send_json(&json!({
            "method": "turn/start",
            "id": turn_id,
            "params": turn_params,
        }))?;
        let mut text = String::new();
        let mut deltas = String::new();
        loop {
            let msg = self.read_json(deadline, timeout)?;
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
                "thread/tokenUsage/updated" => {
                    if let Some(total) = params
                        .pointer("/tokenUsage/total/totalTokens")
                        .and_then(Value::as_u64)
                    {
                        self.tokens = total;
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
                    let will_retry = params
                        .get("willRetry")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let reason = params
                        .pointer("/error/message")
                        .or_else(|| params.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("codex session returned an error")
                        .to_owned();
                    if will_retry {
                        tracing::debug!(
                            reason = %reason,
                            "codex app-server reported retryable error; waiting for retry"
                        );
                        continue;
                    }
                    return Err(SummaryError::Refused(reason));
                }
                _ => {}
            }
        }
    }

    fn turns(&self) -> u64 {
        self.turns
    }

    fn tokens(&self) -> u64 {
        self.tokens
    }
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Factory spawning warm `codex app-server` sessions.
pub struct CodexFactory {
    program: String,
    effort: Option<String>,
}

impl SessionFactory for CodexFactory {
    type Session = CodexSession;

    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn describe(&self) -> &'static str {
        "Codex session"
    }

    fn spawn(&self, model: &str, timeout: Duration) -> Result<Self::Session, SummaryError> {
        CodexSession::spawn(
            self.program.clone(),
            model.to_owned(),
            self.effort.clone(),
            timeout,
        )
    }
}

/// The `codex_session` summariser: a warm pool of `codex app-server` sessions behind [`super::Summarizer`].
pub type CodexSessionSummarizer = SessionPoolSummarizer<CodexFactory>;

/// Build a [`CodexSessionSummarizer`] from `[summaries.llm]`.
#[must_use]
pub fn new(config: LlmConfig) -> CodexSessionSummarizer {
    let factory = CodexFactory {
        program: config.codex_program.clone(),
        effort: config.effort.clone(),
    };
    SessionPoolSummarizer::new(config, factory)
}

#[cfg(test)]
mod tests {
    use super::super::{Summarizer, SummaryRequest};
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
            system: None,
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
            bridge_warning: false,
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
        let summarizer = new(config("/nonexistent/codex".to_owned()));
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
                     printf '{\"method\":\"error\",\"params\":{\"willRetry\":true,\"error\":{\"message\":\"transient blip\"}}}\\n'\n\
                     printf '{\"method\":\"item/completed\",\"params\":{\"item\":{\"type\":\"agentMessage\",\"text\":\"Warm codex summary.\"}}}\\n'\n\
                     printf '{\"method\":\"thread/tokenUsage/updated\",\"params\":{\"threadId\":\"thr-1\",\"turnId\":\"1\",\"tokenUsage\":{\"total\":{\"totalTokens\":55},\"last\":{\"totalTokens\":55}}}}\\n'\n\
                     printf '{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"status\":\"completed\"}}}\\n'\n\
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
        let summarizer = new(config(script.to_string_lossy().into_owned()));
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

    #[tokio::test]
    async fn stderr_over_4kib_does_not_close_pipe_or_kill_warm_session() {
        let dir = std::env::temp_dir().join(format!(
            "vibe-talk-fake-codex-stderr-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake-codex-stderr.sh");
        // Emit >8 KiB to stderr on turn 1; if the parent closed stderr after 4 KiB,
        // the second write would fail with SIGPIPE/broken pipe and kill the session.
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
                   printf '{\"id\":2,\"result\":{\"thread\":{\"id\":\"thr-stderr\"}}}\\n'\n\
                   ;;\n\
                 *'\"method\":\"turn/start\"'*)\n\
                   turns=$((turns + 1))\n\
                   i=0\n\
                   while [ \"$i\" -lt 200 ]; do\n\
                     printf '0123456789abcdef0123456789abcdef0123456789abcdef\\n' >&2 || exit 1\n\
                     i=$((i + 1))\n\
                   done\n\
                   printf '{\"method\":\"item/completed\",\"params\":{\"item\":{\"type\":\"agentMessage\",\"text\":\"Turn %s ok.\"}}}\\n' \"$turns\"\n\
                   printf '{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"status\":\"completed\"}}}\\n'\n\
                   ;;\n\
               esac\n\
             done\n",
        )
        .expect("write fake codex stderr script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let summarizer = new(config(script.to_string_lossy().into_owned()));
        let first = summarizer
            .complete_prompt("sys", "turn 1")
            .await
            .expect("turn 1 survives >8 KiB stderr");
        assert_eq!(first, "Turn 1 ok.");
        let second = summarizer
            .complete_prompt("sys", "turn 2")
            .await
            .expect("turn 2 reuses warm session after >8 KiB stderr");
        assert_eq!(second, "Turn 2 ok.");
    }
}
