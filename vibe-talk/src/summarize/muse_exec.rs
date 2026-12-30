//! One isolated Muse harness process per summariser call.
//! `#2964 vibe-talk-summariser-gateway-403`.
//!
//! The AI gateway refuses inference from an identity with no agent attribute,
//! whatever model is asked for, so a service running as its operator cannot
//! call it in process — and must not borrow an agent's certificate to try.
//! The public `muse` launcher is the sanctioned way in: it jails the harness
//! and provisions its agent identity itself. This backend therefore starts
//! that launcher as a child of this service, once per call, and holds no
//! gateway credential, endpoint or identity file of its own.
//!
//! Fresh, not warm, on measurement: a warm ACP host answered no faster than
//! an isolated `muse exec` (it takes no effort setting and fewer isolation
//! flags), and a fresh process can leak nothing from one channel's fenced
//! text into another's summary. A semaphore bounds how many harness
//! processes run at once; the fallback chain and loud health are the shared
//! `#1564 summarizer-loud-failure-and-fallback-chain` ones, so a withdrawn
//! preview model cools down and the next configured model answers.
//!
//! Tools are off by construction, on the terms the other summary backends
//! in this repository already use for `muse exec`: the empty preset, no
//! shell, no writes, no web, no reminders, no questions back, no session
//! log, and none of the operator's personal rules or skills. The prompt
//! travels in a private file rather than an argument, so other people's
//! channel text never appears in a process listing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::AsyncReadExt as _;
use tokio::sync::Semaphore;

use crate::config::{LlmConfig, SummaryKind};

use super::agent::{plain_uncut, PLAIN_TEXT_RULE};
use super::threads::{parse_thread_answer, ThreadNaming, ThreadRequest, THREAD_RULE, THREAD_STYLE};
use super::{Summarizer, Summary, SummaryError, SummaryRequest, PROMPT};

/// The slug this backend contributes to the cache key.
pub const BACKEND: &str = "muse_exec";

/// `muse exec` flags keeping one call a pure prompt-to-answer transformation.
///
/// `--approval-mode untrusted` with the judge off is belt beside the empty
/// preset's braces: an action nothing covers is refused rather than waited
/// on, and no second model call is spent judging a tool that does not exist.
const ISOLATION_FLAGS: &[&str] = &[
    "--preset",
    "empty",
    "--disable-shell",
    "--disable-write",
    "--disable-web-tools",
    "--disable-reminders",
    "--disable-request-user-input",
    "--no-session-log",
    "--no-foreign-personal-context",
    "--disable-muse-llm-rules",
    "--approval-mode",
    "untrusted",
    "--approval-judge",
    "off",
];

/// The most event-stream output one call may produce. The stream echoes the
/// prompt, and a Discuss window is large, so this is generous; what it
/// bounds is a harness that will not stop talking.
const MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;
/// The most stderr kept for a failure line; the rest is drained and dropped.
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// How long a timed-out harness gets to end on SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// What one `muse exec --json` event stream reported.
#[derive(Debug, Default)]
struct RunEvents {
    terminal: Option<String>,
    reason: Option<String>,
    text: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
}

/// Read the terminal state, final text and token usage from the event stream.
///
/// Each line is one JSON event whose `payload.kind` names it; lines that are
/// not JSON and kinds this backend does not use are ignored, so a harness
/// that adds events does not break summaries.
fn parse_events(stdout: &str) -> RunEvents {
    let mut events = RunEvents::default();
    for line in stdout.lines() {
        let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(payload) = event.get("payload") else {
            continue;
        };
        let text = |key: &str| payload.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        match payload.get("kind").and_then(|v| v.as_str()) {
            Some("run_terminal") => {
                events.terminal = text("terminal");
                events.reason = text("reason");
                events.text = text("text");
            }
            Some("run_usage") => {
                for model in payload
                    .get("models")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    let count = |key: &str| model.get(key).and_then(|v| v.as_u64()).unwrap_or(0);
                    events.input_tokens += count("input_tokens");
                    events.output_tokens += count("output_tokens");
                    events.reasoning_tokens += count("reasoning_tokens");
                }
            }
            _ => {}
        }
    }
    events
}

/// A private directory holding one call's prompt file, removed on drop.
struct PromptDir(PathBuf);

impl Drop for PromptDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write `prompt` where only this user can read it, in a directory of its own.
///
/// The directory is also the harness's working directory, so its workspace
/// is an empty untrusted place rather than whatever this service started in.
fn prompt_dir(prompt: &str) -> std::io::Result<(PromptDir, PathBuf)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut dir = None;
    for _ in 0..16 {
        let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = std::env::temp_dir().join(format!(
            "vibe-talk-muse-{}-{unique}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        match std::fs::create_dir(&candidate) {
            Ok(()) => {
                dir = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let dir = dir.ok_or_else(|| std::io::Error::other("no free prompt directory"))?;
    let guard = PromptDir(dir.clone());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join("prompt.txt");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    use std::io::Write as _;
    options.open(&path)?.write_all(prompt.as_bytes())?;
    Ok((guard, path))
}

/// Output kept up to a bound, and whether there was more.
struct Bounded {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Drain a pipe whole, keeping only its first `limit` bytes.
///
/// Draining matters as much as the bound: a harness left writing into a full
/// pipe nobody reads would hang until the deadline instead of answering.
async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> std::io::Result<Bounded> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0_u8; 8192];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let room = limit.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..read.min(room)]);
        truncated |= read > room;
    }
    Ok(Bounded {
        bytes: kept,
        truncated,
    })
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: rustix::process::Signal) {
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

/// End a harness and everything it started, escalating after a bound.
///
/// The launcher has children of its own, so killing the leader alone could
/// leave a model call running with nobody reading it.
async fn stop(child: &mut tokio::process::Child) {
    let Some(pid) = child.id() else {
        let _ = child.kill().await;
        return;
    };
    #[cfg(unix)]
    signal_group(pid, rustix::process::Signal::TERM);
    #[cfg(not(unix))]
    let _ = child.start_kill();
    if tokio::time::timeout(TERM_GRACE, child.wait())
        .await
        .is_err()
    {
        #[cfg(unix)]
        signal_group(pid, rustix::process::Signal::KILL);
        let _ = child.kill().await;
    }
}

/// One line of a harness's stderr, flattened and bounded, for a failure.
///
/// The tail, because a launcher's banner comes first and its reason last.
/// Never the prompt, which travelled in a file this code does not repeat.
fn stderr_excerpt(stderr: &[u8]) -> String {
    let flat: String = String::from_utf8_lossy(stderr)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() > 300 {
        format!("…{}", chars[chars.len() - 300..].iter().collect::<String>())
    } else {
        flat
    }
}

/// Run one isolated harness call asking `model`, or say why it produced nothing.
async fn run_once(
    config: &LlmConfig,
    model: &str,
    prompt: &str,
) -> Result<(String, RunEvents), SummaryError> {
    let (dir, prompt_path) = prompt_dir(prompt).map_err(|error| {
        SummaryError::Transport(format!("the prompt file could not be written: {error}"))
    })?;
    let mut command = tokio::process::Command::new(&config.muse_program);
    command
        .args(["exec", "--json", "--prompt-file"])
        .arg(&prompt_path)
        .args(["--model", model])
        .args(ISOLATION_FLAGS)
        .current_dir(&dir.0)
        // The launcher's own temp files (a `.sessions` file per call) land in
        // this call's directory and are removed with it, rather than piling up
        // in the service's TMPDIR for as long as it runs.
        .env("TMPDIR", &dir.0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(effort) = config.reasoning_effort.sent() {
        command.args(["--reasoning-effort", effort]);
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|error| {
        tracing::warn!(
            program = %config.muse_program,
            %error,
            "the muse harness launcher could not be started"
        );
        SummaryError::NotConfigured("summaries.llm.muse_program")
    })?;
    let stdout = tokio::spawn(read_bounded(
        child.stdout.take().expect("stdout was piped"),
        MAX_STDOUT_BYTES,
    ));
    let stderr = tokio::spawn(read_bounded(
        child.stderr.take().expect("stderr was piped"),
        MAX_STDERR_BYTES,
    ));
    let deadline = Duration::from_secs(config.timeout_secs);
    let status = match tokio::time::timeout(deadline, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            stop(&mut child).await;
            return Err(SummaryError::Transport(format!(
                "the muse harness could not be waited on: {error}"
            )));
        }
        Err(_) => {
            stop(&mut child).await;
            stdout.abort();
            stderr.abort();
            return Err(SummaryError::Transport(format!(
                "the muse harness did not answer within {}s",
                config.timeout_secs
            )));
        }
    };
    let read = |what: &'static str| {
        move |joined: Result<std::io::Result<Bounded>, tokio::task::JoinError>| {
            joined
                .map_err(|error| SummaryError::Transport(format!("reading {what}: {error}")))?
                .map_err(|error| SummaryError::Transport(format!("reading {what}: {error}")))
        }
    };
    let stdout = read("the harness event stream")(stdout.await)?;
    let stderr = read("the harness stderr")(stderr.await)?;
    if stdout.truncated {
        return Err(SummaryError::Shape(
            "the muse harness produced more event output than one call may".to_owned(),
        ));
    }
    let events = parse_events(&String::from_utf8_lossy(&stdout.bytes));
    if !status.success() {
        let detail = stderr_excerpt(&stderr.bytes);
        return Err(SummaryError::Refused(if detail.is_empty() {
            format!("the muse harness exited with {status}")
        } else {
            format!("the muse harness exited with {status}: {detail}")
        }));
    }
    match events.terminal.as_deref() {
        Some("completed") => {}
        Some(other) => {
            return Err(SummaryError::Refused(format!(
                "the muse harness run ended {other}{}",
                events
                    .reason
                    .as_deref()
                    .map_or_else(String::new, |reason| format!(
                        ": {}",
                        stderr_excerpt(reason.as_bytes())
                    ))
            )));
        }
        None => {
            return Err(SummaryError::Shape(
                "the muse harness answered with no terminal event".to_owned(),
            ));
        }
    }
    let text = events.text.clone().unwrap_or_default();
    if text.trim().is_empty() {
        return Err(SummaryError::Shape(
            "the model answered with no text at all".to_owned(),
        ));
    }
    Ok((text, events))
}

/// The `muse_exec` summariser: a bounded pool of isolated harness calls.
pub struct MuseExecSummarizer {
    config: LlmConfig,
    slots: Semaphore,
    policy: String,
    health: Arc<super::health::SummarizerHealth>,
}

impl MuseExecSummarizer {
    /// Build the summariser; no harness process starts until a call needs one,
    /// so a deployment whose launcher is absent still starts and fails by name.
    #[must_use]
    pub fn new(config: LlmConfig) -> Self {
        let mut policy = format!(
            "{PROMPT}\n{PLAIN_TEXT_RULE}\n{THREAD_RULE}\nbackend={BACKEND}\nmodel={}\n\
             reasoning_effort={}",
            config.model,
            config.reasoning_effort.as_str()
        );
        if let Some(models) = config.models_segment() {
            policy.push_str(&format!("\nmodels={models}"));
        }
        let health = Arc::new(super::health::SummarizerHealth::new(Duration::from_secs(
            config.fallback_cooldown_seconds,
        )));
        Self {
            slots: Semaphore::new(config.pool_size as usize),
            config,
            policy,
            health,
        }
    }

    /// One call over the kind's fallback chain, as on the HTTP backends. `#1564`.
    async fn complete_with_winner(
        &self,
        kind: SummaryKind,
        prompt: &str,
    ) -> Result<(String, String), SummaryError> {
        let _permit = self
            .slots
            .acquire()
            .await
            .map_err(|_| SummaryError::Transport("muse harness pool closed".to_owned()))?;
        let chain = self.config.chain_for(kind);
        let order = self.health.order(kind, &chain, Instant::now());
        let mut last: Option<SummaryError> = None;
        for (index, model) in order.iter().enumerate() {
            let started = Instant::now();
            match run_once(&self.config, model, prompt).await {
                Ok((text, events)) => {
                    // Numbers and names only: what a summary cost and how long
                    // it took, never a word of the channel text it read.
                    tracing::info!(
                        backend = BACKEND,
                        kind = kind.as_str(),
                        model = %model,
                        answer_ms = started.elapsed().as_millis(),
                        input_tokens = events.input_tokens,
                        output_tokens = events.output_tokens,
                        reasoning_tokens = events.reasoning_tokens,
                        "the muse harness answered one summariser call"
                    );
                    self.health.record_success(kind, model, Instant::now());
                    return Ok((model.clone(), text));
                }
                Err(error) => {
                    tracing::warn!(
                        backend = BACKEND,
                        kind = kind.as_str(),
                        model = %model,
                        answer_ms = started.elapsed().as_millis(),
                        code = error.code(),
                        %error,
                        "the muse harness produced no summary"
                    );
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

    async fn complete(&self, kind: SummaryKind, prompt: &str) -> Result<String, SummaryError> {
        self.complete_with_winner(kind, prompt)
            .await
            .map(|(_, text)| text)
    }
}

#[async_trait]
impl Summarizer for MuseExecSummarizer {
    fn summarizer_health(&self) -> Option<super::health::SummarizerHealthReport> {
        Some(self.health.report(Instant::now()))
    }

    fn attach_health_listener(&self, listener: super::health::HealthListener) {
        self.health.set_listener(listener);
    }

    fn describe(&self) -> &'static str {
        "one isolated Muse harness process per summary, with no tools (muse_exec backend)"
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
        // The whole answer, uncut, for the Discuss side agent. The harness
        // takes one prompt, so this server's instruction rides outside the
        // fence the caller built, exactly as a summary's rule does. No tools
        // are offered: a follow-up is the same tool-free call, so the gateway
        // backend's read-only Discuss tools are not available here.
        let whole = if system.trim().is_empty() {
            prompt.to_owned()
        } else {
            format!("{system}\n\n{prompt}")
        };
        self.complete(SummaryKind::SideAgent, &whole).await
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<super::PromptCompletion, SummaryError> {
        let whole = if system.trim().is_empty() {
            prompt.to_owned()
        } else {
            format!("{system}\n\n{prompt}")
        };
        let (model, text) = self
            .complete_with_winner(SummaryKind::SideAgent, &whole)
            .await?;
        Ok(super::PromptCompletion {
            text,
            backend: self.backend().to_owned(),
            dialect: None,
            model: Some(model),
        })
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let prompt = format!(
            "{PLAIN_TEXT_RULE}\nKeep the answer under {} characters.\n\n{}",
            request.target_chars,
            request.prompt()
        );
        let reply = self.complete(SummaryKind::Message, &prompt).await?;
        let (text, cut_at) = plain_uncut(&reply, request.target_chars);
        if text.trim().is_empty() || text == crate::summary::NO_TEXT {
            return Err(SummaryError::Shape(
                "the model answered with no text at all".to_owned(),
            ));
        }
        Ok(Summary { text, cut_at })
    }
}

#[cfg(test)]
mod tests;
