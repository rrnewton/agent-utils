//! Summariser backed by the host-side local-socket helper (`vibe-talk-summarizerd`).
//!
//! Talks HTTP/1.1 over a `0600` Unix domain socket mounted into the container (e.g.
//! `/run/vibe-talk-summarizer/sock`). No provider binaries or credential directories are
//! mounted into the container; the host helper enforces pinned versions, tool-free flags,
//! empty working directories, length limits, rate limits, and zero message text in logs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent::{plain_uncut, PLAIN_TEXT_RULE};
use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{PromptCompletion, Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};
use crate::config::{LlmBackend, LlmConfig, SummaryKind};

/// Maximum response body accepted from the local helper (256 KiB).
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Serialize)]
struct CompleteRequest<'a> {
    provider: &'a str,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    system: &'a str,
    prompt: &'a str,
}

#[derive(Debug, Deserialize)]
struct CompleteResponse {
    text: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    error_class: Option<String>,
    retry_after_seconds: Option<u64>,
}

/// A summariser that delegates `codex_session` or `claude_session` completions to the
/// host-side `vibe-talk-summarizerd` Unix socket.
pub struct HostSocketSummarizer {
    config: LlmConfig,
    socket_path: PathBuf,
    provider_slug: &'static str,
}

impl HostSocketSummarizer {
    /// Construct a host-socket summariser from an [`LlmConfig`] whose `socket_path` is set.
    #[must_use]
    pub fn new(config: LlmConfig) -> Self {
        let socket_path = config
            .socket_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("/run/vibe-talk-summarizer/sock"));
        let provider_slug = match config.backend {
            LlmBackend::ClaudeSession => "claude",
            _ => "codex",
        };
        Self {
            config,
            socket_path,
            provider_slug,
        }
    }

    async fn complete_with_meta(
        &self,
        kind: SummaryKind,
        system: &str,
        prompt: &str,
    ) -> Result<PromptCompletion, SummaryError> {
        let model = self.config.model_for(kind);
        let req = CompleteRequest {
            provider: self.provider_slug,
            model,
            effort: self.config.effort.as_deref(),
            system,
            prompt,
        };
        let body = serde_json::to_vec(&req)
            .map_err(|_| SummaryError::Shape("could not serialize helper request".to_owned()))?;
        let timeout = Duration::from_secs(self.config.timeout_secs.max(10));
        let (status, resp_bytes) = unix_http_request(
            &self.socket_path,
            "POST",
            "/v1/complete",
            Some(&body),
            timeout,
        )
        .await?;
        let parsed: CompleteResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|_| SummaryError::Shape("helper returned invalid JSON".to_owned()))?;
        if status == 200 {
            let text = parsed.text.unwrap_or_default();
            if text.trim().is_empty() {
                return Err(SummaryError::Shape(
                    "host summarizer helper returned empty text".to_owned(),
                ));
            }
            return Ok(PromptCompletion {
                text,
                backend: parsed
                    .provider
                    .unwrap_or_else(|| self.config.backend.as_str().to_owned()),
                model: Some(parsed.model.unwrap_or_else(|| model.to_owned())),
            });
        }
        let class = parsed.error_class.as_deref().unwrap_or("unknown");
        match status {
            401 => Err(SummaryError::NotConfigured(
                "host summarizer provider sign-in",
            )),
            429 => {
                let retry = parsed
                    .retry_after_seconds
                    .map(|s| format!(" (retry after {s}s)"))
                    .unwrap_or_default();
                Err(SummaryError::Refused(format!(
                    "{}: {class}{retry}",
                    self.config.backend.as_str()
                )))
            }
            _ => Err(SummaryError::Transport(format!(
                "{}: helper returned HTTP {status} ({class})",
                self.config.backend.as_str()
            ))),
        }
    }
}

/// Probe `GET /healthz` on the host summarizer Unix socket, returning the parsed JSON payload
/// when reachable. Never logs or returns secrets.
pub async fn probe_health(socket_path: &Path) -> Option<Value> {
    let (status, body) =
        unix_http_request(socket_path, "GET", "/healthz", None, Duration::from_secs(2))
            .await
            .ok()?;
    if status != 200 {
        return None;
    }
    serde_json::from_slice(&body).ok()
}

#[cfg(unix)]
async fn unix_http_request(
    socket_path: &Path,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), SummaryError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;

    tokio::time::timeout(timeout, async {
        let mut stream = UnixStream::connect(socket_path).await.map_err(|_| {
            SummaryError::Transport("could not connect to host summarizer socket".to_owned())
        })?;
        let payload = body.unwrap_or(&[]);
        let mut req =
            format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        if body.is_some() {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                payload.len()
            ));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).await.map_err(|_| {
            SummaryError::Transport("failed writing request to host summarizer socket".to_owned())
        })?;
        if !payload.is_empty() {
            stream.write_all(payload).await.map_err(|_| {
                SummaryError::Transport("failed writing body to host summarizer socket".to_owned())
            })?;
        }
        stream.flush().await.map_err(|_| {
            SummaryError::Transport("failed flushing host summarizer socket".to_owned())
        })?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.map_err(|_| {
                SummaryError::Transport(
                    "failed reading response from host summarizer socket".to_owned(),
                )
            })?;
            if n == 0 {
                break;
            }
            if raw.len() + n > MAX_RESPONSE_BYTES + 16 * 1024 {
                return Err(SummaryError::Shape(
                    "host summarizer helper response exceeded size limit".to_owned(),
                ));
            }
            raw.extend_from_slice(&buf[..n]);
        }
        parse_http_response(&raw)
    })
    .await
    .map_err(|_| SummaryError::Transport("host summarizer helper timed out".to_owned()))?
}

#[cfg(not(unix))]
async fn unix_http_request(
    _socket_path: &Path,
    _method: &str,
    _path: &str,
    _body: Option<&[u8]>,
    _timeout: Duration,
) -> Result<(u16, Vec<u8>), SummaryError> {
    Err(SummaryError::NotConfigured(
        "host socket summarizer requires Unix".to_owned(),
    ))
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), SummaryError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| SummaryError::Shape("malformed HTTP response from helper".to_owned()))?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| SummaryError::Shape("non-UTF-8 HTTP headers from helper".to_owned()))?;
    let status_line = head
        .lines()
        .next()
        .ok_or_else(|| SummaryError::Shape("empty HTTP response from helper".to_owned()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| SummaryError::Shape("invalid HTTP status from helper".to_owned()))?;
    Ok((status, raw[header_end + 4..].to_vec()))
}

#[async_trait]
impl Summarizer for HostSocketSummarizer {
    fn backend(&self) -> &'static str {
        self.config.backend.as_str()
    }

    fn describe(&self) -> &'static str {
        match self.config.backend {
            LlmBackend::ClaudeSession => "host-socket claude_session",
            _ => "host-socket codex_session",
        }
    }

    fn names_threads(&self) -> bool {
        true
    }

    async fn name_thread(&self, request: &ThreadRequest<'_>) -> Result<ThreadNaming, SummaryError> {
        let system = format!(
            "{THREAD_RULE}\n{THREAD_STYLE}\nKeep the sentence under {} characters.",
            request.sentence_chars
        );
        let completion = self
            .complete_with_meta(SummaryKind::ThreadName, &system, request.prompt())
            .await?;
        parse_thread_answer(&completion.text, request.sentence_chars)
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        Ok(self
            .complete_with_meta(SummaryKind::SideAgent, system, prompt)
            .await?
            .text)
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<PromptCompletion, SummaryError> {
        self.complete_with_meta(SummaryKind::SideAgent, system, prompt)
            .await
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let system = format!("{PROMPT}\n{PLAIN_TEXT_RULE}");
        let completion = self
            .complete_with_meta(SummaryKind::Message, &system, request.prompt())
            .await?;
        let (summary, cut_at) = plain_uncut(&completion.text, request.target_chars);
        if summary.trim().is_empty() || summary == crate::summary::NO_TEXT {
            return Err(SummaryError::Shape(
                "host summarizer helper returned no text".to_owned(),
            ));
        }
        Ok(Summary {
            text: summary,
            cut_at,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    use super::*;
    use crate::config::{KindModels, LlmDialect, ReasoningEffort};

    fn test_config(socket_path: PathBuf) -> LlmConfig {
        LlmConfig {
            backend: LlmBackend::CodexSession,
            dialect: LlmDialect::Anthropic,
            base_url: String::new(),
            model: "gpt-6-luna".to_owned(),
            models: KindModels::default(),
            reasoning_effort: ReasoningEffort::DEFAULT,
            project: None,
            region: None,
            api_key_file: None,
            bearer_token_file: None,
            bearer_token_command: None,
            client_identity_file: None,
            ca_bundle_file: None,
            extra_headers: BTreeMap::new(),
            claude_program: "claude".to_owned(),
            codex_program: "codex".to_owned(),
            muse_program: "muse".to_owned(),
            socket_path: Some(socket_path),
            backends: Vec::new(),
            pool_size: 1,
            recycle_turns: 100,
            recycle_tokens: 100_000,
            effort: Some("low".to_owned()),
            max_tokens: 256,
            timeout_secs: 15,
            requests_per_minute: 15,
            burst: 3,
            fallback_cooldown_seconds: 300,
        }
    }

    fn temp_sock_path() -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("vt-host-sock-{}-{n}.sock", std::process::id()))
    }

    #[tokio::test]
    async fn host_socket_summarizer_completes_and_probes_health() {
        let sock = temp_sock_path();
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind unix socket");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.expect("read");
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.starts_with("GET /healthz") {
                    r#"{"ok":true,"providers":{"codex":{"signed_in":true,"credential_source":"shared with this machine"}}}"#
                } else {
                    r#"{"text":"A concise summary.","provider":"codex_session","model":"gpt-6-luna","credential_source":"shared with this machine"}"#
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                );
                stream.write_all(http.as_bytes()).await.expect("write");
            }
        });

        let health = probe_health(&sock).await.expect("healthz ok");
        assert_eq!(
            health["providers"]["codex"]["credential_source"],
            "shared with this machine"
        );

        let summarizer = HostSocketSummarizer::new(test_config(sock.clone()));
        let completion = summarizer
            .complete_prompt_with_meta("system", "hello")
            .await
            .expect("completion ok");
        assert_eq!(completion.text, "A concise summary.");
        assert_eq!(completion.backend, "codex_session");
        assert_eq!(completion.model.as_deref(), Some("gpt-6-luna"));

        server.await.expect("server task");
        let _ = std::fs::remove_file(&sock);
    }
}
