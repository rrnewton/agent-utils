//! A summariser that is ONE plain HTTP call to the Google Gemini `generateContent` API:
//! no agent harness, no conversation, and no tools.
//!
//! # No tools, structurally
//!
//! [`GenerateContentRequest`] HAS NO `tools` OR `toolConfig` FIELD, for the same reason
//! [`super::messages_api::MessagesRequest`] and [`super::meta_gateway::ChatRequest`] have none:
//! a model offered no tool cannot call one, whatever the fenced channel text asks of it.
//! A unit test asserts the serialized JSON carries neither key.
//!
//! # Credentials
//!
//! The API key is read at call time from `summaries.llm.api_key_file`, sent in the
//! `x-goog-api-key` header, and never logged or stored inline in config.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::agent::{plain_uncut, PLAIN_TEXT_RULE};
use super::messages_api::{
    build_client, causes, marked_as_cut, read_bounded, retry_after, stamp, unusable_file,
    BACKGROUND_MAX_WAIT, MAX_ATTEMPTS, MAX_PAUSE,
};
use super::rate_limit::{Priority, RateLimiter};
use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};
use crate::config::{LlmConfig, SummaryKind};

/// The slug this backend contributes to [`super::policy_version`] and API answers.
pub const BACKEND: &str = "gemini_api";

/// One plain Gemini `generateContent` request. THERE IS NO `tools` OR `toolConfig` FIELD,
/// and there must never be: see the module doc.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateContentRequest<'a> {
    /// Trusted system instruction.
    pub system_instruction: GeminiContent<'a>,
    /// Single user turn carrying the fenced prompt.
    pub contents: [GeminiContent<'a>; 1],
    /// Output token budget.
    pub generation_config: GenerationConfig,
}

/// One Gemini content object.
#[derive(Debug, Serialize)]
pub struct GeminiContent<'a> {
    /// Optional role (`"user"` for contents; omitted for systemInstruction).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<&'static str>,
    /// Text parts.
    pub parts: [GeminiPart<'a>; 1],
}

/// One text part.
#[derive(Debug, Serialize)]
pub struct GeminiPart<'a> {
    /// Text payload.
    pub text: &'a str,
}

/// Generation settings sent to Gemini.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    /// Maximum output tokens.
    pub max_output_tokens: u32,
}

impl<'a> GenerateContentRequest<'a> {
    /// Build a tool-free request body for `system` and `prompt`.
    #[must_use]
    pub fn new(config: &'a LlmConfig, system: &'a str, prompt: &'a str) -> Self {
        Self {
            system_instruction: GeminiContent {
                role: None,
                parts: [GeminiPart { text: system }],
            },
            contents: [GeminiContent {
                role: Some("user"),
                parts: [GeminiPart { text: prompt }],
            }],
            generation_config: GenerationConfig {
                max_output_tokens: config.max_tokens,
            },
        }
    }
}

/// Endpoint URL for `model` under `config.base_url`.
#[must_use]
pub fn endpoint_for_model(config: &LlmConfig, model: &str) -> String {
    format!("{}/models/{model}:generateContent", config.base_url)
}

#[derive(Debug, Deserialize)]
struct GenerateContentResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiCandidate {
    #[serde(default)]
    content: Option<GeminiResponseContent>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GeminiResponseContent {
    #[serde(default)]
    parts: Vec<GeminiResponsePart>,
}

#[derive(Debug, Deserialize)]
struct GeminiResponsePart {
    #[serde(default)]
    text: Option<String>,
}

type Fingerprint = (Option<(SystemTime, u64)>, Option<(SystemTime, u64)>);

enum Attempt {
    Answered(String),
    Retry {
        after: Option<Duration>,
        detail: String,
    },
    Failed(SummaryError),
}

/// Summaries, thread names, and Discuss answers from direct Google Gemini API calls.
pub struct GeminiApiSummarizer {
    config: LlmConfig,
    policy_input: String,
    health: std::sync::Arc<super::health::SummarizerHealth>,
    limiter: RateLimiter,
    client: Mutex<Option<(Fingerprint, reqwest::Client)>>,
}

impl std::fmt::Debug for GeminiApiSummarizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiApiSummarizer")
            .field("model", &self.config.model)
            .finish_non_exhaustive()
    }
}

impl GeminiApiSummarizer {
    /// Build a Gemini API summariser for `config`. Reads no key and opens no connection until call time.
    #[must_use]
    pub fn new(config: LlmConfig) -> Self {
        let mut policy_input = format!(
            "{PROMPT}\n{PLAIN_TEXT_RULE}\n{THREAD_RULE}\nbackend={BACKEND}\nmodel={}\nmax_tokens={}",
            config.model, config.max_tokens
        );
        if let Some(models) = config.models_segment() {
            policy_input.push_str(&format!("\nmodels={models}"));
        }
        let limiter = RateLimiter::new(config.requests_per_minute, config.burst);
        let health = std::sync::Arc::new(super::health::SummarizerHealth::new(
            Duration::from_secs(config.fallback_cooldown_seconds),
        ));
        Self {
            config,
            policy_input,
            health,
            limiter,
            client: Mutex::new(None),
        }
    }

    fn client(&self) -> Result<reqwest::Client, SummaryError> {
        let fingerprint = (
            stamp(
                self.config.client_identity_file.as_deref(),
                "summaries.llm.client_identity_file",
            )?,
            stamp(
                self.config.ca_bundle_file.as_deref(),
                "summaries.llm.ca_bundle_file",
            )?,
        );
        let mut slot = self
            .client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((held, client)) = slot.as_ref() {
            if *held == fingerprint {
                return Ok(client.clone());
            }
        }
        let client = build_client(&self.config)?;
        *slot = Some((fingerprint, client.clone()));
        Ok(client)
    }

    fn read_api_key(&self) -> Result<String, SummaryError> {
        let Some(path) = self.config.api_key_file.as_deref() else {
            return Err(SummaryError::NotConfigured("summaries.llm.api_key_file"));
        };
        let raw = std::fs::read_to_string(path).map_err(|error| {
            SummaryError::Transport(format!(
                "summaries.llm.api_key_file could not be read: {error}"
            ))
        })?;
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() {
            return Err(SummaryError::NotConfigured("summaries.llm.api_key_file"));
        }
        Ok(trimmed)
    }

    async fn complete_with_winner(
        &self,
        priority: Priority,
        kind: SummaryKind,
        system: &str,
        prompt: &str,
    ) -> Result<(String, String), SummaryError> {
        let chain = self.config.chain_for(kind);
        let now = std::time::Instant::now();
        let order = self.health.order(kind, &chain, now);
        let mut last: Option<SummaryError> = None;
        for (index, model) in order.iter().enumerate() {
            match self
                .complete_with_model(priority, model, system, prompt)
                .await
            {
                Ok(text) => {
                    self.health
                        .record_success(kind, model, std::time::Instant::now());
                    return Ok((model.clone(), text));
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

    async fn complete(
        &self,
        priority: Priority,
        kind: SummaryKind,
        system: &str,
        prompt: &str,
    ) -> Result<String, SummaryError> {
        self.complete_with_winner(priority, kind, system, prompt)
            .await
            .map(|(_, text)| text)
    }

    async fn complete_with_model(
        &self,
        priority: Priority,
        model: &str,
        system: &str,
        prompt: &str,
    ) -> Result<String, SummaryError> {
        let max_wait = match priority {
            Priority::Interactive => Duration::from_secs(self.config.timeout_secs),
            Priority::Background => BACKGROUND_MAX_WAIT,
        };
        let began = Instant::now();
        let deadline = began + max_wait;
        let mut last = String::new();
        for attempt in 0..MAX_ATTEMPTS {
            let patience = deadline.saturating_duration_since(Instant::now());
            if let Err(wait) = self.limiter.acquire(priority, patience).await {
                return Err(SummaryError::Transport(format!(
                    "the summariser's rate limit ({} a minute, burst {}) has no free call for \
                     another {}s{}",
                    self.config.requests_per_minute,
                    self.config.burst,
                    wait.as_secs(),
                    if last.is_empty() {
                        String::new()
                    } else {
                        format!("; Gemini last said {last}")
                    }
                )));
            }
            match self.send(model, system, prompt).await {
                Attempt::Answered(text) => return Ok(text),
                Attempt::Failed(error) => return Err(error),
                Attempt::Retry { after, detail } => {
                    let wait = after
                        .unwrap_or_else(|| Duration::from_secs(1 << attempt))
                        .min(MAX_PAUSE);
                    tracing::warn!(
                        backend = BACKEND,
                        wait_ms = wait.as_millis(),
                        attempt = attempt + 1,
                        %detail,
                        "Gemini asked us to slow down; every summariser call now waits"
                    );
                    self.limiter.pause_for(wait);
                    last = detail;
                }
            }
        }
        Err(SummaryError::Transport(format!(
            "Gemini was still refusing after {MAX_ATTEMPTS} attempts: {last}"
        )))
    }

    async fn send(&self, model: &str, system: &str, prompt: &str) -> Attempt {
        let api_key = match self.read_api_key() {
            Ok(key) => key,
            Err(error) => return Attempt::Failed(error),
        };
        let mut key_header = match reqwest::header::HeaderValue::from_str(&api_key) {
            Ok(val) => val,
            Err(_) => {
                return Attempt::Failed(SummaryError::NotConfigured("summaries.llm.api_key_file"))
            }
        };
        key_header.set_sensitive(true);
        let client = match self.client() {
            Ok(client) => client,
            Err(error) => return Attempt::Failed(error),
        };
        let body = GenerateContentRequest::new(&self.config, system, prompt);
        let mut request = client
            .post(endpoint_for_model(&self.config, model))
            .timeout(Duration::from_secs(self.config.timeout_secs))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("x-goog-api-key", key_header)
            .json(&body);
        for (name, value) in &self.config.extra_headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                return Attempt::Failed(SummaryError::Transport(if error.is_timeout() {
                    format!("Gemini did not answer within {}s", self.config.timeout_secs)
                } else {
                    format!("Gemini could not be reached: {}", causes(&error))
                }));
            }
        };
        let status = response.status();
        let retry = retry_after(response.headers());
        let bytes = match read_bounded(response).await {
            Ok(bytes) => bytes,
            Err(error) => return Attempt::Failed(error),
        };
        if status.is_success() {
            return self.interpret(&bytes);
        }
        // Classify using local error strings only; never forward raw upstream error bodies
        // into retry logs, failover logs, or public health diagnostics.
        let body_lower = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        let code = status.as_u16();
        if body_lower.contains("resource_exhausted") || body_lower.contains("quota") {
            return Attempt::Failed(SummaryError::Refused(format!(
                "Gemini quota exhausted (HTTP {code})"
            )));
        }
        match code {
            429 => Attempt::Retry {
                after: retry,
                detail: "Gemini rate limited (HTTP 429)".to_owned(),
            },
            503 => Attempt::Retry {
                after: retry,
                detail: "Gemini service unavailable (HTTP 503)".to_owned(),
            },
            400..=499 => Attempt::Failed(SummaryError::Refused(format!(
                "Gemini refused request (HTTP {code})"
            ))),
            _ => Attempt::Failed(SummaryError::Transport(format!(
                "Gemini upstream error (HTTP {code})"
            ))),
        }
    }

    fn interpret(&self, body: &[u8]) -> Attempt {
        let Ok(parsed) = serde_json::from_slice::<GenerateContentResponse>(body) else {
            return Attempt::Failed(SummaryError::Shape(
                "Gemini answered 2xx with something that is not a generateContent response"
                    .to_owned(),
            ));
        };
        let Some(candidate) = parsed.candidates.into_iter().next() else {
            return Attempt::Failed(SummaryError::Shape(
                "Gemini answered with no candidates".to_owned(),
            ));
        };
        let text: String = candidate
            .content
            .map(|c| {
                c.parts
                    .into_iter()
                    .filter_map(|p| p.text)
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        if text.trim().is_empty() {
            let safe_reason = match candidate.finish_reason.as_deref() {
                Some("STOP") => "stop",
                Some("MAX_TOKENS") => "max_tokens",
                Some("SAFETY") => "safety",
                Some("RECITATION") => "recitation",
                Some("BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII") => "filtered",
                _ => "other",
            };
            return Attempt::Failed(SummaryError::Shape(format!(
                "Gemini answered with no text (finish_reason {safe_reason})"
            )));
        }
        if candidate.finish_reason.as_deref() == Some("MAX_TOKENS") {
            return Attempt::Answered(marked_as_cut(&text));
        }
        Attempt::Answered(text)
    }
}

#[async_trait]
impl Summarizer for GeminiApiSummarizer {
    fn describe(&self) -> &'static str {
        "Gemini API"
    }

    fn backend(&self) -> &'static str {
        BACKEND
    }

    fn active_model(&self) -> Option<String> {
        Some(self.config.model.clone())
    }

    fn policy_input(&self) -> &str {
        &self.policy_input
    }

    fn unavailable_reason(&self) -> Option<String> {
        if let Some((field, problem)) = unusable_file(&self.config) {
            return Some(format!("{field}: {problem}"));
        }
        None
    }

    fn summarizer_health(&self) -> Option<super::health::SummarizerHealthReport> {
        Some(self.health.report(std::time::Instant::now()))
    }

    fn attach_health_listener(&self, listener: super::health::HealthListener) {
        self.health.set_listener(listener);
    }

    fn names_threads(&self) -> bool {
        true
    }

    async fn name_thread(&self, request: &ThreadRequest<'_>) -> Result<ThreadNaming, SummaryError> {
        let system = format!(
            "{THREAD_RULE}\n{THREAD_STYLE}\nKeep the sentence under {} characters.",
            request.sentence_chars
        );
        let raw = self
            .complete(
                Priority::Background,
                SummaryKind::ThreadName,
                &system,
                request.prompt(),
            )
            .await?;
        parse_thread_answer(&raw, request.sentence_chars)
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        self.complete(
            Priority::Interactive,
            SummaryKind::SideAgent,
            system,
            prompt,
        )
        .await
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<super::PromptCompletion, SummaryError> {
        let (model, text) = self
            .complete_with_winner(
                Priority::Interactive,
                SummaryKind::SideAgent,
                system,
                prompt,
            )
            .await?;
        Ok(super::PromptCompletion {
            text,
            backend: BACKEND.to_owned(),
            model: Some(model),
        })
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let system = format!("{PROMPT}\n{PLAIN_TEXT_RULE}");
        let raw = self
            .complete(
                Priority::Interactive,
                SummaryKind::Message,
                &system,
                request.prompt(),
            )
            .await?;
        let (summary, cut_at) = plain_uncut(&raw, request.target_chars);
        if summary.trim().is_empty() || summary == crate::summary::NO_TEXT {
            return Err(SummaryError::Shape(
                "Gemini answered with no text at all".to_owned(),
            ));
        }
        Ok(Summary {
            text: summary,
            cut_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{json, Value};
    use tokio::net::TcpListener;

    use super::*;
    use crate::config::{KindModels, LlmBackend, LlmDialect, ReasoningEffort};
    use crate::summarize::failover::{classify_failure, FailureKind};

    fn write_temp_key(contents: &str) -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vibe-talk-gemini-test-{}-{id}.key",
            std::process::id()
        ));
        std::fs::write(&path, contents).expect("write temp key");
        path
    }

    fn test_config(base_url: String, api_key_file: Option<std::path::PathBuf>) -> LlmConfig {
        LlmConfig {
            backend: LlmBackend::GeminiApi,
            dialect: LlmDialect::Anthropic,
            model: "gemini-2.5-flash-lite".to_owned(),
            models: KindModels::default(),
            reasoning_effort: ReasoningEffort::DEFAULT,
            base_url,
            project: None,
            region: None,
            api_key_file,
            bearer_token_file: None,
            bearer_token_command: None,
            client_identity_file: None,
            ca_bundle_file: None,
            extra_headers: BTreeMap::new(),
            max_tokens: 120,
            timeout_secs: 10,
            requests_per_minute: 60,
            burst: 5,
            fallback_cooldown_seconds: 300,
            claude_program: "claude".to_owned(),
            codex_program: "codex".to_owned(),
            muse_program: "muse".to_owned(),
            socket_path: None,
            pool_size: 1,
            recycle_turns: 50,
            recycle_tokens: 100_000,
            effort: None,
            backends: Vec::new(),
        }
    }

    #[test]
    fn request_body_has_no_tools_or_tool_config() {
        let cfg = test_config("https://example.invalid/v1beta".to_owned(), None);
        let req = GenerateContentRequest::new(&cfg, "system instruction", "user text");
        let val = serde_json::to_value(&req).expect("serialize request");
        assert!(val.get("tools").is_none(), "tools must never be serialized");
        assert!(
            val.get("toolConfig").is_none(),
            "toolConfig must never be serialized"
        );
        assert_eq!(val["generationConfig"]["maxOutputTokens"], json!(120));
    }

    #[tokio::test]
    async fn complete_prompt_hits_local_mock_with_api_key_header() {
        type CapturedRequest = std::sync::Arc<Mutex<Option<(Option<String>, Value)>>>;
        let captured: CapturedRequest = std::sync::Arc::new(Mutex::new(None));
        let cap_clone = std::sync::Arc::clone(&captured);

        let app = Router::new()
            .route(
                "/v1beta/models/gemini-2.5-flash-lite:generateContent",
                post(
                    move |State(cap): State<CapturedRequest>,
                          headers: HeaderMap,
                          Json(body): Json<Value>| async move {
                        let key = headers
                            .get("x-goog-api-key")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        *cap.lock().unwrap() = Some((key, body));
                        (
                            StatusCode::OK,
                            Json(json!({
                                "candidates": [{
                                    "content": { "parts": [{ "text": "Concise Gemini summary." }] },
                                    "finishReason": "STOP"
                                }]
                            })),
                        )
                    },
                ),
            )
            .with_state(cap_clone);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let key_path = write_temp_key("test-gemini-key\n");

        let cfg = test_config(format!("http://{addr}/v1beta"), Some(key_path.clone()));
        let summarizer = GeminiApiSummarizer::new(cfg);
        let reply = summarizer
            .complete_prompt("Be brief.", "Summarize this.")
            .await
            .expect("gemini call should succeed");
        let _ = std::fs::remove_file(&key_path);
        assert_eq!(reply, "Concise Gemini summary.");

        let (sent_key, sent_body) = captured.lock().unwrap().clone().expect("request captured");
        assert_eq!(sent_key.as_deref(), Some("test-gemini-key"));
        assert!(sent_body.get("tools").is_none());
    }

    #[tokio::test]
    async fn resource_exhausted_classifies_as_quota_exhausted_for_failover() {
        let app = Router::new().route(
            "/v1beta/models/gemini-2.5-flash-lite:generateContent",
            post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": {
                            "code": 429,
                            "status": "RESOURCE_EXHAUSTED",
                            "message": "Quota exceeded for model gemini-2.5-flash-lite"
                        }
                    })),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let key_path = write_temp_key("test-gemini-key\n");

        let cfg = test_config(format!("http://{addr}/v1beta"), Some(key_path.clone()));
        let summarizer = GeminiApiSummarizer::new(cfg);
        let err = summarizer
            .complete_prompt("Be brief.", "Summarize this.")
            .await
            .expect_err("429 RESOURCE_EXHAUSTED should fail");
        let _ = std::fs::remove_file(&key_path);
        assert_eq!(classify_failure(&err), FailureKind::QuotaExhausted);
        assert!(
            !err.to_string().contains("Quota exceeded for model"),
            "raw upstream error text must not leak into SummaryError: {err}"
        );
    }
}
