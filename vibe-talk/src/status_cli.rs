//! `vibe-talk status` — concise, secret-free status of the running server, summary providers,
//! Chat, voice, and live updates.
//!
//! Reuses `Config::discover` (as `doctor` does), `/healthz`, `/api/v1/client-config`, and
//! `agent_usage` quota reset timestamps. Never prints tokens, credentials, account details, or
//! message text. Exits 1 when the server is unreachable or any configured summary provider is
//! not signed in.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde_json::Value;

use crate::config::{Config, LlmBackend};

/// Structured exhausted-backend record parsed from `/healthz`'s `summarizer.exhausted_backends`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerExhaustedBackend {
    /// Backend slug (e.g. `"codex_session"`, `"claude_session"`, `"gemini_api"`).
    pub backend: String,
    /// Configured model name for this backend entry (may be empty on older servers).
    pub model: String,
    /// Remaining seconds until this backend's quota cooldown ends.
    pub reset_in_secs: u64,
}

/// Structured server-side summarizer routing state parsed from `/healthz`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerSummarizerState {
    /// Currently serving backend slug reported by the server (`summarizer.active_backend`).
    pub active_backend: Option<String>,
    /// Backends currently benched for quota exhaustion (`summarizer.exhausted_backends`).
    pub exhausted_backends: Vec<ServerExhaustedBackend>,
}

impl ServerSummarizerState {
    /// Parse structured routing and exhaustion fields from `/healthz`'s `summarizer` JSON object.
    #[must_use]
    pub fn from_healthz(summ: &Value) -> Self {
        let active_backend = summ
            .get("active_backend")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let exhausted_backends = summ
            .get("exhausted_backends")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let backend = item
                            .get("backend")
                            .and_then(Value::as_str)?
                            .trim()
                            .to_owned();
                        if backend.is_empty() {
                            return None;
                        }
                        let model = item
                            .get("model")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let reset_in_secs = item
                            .get("reset_in_secs")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        Some(ServerExhaustedBackend {
                            backend,
                            model,
                            reset_in_secs,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            active_backend,
            exhausted_backends,
        }
    }

    /// Return the formatted remaining wait if `backend` (and `model`, when both are non-empty)
    /// is listed in `exhausted_backends`.
    #[must_use]
    pub fn exhausted_wait(&self, backend: &str, model: &str) -> Option<String> {
        let entry = self.exhausted_backends.iter().find(|e| {
            e.backend == backend && (e.model.is_empty() || model.is_empty() || e.model == model)
        })?;
        if entry.reset_in_secs > 0 {
            Some(format_wait_secs(entry.reset_in_secs))
        } else {
            Some("cooldown".to_owned())
        }
    }
}

/// One configured summary provider entry, evaluated for sign-in and quota status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderStatus {
    /// Short provider name (`"codex"`, `"claude"`, `"gemini_api"`, etc.).
    pub name: String,
    /// Configured backend slug (`"codex_session"`, `"claude_session"`, ...).
    pub backend: String,
    /// Configured model name.
    pub model: String,
    /// Whether this provider's credential/sign-in file is present and non-empty.
    pub signed_in: bool,
    /// Next command to sign in when `signed_in` is false (e.g. `"vibe-talk login claude"`).
    pub login_hint: Option<String>,
    /// Remaining wait text when this provider is currently quota-exhausted (e.g. `"2h 15m"`).
    pub exhausted_until: Option<String>,
    /// Whether this provider is the one currently serving according to the server (`[serving]`).
    pub serving: bool,
}

/// Aggregated snapshot rendered by `vibe-talk status`.
#[derive(Debug, Clone)]
pub struct StatusSnapshot {
    /// Whether `/healthz` answered with a 2xx response.
    pub server_up: bool,
    /// Short error detail when `server_up` is false.
    pub server_detail: String,
    /// Server version reported by `/healthz`.
    pub version: String,
    /// Overall health string reported by `/healthz`.
    pub health_status: String,
    /// Startup channel probe state reported by `/healthz`.
    pub startup_probe: String,
    /// Active summarizer backend name from `/healthz`.
    pub summarizer_backend: String,
    /// Summarizer health string from `/healthz`.
    pub summarizer_overall: String,
    /// Whether Discuss is enabled on the server.
    pub discuss_enabled: bool,
    /// Optional public summarizer warning headline from `/healthz`.
    pub headline: Option<String>,
    /// Per-provider sign-in and quota status in failover order.
    pub providers: Vec<ProviderStatus>,
    /// Warning when local config could not be loaded so provider sign-in state could not be checked.
    pub config_warning: Option<String>,
    /// Number of configured channels.
    pub channel_count: usize,
    /// Number of writable channels.
    pub writable_channel_count: usize,
    /// One-line voice summary.
    pub voice_line: String,
    /// One-line live delivery summary.
    pub live_line: String,
}

impl StatusSnapshot {
    /// Whether `vibe-talk status` should exit with a non-zero code (1).
    #[must_use]
    pub fn should_exit_nonzero(&self) -> bool {
        !self.server_up
            || self.config_warning.is_some()
            || self.providers.iter().any(|p| !p.signed_in)
    }

    /// Format the human-readable status report. Never includes tokens or message text.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        if !self.server_up {
            out.push_str(&format!("Server:    DOWN ({})\n", self.server_detail));
            return out;
        }
        out.push_str(&format!(
            "Server:    up (v{}, status={})\n",
            self.version, self.health_status
        ));
        out.push_str(&format!(
            "Summaries: backend={} overall={} discuss={}\n",
            self.summarizer_backend,
            self.summarizer_overall,
            if self.discuss_enabled { "on" } else { "off" }
        ));
        if let Some(headline) = &self.headline {
            if !headline.is_empty() {
                out.push_str(&format!("  Notice:  {headline}\n"));
            }
        }
        let has_explicit_serving = self.providers.iter().any(|p| p.serving);
        let mut fallback_serving_marked = false;
        for (idx, p) in self.providers.iter().enumerate() {
            let label = if p.model.is_empty() {
                p.name.clone()
            } else {
                format!("{} ({})", p.name, p.model)
            };
            if !p.signed_in {
                let hint = p
                    .login_hint
                    .as_deref()
                    .map(|cmd| format!("  ->  WARNING: run '{cmd}'"))
                    .unwrap_or_default();
                out.push_str(&format!("  {}. {label}: NOT SIGNED IN{hint}\n", idx + 1));
            } else if let Some(wait) = &p.exhausted_until {
                out.push_str(&format!(
                    "  {}. {label}: signed in, USED UP (resets in {wait})\n",
                    idx + 1
                ));
            } else {
                let is_serving = if has_explicit_serving {
                    p.serving
                } else if !fallback_serving_marked {
                    fallback_serving_marked = true;
                    true
                } else {
                    false
                };
                let role = if is_serving {
                    " [serving]"
                } else {
                    " [standby]"
                };
                out.push_str(&format!("  {}. {label}: signed in{role}\n", idx + 1));
            }
        }
        if let Some(warn) = &self.config_warning {
            out.push_str(&format!("  WARNING: {warn}\n"));
        }
        out.push_str(&format!(
            "Chat:      {} channels ({} writable), startup probe {}\n",
            self.channel_count, self.writable_channel_count, self.startup_probe
        ));
        out.push_str(&format!("Voice:     {}\n", self.voice_line));
        out.push_str(&format!("Live:      {}\n", self.live_line));

        let missing: Vec<&str> = self
            .providers
            .iter()
            .filter(|p| !p.signed_in)
            .map(|p| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            out.push_str(&format!(
                "\nWARNING: {} configured summary provider(s) not signed in: {}\n",
                missing.len(),
                missing.join(", ")
            ));
        }
        out
    }
}

fn non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn cred_dir_for(env_var: &str, default_sub: &str) -> Option<PathBuf> {
    if let Some(val) = std::env::var_os(env_var) {
        if !val.is_empty() {
            return Some(PathBuf::from(val));
        }
    }
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("vibe-talk")
            .join("creds")
            .join(default_sub),
    )
}

fn format_wait_secs(secs: u64) -> String {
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

fn exhausted_wait_for(
    backend: LlmBackend,
    model: &str,
    server_state: &ServerSummarizerState,
) -> Option<String> {
    if let Some(wait) = server_state.exhausted_wait(backend.as_str(), model) {
        return Some(wait);
    }
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if let Some(provider) = backend.quota_provider() {
        let env = &agent_usage::paths::process_env;
        let sample = match provider {
            "claude" => agent_usage::claude::read(env, now_unix),
            "codex" => agent_usage::codex::read(env, now_unix),
            _ => return None,
        };
        if let Some(reset_ts) = crate::summarize::failover::reset_from_sample(&sample, now_unix) {
            if reset_ts > now_unix {
                return Some(format_wait_secs((reset_ts - now_unix) as u64));
            }
        }
    }
    None
}

fn evaluate_provider(
    backend: LlmBackend,
    model: &str,
    api_key_file: Option<&Path>,
    server_state: &ServerSummarizerState,
) -> ProviderStatus {
    match backend {
        LlmBackend::CodexSession => {
            let signed_in = cred_dir_for("CODEX_HOME", "codex")
                .is_some_and(|d| non_empty_file(&d.join("auth.json")));
            let exhausted_until = if signed_in {
                exhausted_wait_for(backend, model, server_state)
            } else {
                None
            };
            ProviderStatus {
                name: "codex".to_owned(),
                backend: backend.as_str().to_owned(),
                model: model.to_owned(),
                signed_in,
                login_hint: (!signed_in).then(|| "vibe-talk login codex".to_owned()),
                exhausted_until,
                serving: false,
            }
        }
        LlmBackend::ClaudeSession => {
            let signed_in = cred_dir_for("CLAUDE_CONFIG_DIR", "claude").is_some_and(|d| {
                non_empty_file(&d.join(".credentials.json"))
                    || non_empty_file(&d.join("credentials.json"))
            });
            let exhausted_until = if signed_in {
                exhausted_wait_for(backend, model, server_state)
            } else {
                None
            };
            ProviderStatus {
                name: "claude".to_owned(),
                backend: backend.as_str().to_owned(),
                model: model.to_owned(),
                signed_in,
                login_hint: (!signed_in).then(|| "vibe-talk login claude".to_owned()),
                exhausted_until,
                serving: false,
            }
        }
        LlmBackend::GeminiApi => {
            let signed_in = api_key_file.is_some_and(non_empty_file);
            let exhausted_until = if signed_in {
                exhausted_wait_for(backend, model, server_state)
            } else {
                None
            };
            ProviderStatus {
                name: "gemini".to_owned(),
                backend: backend.as_str().to_owned(),
                model: model.to_owned(),
                signed_in,
                login_hint: (!signed_in).then(|| "configure summaries.llm.api_key_file".to_owned()),
                exhausted_until,
                serving: false,
            }
        }
        other => {
            let exhausted_until = exhausted_wait_for(other, model, server_state);
            ProviderStatus {
                name: other.as_str().to_owned(),
                backend: other.as_str().to_owned(),
                model: model.to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until,
                serving: false,
            }
        }
    }
}

/// Apply structured server routing state (`active_backend` and `exhausted_backends`) to a list of
/// evaluated providers so `[serving]` reflects the backend actually serving on the server rather
/// than guessing from config order.
pub fn apply_server_state(providers: &mut [ProviderStatus], server_state: &ServerSummarizerState) {
    for p in providers.iter_mut() {
        if p.signed_in {
            if let Some(wait) = server_state.exhausted_wait(&p.backend, &p.model) {
                p.exhausted_until = Some(wait);
            }
        }
        p.serving = false;
    }
    if let Some(active) = server_state.active_backend.as_deref() {
        if let Some(entry) = providers
            .iter_mut()
            .find(|p| p.signed_in && p.exhausted_until.is_none() && p.backend == active)
        {
            entry.serving = true;
            return;
        }
    }
    if let Some(entry) = providers
        .iter_mut()
        .find(|p| p.signed_in && p.exhausted_until.is_none())
    {
        entry.serving = true;
    }
}

/// Entry point for `vibe-talk status [--url URL] [--config PATH] [--config-overlay PATH]...`.
pub async fn run_cli(args: impl Iterator<Item = String>) -> anyhow::Result<i32> {
    let mut base_url = std::env::var("VIBE_TALK_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8080".to_owned());
    let mut config_path: Option<PathBuf> = None;
    let mut overlays: Vec<PathBuf> = Vec::new();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "vibe-talk status — check the running server and summary provider sign-ins\n\n\
                     USAGE:\n    vibe-talk status [--url URL] [--config PATH] [--config-overlay PATH]...\n\n\
                     Prints server version, per-provider sign-in and quota state, and one-line\n\
                     chat, voice, and live-update summaries. Never prints tokens or message text.\n\
                     Exits 1 when the server is down or any configured provider is not signed in."
                );
                return Ok(0);
            }
            "--url" => {
                base_url = args
                    .next()
                    .context("--url needs a base URL (e.g. http://127.0.0.1:8080)")?;
            }
            "--config" => {
                config_path = Some(args.next().context("--config needs a path")?.into());
            }
            "--config-overlay" => {
                overlays.push(args.next().context("--config-overlay needs a path")?.into());
            }
            other => anyhow::bail!("unknown argument {other:?} (try 'vibe-talk status --help')"),
        }
    }
    let base_url = base_url.trim_end_matches('/').to_owned();
    let explicit_config = config_path.is_some() || !overlays.is_empty();
    let (config, config_load_err) = match Config::discover(config_path, overlays) {
        Ok(cfg) => (Some(cfg), None),
        Err(err) if explicit_config => {
            return Err(err).context("failed to load explicit vibe-talk configuration");
        }
        Err(err) => (None, Some(err.to_string())),
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?;

    let health_resp = match client.get(format!("{base_url}/healthz")).send().await {
        Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
        Ok(resp) => {
            let snap = StatusSnapshot {
                server_up: false,
                server_detail: format!("HTTP {} from {base_url}/healthz", resp.status()),
                version: String::new(),
                health_status: String::new(),
                startup_probe: String::new(),
                summarizer_backend: String::new(),
                summarizer_overall: String::new(),
                discuss_enabled: false,
                headline: None,
                providers: Vec::new(),
                config_warning: None,
                channel_count: 0,
                writable_channel_count: 0,
                voice_line: String::new(),
                live_line: String::new(),
            };
            print!("{}", snap.render());
            return Ok(1);
        }
        Err(err) => {
            let snap = StatusSnapshot {
                server_up: false,
                server_detail: format!("unreachable at {base_url}: {err}"),
                version: String::new(),
                health_status: String::new(),
                startup_probe: String::new(),
                summarizer_backend: String::new(),
                summarizer_overall: String::new(),
                discuss_enabled: false,
                headline: None,
                providers: Vec::new(),
                config_warning: None,
                channel_count: 0,
                writable_channel_count: 0,
                voice_line: String::new(),
                live_line: String::new(),
            };
            print!("{}", snap.render());
            return Ok(1);
        }
    };

    let health = health_resp.unwrap_or_else(|| serde_json::json!({}));
    let read_token = config
        .as_ref()
        .map(|c| c.auth.read_token.expose().to_owned())
        .or_else(|| std::env::var("VIBE_TALK_READ_TOKEN").ok())
        .unwrap_or_default();

    let cc: Value = if !read_token.is_empty() {
        match client
            .get(format!("{base_url}/api/v1/client-config"))
            .bearer_auth(&read_token)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .unwrap_or_else(|_| serde_json::json!({})),
            _ => serde_json::json!({}),
        }
    } else {
        serde_json::json!({})
    };

    let summ = health
        .get("summarizer")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let headline = summ
        .get("headline")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let server_state = ServerSummarizerState::from_healthz(&summ);

    let mut providers = Vec::new();
    if let Some(llm) = config.as_ref().and_then(|c| c.summaries.llm.as_ref()) {
        if !llm.backends.is_empty() {
            for entry in &llm.backends {
                providers.push(evaluate_provider(
                    entry.backend,
                    &entry.model,
                    entry.api_key_file.as_deref(),
                    &server_state,
                ));
            }
        } else {
            providers.push(evaluate_provider(
                llm.backend,
                &llm.model,
                llm.api_key_file.as_deref(),
                &server_state,
            ));
        }
    }
    apply_server_state(&mut providers, &server_state);
    let server_has_summarizer = summ
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let config_warning = if config.is_none() && server_has_summarizer {
        Some(format!(
            "could not load local vibe-talk config to verify provider sign-ins ({})",
            config_load_err.unwrap_or_else(|| "no config found".to_owned())
        ))
    } else {
        None
    };

    let chans = cc
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let writable_n = chans
        .iter()
        .filter(|c| c.get("writable").and_then(Value::as_bool) == Some(true))
        .count();

    let conv_name = cc
        .pointer("/conversational_voice/name")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let ra_label = cc
        .pointer("/read_aloud/label")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let pace = match (
        cc.pointer("/read_aloud/pacing/min").and_then(Value::as_u64),
        cc.pointer("/read_aloud/pacing/max").and_then(Value::as_u64),
    ) {
        (Some(min), Some(max)) => format!("{min}-{max}%"),
        _ => "fixed".to_owned(),
    };

    let live_mode = cc
        .get("live_delivery")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let poll_s = cc
        .get("live_poll_seconds")
        .and_then(Value::as_u64)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "?".to_owned());

    let snap = StatusSnapshot {
        server_up: true,
        server_detail: String::new(),
        version: health
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        health_status: health
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        startup_probe: health
            .get("startup_probe")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        summarizer_backend: summ
            .get("backend")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned(),
        summarizer_overall: summ
            .get("overall")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        discuss_enabled: summ
            .get("discuss_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        headline,
        providers,
        config_warning,
        channel_count: chans.len(),
        writable_channel_count: writable_n,
        voice_line: format!("{conv_name} conversational + {ra_label} read-aloud (pace {pace})"),
        live_line: format!("{live_mode} (poll fallback {poll_s}s)"),
    };

    print!("{}", snap.render());
    Ok(if snap.should_exit_nonzero() { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot(providers: Vec<ProviderStatus>) -> StatusSnapshot {
        StatusSnapshot {
            server_up: true,
            server_detail: String::new(),
            version: "0.34.0".to_owned(),
            health_status: "ok".to_owned(),
            startup_probe: "passed".to_owned(),
            summarizer_backend: "failover".to_owned(),
            summarizer_overall: "ok".to_owned(),
            discuss_enabled: true,
            headline: None,
            providers,
            config_warning: None,
            channel_count: 2,
            writable_channel_count: 2,
            voice_line: "ElevenLabs conversational + ElevenLabs read-aloud (pace 50-200%)"
                .to_owned(),
            live_line: "push (poll fallback 15s)".to_owned(),
        }
    }

    #[test]
    fn missing_signin_sets_nonzero_exit_and_prints_next_command() {
        let snap = sample_snapshot(vec![
            ProviderStatus {
                name: "codex".to_owned(),
                backend: "codex_session".to_owned(),
                model: "gpt-6-luna".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: true,
            },
            ProviderStatus {
                name: "claude".to_owned(),
                backend: "claude_session".to_owned(),
                model: "claude-haiku-5-5".to_owned(),
                signed_in: false,
                login_hint: Some("vibe-talk login claude".to_owned()),
                exhausted_until: None,
                serving: false,
            },
        ]);
        assert!(snap.should_exit_nonzero());
        let text = snap.render();
        assert!(text.contains("1. codex (gpt-6-luna): signed in [serving]"));
        assert!(text.contains("2. claude (claude-haiku-5-5): NOT SIGNED IN"));
        assert!(text.contains("vibe-talk login claude"));
        assert!(text.contains("WARNING: 1 configured summary provider(s) not signed in: claude"));
    }

    #[test]
    fn exhausted_primary_marks_used_up_and_promotes_standby_to_serving() {
        let snap = sample_snapshot(vec![
            ProviderStatus {
                name: "codex".to_owned(),
                backend: "codex_session".to_owned(),
                model: "gpt-6-luna".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: Some("2h 15m".to_owned()),
                serving: false,
            },
            ProviderStatus {
                name: "claude".to_owned(),
                backend: "claude_session".to_owned(),
                model: "claude-haiku-5-5".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: true,
            },
        ]);
        assert!(!snap.should_exit_nonzero());
        let text = snap.render();
        assert!(text.contains("1. codex (gpt-6-luna): signed in, USED UP (resets in 2h 15m)"));
        assert!(text.contains("2. claude (claude-haiku-5-5): signed in [serving]"));
    }

    #[test]
    fn structured_exhaustion_ignores_headline_mention_of_active_provider() {
        // The partial-quota headline names BOTH the active provider (codex_session) and the
        // exhausted provider (claude_session). Structured server state must mark ONLY claude
        // as USED UP and keep codex [serving].
        let summ = serde_json::json!({
            "overall": "ok",
            "headline": "Using codex_session:gpt-6-luna (claude_session:claude-haiku-5-5 out of tokens; next reset in 45m)",
            "active_backend": "codex_session",
            "exhausted_backends": [
                {
                    "backend": "claude_session",
                    "model": "claude-haiku-5-5",
                    "reset_in_secs": 2700
                }
            ]
        });
        let server_state = ServerSummarizerState::from_healthz(&summ);
        let mut providers = vec![
            ProviderStatus {
                name: "codex".to_owned(),
                backend: "codex_session".to_owned(),
                model: "gpt-6-luna".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: false,
            },
            ProviderStatus {
                name: "claude".to_owned(),
                backend: "claude_session".to_owned(),
                model: "claude-haiku-5-5".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: false,
            },
        ];
        apply_server_state(&mut providers, &server_state);
        let snap = sample_snapshot(providers);
        let text = snap.render();
        assert!(
            text.contains("1. codex (gpt-6-luna): signed in [serving]"),
            "active provider must not be marked USED UP from headline text:\n{text}"
        );
        assert!(
            text.contains("2. claude (claude-haiku-5-5): signed in, USED UP (resets in 45m)"),
            "exhausted provider must use structured reset_in_secs:\n{text}"
        );
    }

    #[test]
    fn non_quota_failover_marks_server_active_standby_as_serving() {
        // Both providers are signed in and neither is quota-exhausted, but the server failed
        // over to claude_session after a transport/non-quota error. Status must follow
        // active_backend instead of guessing the first config entry.
        let summ = serde_json::json!({
            "overall": "ok",
            "active_backend": "claude_session",
            "exhausted_backends": []
        });
        let server_state = ServerSummarizerState::from_healthz(&summ);
        let mut providers = vec![
            ProviderStatus {
                name: "codex".to_owned(),
                backend: "codex_session".to_owned(),
                model: "gpt-6-luna".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: false,
            },
            ProviderStatus {
                name: "claude".to_owned(),
                backend: "claude_session".to_owned(),
                model: "claude-haiku-5-5".to_owned(),
                signed_in: true,
                login_hint: None,
                exhausted_until: None,
                serving: false,
            },
        ];
        apply_server_state(&mut providers, &server_state);
        let snap = sample_snapshot(providers);
        let text = snap.render();
        assert!(
            text.contains("1. codex (gpt-6-luna): signed in [standby]"),
            "primary must be [standby] after non-quota failover:\n{text}"
        );
        assert!(
            text.contains("2. claude (claude-haiku-5-5): signed in [serving]"),
            "server-active standby must be marked [serving]:\n{text}"
        );
    }

    #[tokio::test]
    async fn explicit_missing_config_returns_error() {
        let err = run_cli(
            [
                "--config".to_owned(),
                "/nonexistent/vibe-talk-status-test-config.toml".to_owned(),
            ]
            .into_iter(),
        )
        .await
        .expect_err("explicit missing --config must return an error, not exit 0");
        assert!(
            err.to_string()
                .contains("failed to load explicit vibe-talk configuration"),
            "unexpected error: {err:#}"
        );
    }

    #[tokio::test]
    async fn status_help_flags_exit_zero() {
        for flag in ["-h", "--help"] {
            let code = run_cli(std::iter::once(flag.to_owned()))
                .await
                .expect("help should succeed");
            assert_eq!(code, 0, "status {flag} must exit 0");
        }
    }

    #[test]
    fn host_wrapper_supports_help_on_every_subcommand() {
        let wrapper = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scripts")
            .join("vibe-talk");
        let invocations: &[&[&str]] = &[
            &["-h"],
            &["--help"],
            &["status", "-h"],
            &["status", "--help"],
            &["login", "-h"],
            &["login", "--help"],
            &["login", "codex", "-h"],
            &["login", "codex", "--help"],
            &["login", "claude", "-h"],
            &["login", "claude", "--help"],
        ];
        for args in invocations {
            let out = std::process::Command::new(&wrapper)
                .args(*args)
                .output()
                .expect("run scripts/vibe-talk");
            assert!(
                out.status.success(),
                "scripts/vibe-talk {:?} failed: stderr={}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                stdout.contains("USAGE:"),
                "scripts/vibe-talk {:?} missing USAGE in help: {stdout}",
                args
            );
        }
    }
}
