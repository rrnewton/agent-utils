//! Codex over one `codex exec --json` process per turn (`#1233 headless-codex`).
//!
//! The wrapper's harness process is a persistent relay (this binary's
//! internal `headless-codex-exec-relay`), following the Muse exec
//! transport: the relay reads one instruction per queue prompt, runs
//! `codex exec --json` with the prompt on stdin for the first turn and
//! `codex exec resume <thread>` after that, and translates the JSONL
//! events into the wrapper's [`Signal`]s. The durable queue, the typed
//! event log, `tail`, `console`, `status` and the watcher therefore
//! work the way they do for the other headless harnesses. The persistent
//! app-server was not chosen for this transport: exec and resume are the
//! smaller, robust form, with clean per-turn process boundaries, and the
//! app-server client this crate has speaks goals only.
//!
//! Codex mints its own thread id, so a fresh lane's record holds a pending
//! session until the first `thread.started`. The relay reports that thread
//! as the session, the wrapper persists it to the record before the turn
//! settles, and every later turn, restart and revive resumes it. Nothing
//! is written mid-turn, because a per-turn subprocess takes no steering
//! and an input the relay held couldn't be cancelled, expired or held
//! by a bare interrupt; the durable queue keeps it until the turn ends.
//! An interrupt ends the running exec's process group, and the relay
//! ends that group itself when its stdin closes or a signal asks it to
//! stop, so a fresh exec — whose argv names no thread for the writer
//! census — can't outlive the relay that started it.
//!
//! Approvals are off, and asking for them refuses by name rather than
//! parking a turn nobody can answer: the launch must carry Codex's
//! permission-bypass flag, an approval or sandbox option beside it is
//! refused, and so is any trust flag. Agentctl never adds `--trust`, so
//! Codex may ignore project configuration and hooks in a directory nobody
//! trusted; that is the honest posture, not a prompt in waiting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::adapter::{effective_env_os, HarnessAdapter, TranscriptVerdict};
use super::claude::{self, InputState, Signal, TurnFailure};
use super::events;

/// Codex build the relay's event shapes were checked against. A live run
/// on 2026-12-21 observed `thread.started` and `turn.started` for a fresh
/// turn and the same thread on resume; the gateway never answered, so a
/// completed live turn is still owed and the rest of the shapes follow the
/// events this crate's turn runner and token accounting already read.
pub const TESTED_VERSION: &str = "0.178.0";

/// The bypass flag every headless Codex launch runs with.
const BYPASS: &str = "--dangerously-bypass-approvals-and-sandbox";

/// Bare flags both `codex exec` and `codex exec resume` take, the
/// launcher's own included (it strips them in any position). Anything
/// only one form takes would break the other turn, so it is left off.
const KEEP_FLAGS: &[&str] = &[
    "--strict-config",
    "--ignore-user-config",
    "--ignore-rules",
    "--dangerously-enable-internet-mode",
    "--secure-internet-mode",
    "--dangerously-disable-linux-sandbox",
    "--meta-sensitive-mode",
    "--meta-jail-audit-mode",
];
/// Options taking one value that both exec forms take and that may repeat.
const KEEP_VALUED: &[&str] = &[
    "--enable",
    "--disable",
    "--cyber-access-program",
    "--with-proxy",
    "--meta-agent-role",
    "--startup-context-mode",
    "--meta-force-enable-features",
    "--meta-tag",
    "--add-mcp-tools",
];
/// Known options with a value that this transport leaves off, named so
/// their value never survives as a stray positional.
const DROP_VALUED: &[&str] = &[
    "-s",
    "--sandbox",
    "-a",
    "--ask-for-approval",
    "-C",
    "--cd",
    "--add-dir",
    "-p",
    "--profile",
    "--color",
    "--local-provider",
    "-i",
    "--image",
    "--output-schema",
    "-o",
    "--output-last-message",
    "--env",
    "--remote",
    "--remote-auth-token-env",
    "--thread-source",
    "--meta-add-writable-dir",
];

fn line(value: Value) -> String {
    let mut text = value.to_string();
    text.push('\n');
    text
}

fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// One typed failure, as far as exec's wire goes: a message and no kind,
/// status or retry verdict, so the class stays `failed` and the rest
/// stays absent rather than guessed.
fn failure(message: &str) -> TurnFailure {
    TurnFailure {
        class: "failed".to_owned(),
        kind: None,
        message: events::excerpt(&claude::mask_secrets(message), 1000),
        retryable: None,
        http_status: None,
        quota: None,
        request_denied: None,
    }
}

/// What one relay launch runs: the model, the arguments both exec forms
/// take, and what the operator arguments asked for that they don't.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExecLaunch {
    /// Model from `--model` or `-m`, the last one given.
    pub model: Option<String>,
    /// Arguments after `codex exec` or `codex exec resume <thread>`.
    pub arguments: Vec<String>,
    /// Operator arguments left off, as given.
    pub dropped: Vec<String>,
}

/// The `-c` keys agentctl itself renders for a Codex launch: one
/// `mcp_servers.<name>.enabled=false` per server under `no_mcp_servers`,
/// and `allow_login_shell=false` where the project needs it. A raw `-c`
/// can't reach a launch beside a structured model or effort, so anything
/// else here was hand-edited in and stays off.
fn rendered_config(value: &str) -> bool {
    value == "allow_login_shell=false"
        || (value.starts_with("mcp_servers.") && value.ends_with(".enabled=false"))
}

/// One operator argument split into its option name and any value it
/// carries itself. Codex's short valued options take an attached value
/// (`-aon-request`, `-capproval_policy=…`), and judging a launch
/// without that spelling let an approval option slip past the refusals
/// into the dropped bucket; the launch builder and the validator share
/// this split so they can't disagree about what an argument is.
fn split_argument(argument: &str) -> (&str, Option<String>) {
    const SHORT_VALUED: &[&str] = &["-m", "-c", "-s", "-a", "-C", "-p", "-i", "-o"];
    if argument.len() > 2
        && argument.as_bytes()[0] == b'-'
        && argument.as_bytes()[1].is_ascii_alphabetic()
        && SHORT_VALUED.contains(&&argument[..2])
    {
        let value = argument[2..].strip_prefix('=').unwrap_or(&argument[2..]);
        return (&argument[..2], Some(value.to_owned()));
    }
    match argument.split_once('=') {
        Some((name, value)) if name.starts_with('-') => (name, Some(value.to_owned())),
        _ => (argument, None),
    }
}

/// Whether the launch these arguments render to carries the permission
/// bypass. The raw vector can't answer that: `--color --yolo` names the
/// flag while the launch builder consumes it as `--color`'s value, so
/// every bypass check judges the rendered exec instead.
pub(crate) fn rendered_bypass(arguments: &[String]) -> bool {
    exec_launch(arguments)
        .arguments
        .iter()
        .any(|argument| argument == BYPASS)
}

/// Build the exec launch for operator `arguments`.
///
/// Only what `codex exec` and `codex exec resume` both take survives:
/// `exec resume` exits 2 for `-s`, `-C`, `--add-dir`, `-p`, `--color`,
/// `--oss` and `--approve-for-me`, and `exec` itself refuses the
/// interactive spellings an interactive profile can carry
/// (`--no-alt-screen`, `--no-daemon`, `--search`). The declared
/// `--effort` leaves the vector because the relay sends it per turn, and
/// agentctl's own `-c` pairs pass through so a no-MCP or non-login-shell
/// policy isn't silently dropped.
#[must_use]
pub fn exec_launch(arguments: &[String]) -> ExecLaunch {
    let mut launch = ExecLaunch::default();
    let mut kept: Vec<String> = Vec::new();
    let mut bypass = false;
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        index += 1;
        if argument == "--" {
            // Everything after the terminator is a positional, never an
            // option: `-- --yolo` carries no bypass.
            launch
                .dropped
                .extend(arguments[index - 1..].iter().cloned());
            break;
        }
        let (name, inline) = split_argument(argument);
        let valued = matches!(
            name,
            "--model" | "-m" | "--effort" | "--reasoning-effort" | "-c" | "--config"
        ) || KEEP_VALUED.contains(&name)
            || DROP_VALUED.contains(&name);
        if valued {
            let value = match inline {
                Some(value) => Some(value),
                None if index < arguments.len() => {
                    index += 1;
                    Some(arguments[index - 1].clone())
                }
                None => None,
            };
            let Some(value) = value else {
                launch.dropped.push(argument.clone());
                continue;
            };
            match name {
                "--model" | "-m" => launch.model = Some(value),
                // The effort travels per turn; a rendered
                // `-c model_reasoning_effort=` is the same declaration
                // in Codex's spelling and must not ride along twice.
                "--effort" | "--reasoning-effort" => {
                    if name != "--effort" {
                        launch.dropped.push(format!("{name} {value}"));
                    }
                }
                "-c" | "--config" if rendered_config(&value) => {
                    if !kept
                        .windows(2)
                        .any(|pair| pair[0] == "-c" && pair[1] == value)
                    {
                        kept.push("-c".to_owned());
                        kept.push(value);
                    }
                }
                "-c" | "--config" if value.starts_with("model_reasoning_effort=") => {}
                name if KEEP_VALUED.contains(&name) => {
                    if !kept
                        .windows(2)
                        .any(|pair| pair[0] == name && pair[1] == value)
                    {
                        kept.push(name.to_owned());
                        kept.push(value);
                    }
                }
                _ => launch.dropped.push(format!("{name} {value}")),
            }
            continue;
        }
        if inline.is_some() {
            launch.dropped.push(argument.clone());
            continue;
        }
        match name {
            BYPASS | "--yolo" => bypass = true,
            name if KEEP_FLAGS.contains(&name) => {
                if !kept.iter().any(|kept| kept == name) {
                    kept.push(name.to_owned());
                }
            }
            _ => {
                let mut dropped = argument.clone();
                if argument.starts_with('-')
                    && index < arguments.len()
                    && !arguments[index].starts_with('-')
                {
                    dropped.push(' ');
                    dropped.push_str(&arguments[index]);
                    index += 1;
                }
                launch.dropped.push(dropped);
            }
        }
    }
    if bypass {
        launch.arguments.push(BYPASS.to_owned());
    }
    launch.arguments.extend(kept);
    launch
}

/// The argv after the Codex binary for one turn: a fresh `exec`, or
/// `exec resume <thread>` with the thread right after `resume`, which is
/// the spelling the session-writer census reads. The prompt itself reads
/// from stdin (`-`), so no queue text rides a command line.
#[must_use]
pub fn exec_arguments(
    thread: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    arguments: &[String],
) -> Vec<String> {
    let mut argv = vec!["exec".to_owned()];
    if let Some(thread) = thread {
        argv.push("resume".to_owned());
        argv.push(thread.to_owned());
    }
    argv.push("--json".to_owned());
    argv.push("--skip-git-repo-check".to_owned());
    if let Some(model) = model {
        argv.push("-m".to_owned());
        argv.push(model.to_owned());
    }
    if let Some(effort) = effort {
        argv.push("-c".to_owned());
        argv.push(format!(
            "model_reasoning_effort={}",
            serde_json::to_string(effort).expect("a string serializes")
        ));
    }
    argv.extend(arguments.iter().cloned());
    argv.push("-".to_owned());
    argv
}

/// Codex as a [`HarnessAdapter`], speaking the relay's lines. The adapter
/// remembers whether the recorded session is still pending — a placeholder
/// agentctl minted, not a thread Codex has — because only a real thread
/// may be resumed, and a transcript that happens to be missing must never
/// turn one back into a fresh lane.
#[derive(Debug, Default)]
pub struct CodexHarness {
    pending: AtomicBool,
    /// A version drift is one warning a launch, however many turns
    /// repeat the same init.
    version_reported: AtomicBool,
}

impl CodexHarness {
    /// A harness whose recorded session may still be pending.
    #[must_use]
    pub fn new(pending: bool) -> Self {
        Self {
            pending: AtomicBool::new(pending),
            version_reported: AtomicBool::new(false),
        }
    }
}

impl HarnessAdapter for CodexHarness {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn capabilities(&self) -> Value {
        json!({
            "schema": "agentctl-harness-capabilities/v1",
            "harness": "codex",
            "tested_harness_version": TESTED_VERSION,
            "transport": "exec",
            "transports": {
                "exec": "codex exec --json per turn, codex exec resume after the first",
            },
            "persistent": false,
            "mid_turn_input": false,
            "input_lifecycle": "by-caller-id",
            "receiver_record": "rollout-prompt",
            "interrupt": true,
            "cancel_queued": false,
            "compact": "prompt",
            "resume": "thread-id",
            "self_started_turns": false,
            "send_boundary": "acceptance",
            "settle_on": "started",
            "streams_text": "per-message",
            "tool_events": true,
            // Exec has no approval wire: the launch requires the bypass
            // flag and approvals-on refuses by name, so no prompt can wait.
            "approvals": false,
            "user_input": false,
        })
    }

    fn default_binary(&self) -> &'static str {
        "codex"
    }

    fn launch_arguments(
        &self,
        _resume: bool,
        session: &str,
        arguments: &[String],
        _approvals: bool,
    ) -> Vec<String> {
        // The wrapper's harness process is the relay; it takes the
        // recorded session, whether that session is still pending, the
        // model and the arguments both exec forms take. `resume` — a
        // transcript standing where the wrapper looked — decides nothing
        // here: a pending session has no thread to resume, and a real
        // thread is resumed whether or not its rollout was found, so a
        // moved `CODEX_HOME` fails by name instead of starting over.
        let launch = exec_launch(arguments);
        let mut argv = vec!["--session".to_owned(), session.to_owned()];
        if self.pending.load(Ordering::SeqCst) {
            argv.push("--pending-session".to_owned());
        }
        if let Some(model) = launch.model {
            argv.push("--model".to_owned());
            argv.push(model);
        }
        if !launch.arguments.is_empty() {
            argv.push("--".to_owned());
            argv.extend(launch.arguments);
        }
        argv
    }

    fn launch_warnings(&self, arguments: &[String]) -> Vec<String> {
        let dropped = exec_launch(arguments).dropped;
        if dropped.is_empty() {
            return Vec::new();
        }
        vec![format!(
            "codex exec and codex exec resume don't both take {}; left off each turn (the declared --effort travels per turn)",
            dropped.join(", ")
        )]
    }

    fn needs_init_before_input(&self) -> bool {
        // A pending lane learns its thread from the first turn itself,
        // so waiting for an init would wait forever.
        false
    }

    fn init_begins_turn(&self) -> bool {
        false
    }

    fn adopts_discovered_session(&self) -> bool {
        true
    }

    fn takes_mid_turn_input(&self) -> bool {
        false
    }

    fn session_is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    fn note_discovered_session(&self) {
        // Only the wrapper calls this, once it holds the real thread in
        // memory: `parse` clearing the flag on its own left a failed
        // record write launching the placeholder as a resume.
        self.pending.store(false, Ordering::SeqCst);
    }

    fn ack_deadline(&self) -> Option<std::time::Duration> {
        // Every turn is a fresh Codex launch, and a launcher doing its
        // own setup on a loaded host can take minutes to reach
        // `turn.started`. The relay acknowledges the one input an idle
        // lane hands it as queued at once; this bounds only how
        // long it may then take to
        // start it, and a turn that is genuinely starting must not be
        // filed as possibly submitted under it.
        Some(std::time::Duration::from_secs(600))
    }

    fn new_input_id(&self) -> std::io::Result<String> {
        claude::random_uuid()
    }

    fn input_line(&self, uuid: &str, text: &str, _session: &str, effort: Option<&str>) -> String {
        line(json!({"relay": "turn", "id": uuid, "text": text, "effort": effort}))
    }

    fn parse(&self, value: &Value) -> Vec<Signal> {
        let id = text_of(value, "id");
        match value["codex_relay"].as_str() {
            Some("init") => {
                let session = text_of(value, "session");
                if session.is_empty() {
                    return Vec::new();
                }
                // The version the relay probed from the binary it runs,
                // never the tested one dressed as the running one: a
                // drift the wrapper can't see is a check that can't fire.
                let version = text_of(value, "version");
                let mut signals = Vec::new();
                if !version.is_empty()
                    && version != TESTED_VERSION
                    && !self.version_reported.swap(true, Ordering::SeqCst)
                {
                    signals.push(Signal::VersionMismatch {
                        expected: TESTED_VERSION.to_owned(),
                        actual: version.clone(),
                    });
                }
                signals.push(Signal::Init {
                    version,
                    model: text_of(value, "model"),
                    permission_mode: "bypass".to_owned(),
                    session,
                    tools: 0,
                });
                signals
            }
            Some("queued") if !id.is_empty() => vec![Signal::Input {
                uuid: id,
                state: InputState::Queued,
            }],
            Some("started") if !id.is_empty() => vec![Signal::Input {
                uuid: id,
                state: InputState::Started,
            }],
            Some("text") => {
                let text = text_of(value, "text");
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![Signal::Text(text)]
                }
            }
            Some("notice") => vec![Signal::SessionConfigFailed {
                setting: "codex".to_owned(),
                message: events::excerpt(&claude::mask_secrets(&text_of(value, "message")), 1000),
            }],
            Some("tool_started") => {
                let tool = text_of(value, "tool");
                let command = text_of(value, "command");
                vec![Signal::ToolStarted {
                    id,
                    summary: events::excerpt(
                        &claude::mask_secrets(&text_of(value, "summary")),
                        events::SUMMARY_BYTES,
                    ),
                    reply: (!command.is_empty())
                        .then(|| super::reply::detect(&command))
                        .flatten(),
                    tool,
                }]
            }
            Some("tool_completed") => {
                let output = text_of(value, "output");
                let (preview, lines) = claude::output_preview(&output, claude::PREVIEW_LINES);
                vec![Signal::ToolCompleted {
                    id,
                    ok: value["ok"] != false,
                    bytes: output.len(),
                    preview,
                    lines,
                    denial: None,
                }]
            }
            Some("completed") => {
                let terminal = text_of(value, "terminal");
                let turn_id = Some(id).filter(|id| !id.is_empty());
                let mut signals = Vec::new();
                if terminal == "cancelled" {
                    if let Some(turn) = &turn_id {
                        signals.push(Signal::Input {
                            uuid: turn.clone(),
                            state: InputState::Cancelled,
                        });
                    }
                }
                let reason = text_of(value, "reason");
                signals.push(Signal::Result {
                    turn_id,
                    subtype: match terminal.as_str() {
                        "completed" => "success".to_owned(),
                        "cancelled" => "error_during_execution".to_owned(),
                        _ => "error".to_owned(),
                    },
                    duration_ms: value.get("duration_ms").and_then(Value::as_u64),
                    usage: value.get("usage").cloned().unwrap_or(json!({})),
                    cost_usd: None,
                    denials: Vec::new(),
                    failure: (terminal != "completed" && terminal != "cancelled").then(|| {
                        failure(if reason.is_empty() {
                            "the Codex turn failed"
                        } else {
                            &reason
                        })
                    }),
                });
                signals
            }
            Some("control") => vec![Signal::ControlResponse {
                request_id: id,
                body: json!({}),
                error: value
                    .get("error")
                    .and_then(Value::as_str)
                    .map(|error| json!({"message": error})),
            }],
            _ => Vec::new(),
        }
    }

    fn interrupt_line(&self, request_id: &str, _session: &str, _turn: Option<&str>) -> String {
        // The relay ends the running exec's process group.
        line(json!({"relay": "interrupt", "id": request_id}))
    }

    fn control_error_line(&self, request_id: &str, error: &str) -> String {
        // The relay sends no control requests of its own; this only
        // answers a shape that shouldn't arrive, in the relay's own words.
        line(json!({"relay": "error", "id": request_id, "error": error}))
    }

    fn permission_answer_line(
        &self,
        _request_id: &str,
        _allow: bool,
        _input: &Value,
        _message: &str,
        _requirement: Option<&Value>,
        _choices: &[claude::ApprovalChoice],
        _session: &str,
        _control_id: &str,
    ) -> Option<(String, bool)> {
        None // This harness never asks the wrapper, so no answer can be built.
    }

    fn asks_wrapper(&self, _arguments: &[String], _approvals: bool) -> bool {
        false
    }

    fn mask_secrets(&self, text: &str) -> String {
        claude::mask_secrets(text)
    }

    fn denial_text(&self, text: &str) -> String {
        claude::denial_text(text)
    }

    fn config_directory(&self) -> Option<PathBuf> {
        self.config_directory_in(&[], &[])
    }

    fn config_directory_in(&self, environment: &[String], unset_env: &[String]) -> Option<PathBuf> {
        if let Some(home) = effective_env_os("CODEX_HOME", environment, unset_env) {
            return Some(PathBuf::from(home));
        }
        effective_env_os("HOME", environment, unset_env)
            .map(|home| PathBuf::from(home).join(".codex"))
    }

    fn transcript_path(&self, _cwd: &Path, session: &str, config: &Path) -> PathBuf {
        rollout_path(config, session)
    }

    fn transcript_received(&self, _transcript: &Path, _uuid: &str) -> bool {
        // A rollout records the prompt, never the caller's input id.
        false
    }

    fn transcript_received_for(&self, transcript: &Path, uuid: &str, text: &str) -> bool {
        self.transcript_verdict(transcript, uuid, text, None) == TranscriptVerdict::Received
    }

    fn transcript_proves_absent(&self, transcript: &Path, uuid: &str, text: &str) -> bool {
        self.transcript_verdict(transcript, uuid, text, None) == TranscriptVerdict::Absent
    }

    fn transcript_verdict(
        &self,
        transcript: &Path,
        _uuid: &str,
        text: &str,
        _written_at: Option<f64>,
    ) -> TranscriptVerdict {
        rollout_verdict(transcript, text)
    }

    fn preview_lines(&self) -> usize {
        claude::PREVIEW_LINES
    }

    fn valid_session_id(&self, session: &str) -> bool {
        claude::is_uuid(session)
    }

    fn validate_arguments(&self, arguments: &[String]) -> Result<(), String> {
        validate_arguments(arguments)
    }
}

/// Refuse operator arguments this transport can't run honestly.
///
/// Approvals-on is the centre of it. Exec has no approval wire, so a
/// launch that asks Codex to prompt — or that trusts a folder to make
/// the prompts go away — refuses by name instead of parking a turn or
/// persisting trust nobody granted. The rest is what the relay owns:
/// the session, the working directory, and a persisted local thread.
fn validate_arguments(arguments: &[String]) -> Result<(), String> {
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        index += 1;
        let (name, inline) = split_argument(argument);
        let approvals = |what: &str| {
            format!(
                "{what:?} turns approvals on, and a headless Codex takes no approvals (#1233 headless-codex): codex exec has no approval wire, so the launch runs on {BYPASS} and nothing may ask beside it. Remove it, or run the lane in a pane"
            )
        };
        match name {
            "--trust" | "--dangerously-bypass-hook-trust" => {
                return Err(format!(
                    "{name:?} isn't a headless Codex option (#1233 headless-codex): agentctl never trusts a folder on a lane's behalf, since --trust persists that trust for future chats. Codex may ignore project configuration and hooks in a directory nobody trusted; trust it yourself in a pane if the lane needs them"
                ));
            }
            "-a" | "--ask-for-approval" | "--approve-for-me" | "-s" | "--sandbox" => {
                return Err(approvals(name));
            }
            name if name.starts_with("--permission") => return Err(approvals(name)),
            "-c" | "--config" => {
                let value = match inline {
                    Some(value) => Some(value),
                    None if index < arguments.len() => {
                        index += 1;
                        Some(arguments[index - 1].clone())
                    }
                    None => None,
                };
                if let Some(value) = value {
                    let key = value.split_once('=').map_or(value.as_str(), |(key, _)| key);
                    if matches!(
                        key,
                        "approval_policy" | "sandbox_mode" | "approvals_reviewer"
                    ) || key.starts_with("sandbox_workspace_write")
                    {
                        return Err(approvals(&format!("-c {key}")));
                    }
                    if key.starts_with("projects.") && key.ends_with(".trust_level") {
                        return Err(format!(
                            "{:?} isn't a headless Codex option (#1233 headless-codex): agentctl never trusts a folder on a lane's behalf",
                            format!("-c {key}")
                        ));
                    }
                }
                continue;
            }
            "--ephemeral" => {
                return Err(
                    "\"--ephemeral\" isn't a headless Codex option: the relay resumes the recorded thread on every later turn, and an ephemeral thread leaves nothing to resume"
                        .to_owned(),
                );
            }
            "--remote" | "--cloud" | "--worktree" | "--last" | "--all" | "-C" | "--cd" | "--" => {
                return Err(format!(
                    "{name:?} is the wrapper's to set: a headless Codex runs codex exec in the directory its record names, on the thread its record names, so remove it from the harness arguments"
                ));
            }
            "exec" | "resume" | "fork" | "review" if !argument.starts_with('-') => {
                return Err(format!(
                    "{name:?} is the relay's to choose: it runs codex exec for the first turn and codex exec resume after that, so remove it from the harness arguments"
                ));
            }
            _ => {}
        }
        // Step over a known option's value, so a value that reads as a
        // refused word can't refuse the launch that carries it.
        if inline.is_none()
            && (matches!(name, "--model" | "-m" | "--effort" | "--reasoning-effort")
                || KEEP_VALUED.contains(&name)
                || DROP_VALUED.contains(&name))
            && index < arguments.len()
        {
            index += 1;
        }
    }
    Ok(())
}

/// The rollout of `session` under `config`, when exactly one stands.
///
/// Rollouts live at `sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl`.
/// Only canonical dated directories count, none of them a link, and
/// there's no day cap: an old lane still has to resume, which is why the
/// interactive lookup's 60 days don't apply here. The same thread under
/// several days is ambiguous and proves nothing, rather than letting
/// directory order pick the resume proof.
fn rollout_path(config: &Path, session: &str) -> PathBuf {
    let root = config.join("sessions");
    if !session.is_empty() && !session.contains(['/', '\\']) && session != "." && session != ".." {
        let real_dir = |path: &Path| {
            std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
        };
        let dated = |path: &Path, width: usize, range: std::ops::RangeInclusive<u32>| {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|entry| {
                            entry
                                .file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| {
                                    name.len() == width
                                        && name.bytes().all(|byte| byte.is_ascii_digit())
                                        && name.parse::<u32>().is_ok_and(|n| range.contains(&n))
                                })
                                && real_dir(entry)
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort();
            entries
        };
        let suffix = format!("-{session}.jsonl");
        let mut found = Vec::new();
        if real_dir(&root) {
            for year in dated(&root, 4, 1000..=9999) {
                for month in dated(&year, 2, 1..=12) {
                    for day in dated(&month, 2, 1..=31) {
                        if let Ok(entries) = std::fs::read_dir(&day) {
                            for entry in entries.flatten() {
                                let path = entry.path();
                                if path.file_name().and_then(|name| name.to_str()).is_some_and(
                                    |name| name.starts_with("rollout-") && name.ends_with(&suffix),
                                ) && std::fs::symlink_metadata(&path)
                                    .is_ok_and(|meta| meta.file_type().is_file())
                                {
                                    found.push(path);
                                }
                            }
                        }
                    }
                }
            }
        }
        if found.len() == 1 {
            return found.pop().expect("one rollout");
        }
    }
    root.join(format!("rollout-{session}.jsonl"))
}

/// The prompt one rollout record carries, and which of Codex's two
/// records it is. A taken prompt leaves both a `response_item` user
/// message and an `event_msg` `user_message`, so the kinds are counted
/// apart: together they'd make every prompt look duplicated.
fn rollout_prompt(record: &Value) -> Option<(bool, String)> {
    let payload = &record["payload"];
    match (record["type"].as_str(), payload["type"].as_str()) {
        (Some("event_msg"), Some("user_message")) => payload["message"]
            .as_str()
            .map(|text| (true, text.to_owned())),
        (Some("response_item"), Some("message")) if payload["role"] == "user" => {
            let texts: Vec<&str> = payload["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|block| matches!(block["type"].as_str(), Some("input_text" | "text")))
                .filter_map(|block| block["text"].as_str())
                .collect();
            (!texts.is_empty()).then(|| (false, texts.join("\n")))
        }
        _ => None,
    }
}

/// Received or unknown for one prompt, in one rollout read (#2668).
/// Exactly one matching intake proves receipt; nothing here proves
/// absence. The live smoke's rollout held `task_started` and
/// `turn_aborted` with no `user_message` at all, so a turn Codex really
/// started can leave a readable rollout without its prompt, and a proof
/// that isn't a proof mustn't replay anything. Absence waits until a
/// live completed turn shows when Codex actually writes the prompt.
/// A repeated prompt, a torn record still carrying it, and a rollout
/// that can't be read are unknown the same way.
fn rollout_verdict(transcript: &Path, text: &str) -> TranscriptVerdict {
    let wanted = text.trim();
    if wanted.is_empty() {
        return TranscriptVerdict::Unknown;
    }
    let Ok(rollout) = std::fs::read_to_string(transcript) else {
        return TranscriptVerdict::Unknown;
    };
    let escaped = serde_json::to_string(wanted).unwrap_or_default();
    let escaped_inner = escaped
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or_default();
    let mut events = 0usize;
    let mut messages = 0usize;
    let mut torn = false;
    for row in rollout.lines() {
        match serde_json::from_str::<Value>(row) {
            Ok(record) => {
                if let Some((event, prompt)) = rollout_prompt(&record) {
                    if prompt.trim() == wanted {
                        if event {
                            events += 1;
                        } else {
                            messages += 1;
                        }
                    }
                }
            }
            Err(_) => {
                if row.contains(wanted)
                    || (!escaped_inner.is_empty() && row.contains(escaped_inner))
                {
                    torn = true;
                }
            }
        }
    }
    if events > 1 || messages > 1 || torn {
        TranscriptVerdict::Unknown
    } else if events == 1 || messages == 1 {
        TranscriptVerdict::Received
    } else {
        TranscriptVerdict::Unknown
    }
}

/// Usage in the event log's terms. Codex's `input_tokens` already
/// includes the cached ones, so the cached count comes out of it rather
/// than standing beside it twice.
fn usage(value: &Value) -> Value {
    let count = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    let cached = count("cached_input_tokens");
    let mut usage = json!({
        "input_tokens": count("input_tokens").saturating_sub(cached),
        "output_tokens": count("output_tokens"),
        "cache_read_input_tokens": cached,
        "cache_creation_input_tokens": count("cache_write_input_tokens"),
    });
    if let Some(reasoning) = value.get("reasoning_output_tokens").and_then(Value::as_u64) {
        usage["reasoning_output_tokens"] = json!(reasoning);
    }
    usage
}

/// What one exec turn has said so far, which is what its exit is judged
/// against: a terminal event wins, an `error` never settles a turn on
/// its own (Codex repeats reconnect errors before `turn.failed`), and a
/// process that ends saying nothing is named by its stderr or its status.
#[derive(Debug, Default)]
struct Turn {
    id: String,
    started: bool,
    terminal: Option<String>,
    usage: Value,
    reason: String,
    last_error: String,
    /// The turn named a thread this lane doesn't own. The relay ends
    /// the exec at once and the turn fails with this reason, whatever
    /// the wrong thread goes on to say.
    fatal: Option<String>,
}

impl Turn {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            usage: json!({}),
            ..Self::default()
        }
    }

    /// The relay lines one Codex JSONL event becomes, recording the
    /// thread in `thread` as soon as Codex names it. An established
    /// thread is never overwritten: `thread.started` naming another
    /// one fails the turn, because the record would refuse it anyway
    /// while the lane kept running on a conversation nobody recorded.
    fn translate(
        &mut self,
        event: &Value,
        model: Option<&str>,
        version: &str,
        thread: &mut Option<String>,
    ) -> Vec<Value> {
        if self.fatal.is_some() {
            return Vec::new();
        }
        match event["type"].as_str() {
            Some("thread.started") => {
                let named = text_of(event, "thread_id");
                if named.is_empty() {
                    return Vec::new();
                }
                if let Some(held) = thread.as_deref() {
                    if held != named {
                        self.fatal = Some(format!(
                            "codex exec started thread {named}, not this lane's thread {held}; the turn was ended rather than run on a conversation the record doesn't name"
                        ));
                        return Vec::new();
                    }
                }
                *thread = Some(named.clone());
                vec![json!({"codex_relay": "init", "session": named,
                            "model": model.unwrap_or_default(), "version": version})]
            }
            Some("turn.started") if !self.started => {
                self.started = true;
                vec![json!({"codex_relay": "started", "id": self.id})]
            }
            Some("turn.completed") => {
                self.terminal = Some("completed".to_owned());
                if event.get("usage").is_some_and(Value::is_object) {
                    self.usage = usage(&event["usage"]);
                }
                Vec::new()
            }
            Some("turn.failed") => {
                self.terminal = Some("failed".to_owned());
                let message = text_of(&event["error"], "message");
                self.reason = if message.is_empty() {
                    self.last_error.clone()
                } else {
                    message
                };
                Vec::new()
            }
            Some("error") => {
                let message = text_of(event, "message");
                if !message.is_empty() {
                    self.last_error = message;
                }
                Vec::new()
            }
            Some("item.started") => item_started(&event["item"]).into_iter().collect(),
            Some("item.completed") => item_completed(&event["item"]),
            _ => Vec::new(),
        }
    }

    /// The lines that settle the turn once its process has ended.
    fn finish(
        &mut self,
        interrupted: bool,
        status: Option<std::process::ExitStatus>,
        stderr: &str,
        duration_ms: u64,
    ) -> Vec<Value> {
        let mut lines = Vec::new();
        if let Some(fatal) = self.fatal.clone() {
            self.terminal = Some("failed".to_owned());
            self.reason = fatal;
        } else if interrupted {
            self.terminal = Some("cancelled".to_owned());
            self.reason = String::new();
        }
        let terminal = self.terminal.clone().unwrap_or_else(|| {
            if self.reason.is_empty() {
                let tail = stderr_tail(stderr);
                self.reason = if !self.last_error.is_empty() {
                    self.last_error.clone()
                } else if !tail.is_empty() {
                    tail
                } else {
                    match status {
                        Some(status) => format!("codex exec ended {status} without a turn event"),
                        None => "codex exec ended without a turn event".to_owned(),
                    }
                };
            }
            "failed".to_owned()
        });
        // A turn Codex completed or the owner interrupted was taken,
        // whatever its stream said; a turn that failed before it started
        // stays unstarted, so the wrapper files it with its real reason.
        if !self.started && terminal != "failed" {
            self.started = true;
            lines.push(json!({"codex_relay": "started", "id": self.id}));
        }
        lines.push(json!({
            "codex_relay": "completed", "id": self.id, "terminal": terminal,
            "duration_ms": duration_ms, "usage": self.usage, "reason": self.reason,
        }));
        lines
    }
}

/// The last useful stderr lines of one exec, its launcher banner left
/// out: every turn repeats that banner, and it explains no failure.
fn stderr_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|row| {
            !row.is_empty()
                && !row.starts_with("Codex CLI at ")
                && !row.starts_with("Using AI Gateway")
                && !row.starts_with("META_CODEX_AI_GATEWAY:")
                && !row.contains("Failed to mount .arcrc")
        })
        .collect();
    let start = lines.len().saturating_sub(4);
    events::excerpt(&lines[start..].join("\n"), 1000)
}

/// The tool a Codex item names, and the shell command behind it where
/// there is one (which is how a chat reply is recognised).
fn item_tool(item: &Value) -> Option<(String, String, String)> {
    match item["type"].as_str()? {
        "command_execution" => {
            let command = text_of(item, "command");
            Some(("Bash".to_owned(), command.clone(), command))
        }
        "file_change" => {
            let paths: Vec<String> = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|change| text_of(change, "path"))
                .filter(|path| !path.is_empty())
                .collect();
            Some(("Edit".to_owned(), paths.join(", "), String::new()))
        }
        "mcp_tool_call" => {
            let server = text_of(item, "server");
            let tool = text_of(item, "tool");
            let name = if server.is_empty() {
                tool
            } else {
                format!("{server}.{tool}")
            };
            let arguments = item
                .get("arguments")
                .map(ToString::to_string)
                .unwrap_or_default();
            Some((name, arguments, String::new()))
        }
        "web_search" => Some((
            "WebSearch".to_owned(),
            text_of(item, "query"),
            String::new(),
        )),
        _ => None,
    }
}

fn item_started(item: &Value) -> Option<Value> {
    let (tool, summary, command) = item_tool(item)?;
    let id = text_of(item, "id");
    (!id.is_empty()).then(|| {
        json!({"codex_relay": "tool_started", "id": id, "tool": tool,
               "summary": summary, "command": command})
    })
}

fn item_completed(item: &Value) -> Vec<Value> {
    match item["type"].as_str() {
        Some("agent_message") => {
            let text = text_of(item, "text");
            if text.is_empty() {
                Vec::new()
            } else {
                vec![json!({"codex_relay": "text", "text": text})]
            }
        }
        Some("error") => {
            // A completed error item is Codex remarking on its own setup
            // (an unknown model's metadata, in the run this was checked
            // against), not the turn failing: `turn.failed` says that.
            let message = text_of(item, "message");
            if message.is_empty() {
                Vec::new()
            } else {
                vec![json!({"codex_relay": "notice", "message": message})]
            }
        }
        _ => {
            let Some(_) = item_tool(item) else {
                return Vec::new();
            };
            let id = text_of(item, "id");
            if id.is_empty() {
                return Vec::new();
            }
            let output = ["aggregated_output", "output", "result", "error"]
                .iter()
                .find_map(|key| match item.get(key) {
                    Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
                    Some(value) if !value.is_null() && *key != "error" => Some(value.to_string()),
                    _ => None,
                })
                .unwrap_or_default();
            let ok = item["status"].as_str() != Some("failed")
                && item
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .is_none_or(|code| code == 0)
                && item.get("error").is_none_or(Value::is_null);
            vec![json!({"codex_relay": "tool_completed", "id": id, "ok": ok,
                        "output": output})]
        }
    }
}

/// How long a `codex exec` group gets after SIGTERM before the relay
/// SIGKILLs it. Strictly shorter than the grace the wrapper gives a
/// harness group, with room to spare: a relaunch and a dropping
/// wrapper close the relay's stdin and terminate its group at once,
/// so at equal graces the relay's SIGKILL raced the wrapper's and
/// won only by the wrapper's polling overshoot. A hot host delaying
/// the signal thread past that would leave parent-death to kill the
/// exec's leader alone, with its tool children still writing.
const EXEC_TERM_GRACE: Duration = Duration::from_secs(2);
const _: () = assert!(
    EXEC_TERM_GRACE.as_secs() + 2 <= super::wrapper::HARNESS_TERM_GRACE.as_secs(),
    "the relay must keep a real margin inside the wrapper's grace"
);

/// The exec the relay is running, with the turn it belongs to and
/// whether an interrupt asked for its end. One record under one lock,
/// so a signal landing just as a turn ends can't mark the next turn
/// cancelled or kill a stale group.
struct RunningExec {
    pid: u32,
    turn: String,
    interrupted: bool,
}

/// What the relay's reader, signal thread and turn loop share.
#[derive(Default)]
struct RelayState {
    running: Option<RunningExec>,
    /// The wrapper's stdin closed, or a signal asked the relay to
    /// stop: no new exec starts, and one registering late is ended
    /// at registration.
    closed: bool,
    /// The turn loop claimed an exec spawn and hasn't registered or
    /// failed it yet. A stop signal landing in that window used to
    /// find nothing running and exit at once, which left the
    /// spawning exec to parent-death alone — its leader, and not
    /// any tool child it had already made.
    spawning: bool,
    /// The process groups the relay has asked to end and hasn't yet
    /// seen gone, by leader pid, each with the instant its SIGKILL
    /// falls due. A group leaves this map only when the group
    /// itself is gone, never when its leader is: a leader
    /// that obeys SIGTERM while a tool child ignores it — and has
    /// closed the pipes, so nothing holds the turn loop back from
    /// reaping the leader — is the ordinary shape of an orphan, and
    /// keying the SIGKILL to the running slot cancelled the kill
    /// exactly there (#1233 headless-codex review, driven through
    /// the real relay). The turn loop doesn't settle a turn, and a
    /// stop signal doesn't leave, while a group they ended still
    /// stands here. The deadline rides with the group rather than
    /// with the thread that first asked, because a later ask can
    /// carry less time than the first and must be able to bring
    /// the kill forward even once the running slot is empty.
    ending: BTreeMap<u32, Instant>,
}

type SharedRelayState = Arc<Mutex<RelayState>>;

fn kill_exec_group(pid: u32, signal: i32) {
    if let Ok(pid) = i32::try_from(pid) {
        // SAFETY: pid is the relay's own child, spawned in its own
        // process group below.
        unsafe {
            libc::killpg(pid, signal);
        }
    }
}

/// Whether any process is left in the exec group led by `pid`, a
/// zombie leader included: the wrapper's `group_alive` asks the
/// same question the same way, and an unreaped leader holding the
/// group open is what keeps its number from being reused under a
/// kill still on its way.
fn exec_group_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks that the group exists.
    pid > 1 && unsafe { libc::kill(-pid, 0) == 0 }
}

/// The SIGKILL half of ending one group. Group death cancels the
/// kill — a group that obeyed SIGTERM is observed gone during the
/// grace and never signalled again — and nothing else does, so the
/// leader being reaped, the turn settling or a new turn starting
/// can't call it off while a tool child that ignored SIGTERM is
/// still writing. Past the grace the group takes SIGKILL until it's
/// observed gone rather than once, because one `killpg` can miss a
/// child a member was forking as the signal landed. Any member
/// still standing keeps the group number its own, and the polls
/// are close enough that a stranger could take the number only
/// by the pid space wrapping between two of them. A member stuck
/// uninterruptible keeps the group in `ending` until the kernel lets it die, which is
/// the honest answer: the wrapper's own clock ends a relay that
/// waits past it, and leaving earlier is the orphan.
fn escalate_ending_group(state: &SharedRelayState, pid: u32) {
    loop {
        if !exec_group_alive(pid) {
            break;
        }
        // Read afresh each poll: a stop signal can bring this
        // deadline forward after the thread started, and honouring
        // only the grace the first ask carried would put the kill
        // past the wrapper's clock on a slow spawn.
        let Some(deadline) = state
            .lock()
            .ok()
            .and_then(|guard| guard.ending.get(&pid).copied())
        else {
            break;
        };
        let now = Instant::now();
        if now >= deadline {
            while exec_group_alive(pid) {
                kill_exec_group(pid, libc::SIGKILL);
                std::thread::sleep(Duration::from_millis(20));
            }
            break;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(10)));
    }
    if let Ok(mut guard) = state.lock() {
        guard.ending.remove(&pid);
    }
}

/// Wait until `pid`'s group isn't ending any more, which is to say
/// until it was seen gone or was never asked to end.
fn wait_for_ending_group(state: &SharedRelayState, pid: u32) {
    while state
        .lock()
        .is_ok_and(|guard| guard.ending.contains_key(&pid))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// End the running exec's group, when one runs, and answer its pid.
///
/// The lock stands across judging the slot, marking an interrupt,
/// the SIGTERM and recording the group as ending, so the turn that
/// gets marked is the turn that gets signalled, and a turn loop
/// reaping the leader a moment later either finds the group in
/// `ending` or had already taken the slot, in which case no
/// termination was asked for while the exec ran. An exec that
/// ignores SIGTERM doesn't hold the lane busy forever either:
/// [`escalate_ending_group`] SIGKILLs whatever's left of the group
/// after `grace`. A group already ending keeps whichever deadline
/// comes sooner rather than the first ask's, because a loop
/// registering an exec into a relay a stop signal already closed
/// carries the full grace where the signal carries only what's left
/// of its budget. `close` also bars every later exec, which is what
/// stdin close and a stop signal mean.
fn end_running_exec(
    state: &SharedRelayState,
    grace: Duration,
    interrupt: bool,
    close: bool,
) -> Option<u32> {
    let (pid, newly_ending) = {
        let mut guard = state.lock().ok()?;
        if close {
            guard.closed = true;
        }
        let running = guard.running.as_mut()?;
        if interrupt {
            running.interrupted = true;
        }
        // The slot standing means the loop hasn't reaped the
        // leader, so the group number is still this group's.
        kill_exec_group(running.pid, libc::SIGTERM);
        let pid = running.pid;
        let deadline = Instant::now() + grace;
        let newly_ending = !guard.ending.contains_key(&pid);
        guard
            .ending
            .entry(pid)
            .and_modify(|standing| *standing = (*standing).min(deadline))
            .or_insert(deadline);
        (pid, newly_ending)
    };
    if newly_ending {
        let state = Arc::clone(state);
        std::thread::spawn(move || escalate_ending_group(&state, pid));
    }
    Some(pid)
}

/// Claim the spawn of one turn's exec, unless the relay already
/// closed. The claim and the closed check share the lock, so a stop
/// signal either bars the spawn outright or finds `spawning` standing
/// and waits for the exec to register.
fn claim_spawn(state: &SharedRelayState) -> bool {
    state.lock().is_ok_and(|mut guard| {
        if guard.closed {
            false
        } else {
            guard.spawning = true;
            true
        }
    })
}

/// Give back a spawn claim whose exec never started.
fn release_spawn(state: &SharedRelayState) {
    if let Ok(mut guard) = state.lock() {
        guard.spawning = false;
    }
}

/// Register a spawned exec as the running one, answering whether the
/// relay closed while it spawned. A late registration takes its
/// SIGTERM here, under the lock, so the stop that waited for it and
/// the loop that made it agree on the group.
fn register_exec(state: &SharedRelayState, pid: u32, turn: &str) -> bool {
    state.lock().is_ok_and(|mut guard| {
        guard.running = Some(RunningExec {
            pid,
            turn: turn.to_owned(),
            interrupted: false,
        });
        guard.spawning = false;
        if guard.closed {
            kill_exec_group(pid, libc::SIGTERM);
        }
        guard.closed
    })
}

/// What a stop signal does before the relay leaves: close the relay,
/// wait for an exec caught mid-spawn to register, end the running
/// group, and leave only once every group the relay ended is gone.
///
/// The grace is a budget from the signal, not from the registration.
/// A spawn that ate most of it on a hot host gets what's left rather
/// than a fresh grace the wrapper won't wait out, because the
/// wrapper SIGKILLs this relay on its own clock whatever the relay
/// still means to do. A spawn still standing past the budget is
/// waited for anyway and then ended at once: exiting over it is the
/// orphan this exists to prevent, and parent-death only reaches the
/// leader.
fn handle_stop_signal(state: &SharedRelayState, grace: Duration) {
    let began = std::time::Instant::now();
    if let Ok(mut guard) = state.lock() {
        guard.closed = true;
    }
    while state.lock().is_ok_and(|guard| guard.spawning) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let remaining = grace.saturating_sub(began.elapsed());
    end_running_exec(state, remaining, false, true);
    // Bring every ending group inside this signal's budget, the
    // one just asked for and any the slot no longer names alike.
    // The loop can register an exec into the closed relay with the
    // full grace, reap a leader that obeyed and empty the slot all
    // before this thread gets scheduled again on a hot host, and
    // then there's nothing running for the ask above to shorten —
    // a race the hot repeats of the test below caught red-handed.
    // Nothing new can start ending after this: the relay is closed,
    // the spawn it waited for has registered or failed, and a slot
    // this thread found empty is one the loop already took.
    if let Ok(mut guard) = state.lock() {
        for deadline in guard.ending.values_mut() {
            *deadline = (*deadline).min(began + grace);
        }
    }
    // Nothing running isn't nothing ending. A stop can land after
    // an interrupt, a wrong thread or a stdin close already ended
    // the group and the loop reaped a leader that obeyed, with a
    // tool child that didn't still inside its grace; exiting on the
    // empty slot took the SIGKILL thread with the process and left
    // that child writing. There's no deadline here beyond the
    // escalations themselves, since every deadline now sits inside
    // this signal's budget, which runs well inside the wrapper's
    // grace — because a bounded wait that gave up on a group
    // still standing was the other half of the same orphan.
    while state.lock().is_ok_and(|guard| !guard.ending.is_empty()) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The version in `codex --version` output (`codex-cli 0.178.0`, with
/// the launcher's banner around it), or empty when it names none.
fn parse_version(text: &str) -> String {
    for row in text.lines() {
        let tokens: Vec<&str> = row.split_whitespace().collect();
        if let Some(index) = tokens.iter().position(|token| *token == "codex-cli") {
            if let Some(version) = tokens.get(index + 1) {
                return version
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.')
                    .to_owned();
            }
        }
    }
    text.split_whitespace()
        .find(|token| {
            token.starts_with(|c: char| c.is_ascii_digit())
                && token.contains('.')
                && token
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
        })
        .unwrap_or_default()
        .to_owned()
}

/// The running binary's own version, probed once a relay. Bounded,
/// because a launcher that hangs on `--version` mustn't hang the lane
/// with it; an unanswered probe reports no version rather than the
/// tested one.
fn probe_version(codex_bin: &str) -> String {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = match Command::new(codex_bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return String::new(),
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
    let mut text = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut text);
    }
    parse_version(&text)
}

/// The relay's persistent process (`agentctl headless-codex-exec-relay`,
/// an internal subcommand): the wrapper's harness for a Codex lane, in
/// the slot box where the lane holds one, so each exec it starts inherits
/// that box.
///
/// The wrapper writes nothing while a turn runs, so each turn
/// instruction is the one input an idle lane handed over; the relay
/// acknowledges it as queued at once and runs it. Interrupts land from
/// the reader thread, ending the running exec's process group; no exec
/// running is a refusal, not an acknowledgement. The relay also ends
/// that group itself when its stdin closes or a signal asks it to stop,
/// and each exec carries a parent-death SIGKILL as the backstop: a
/// fresh exec's argv names no thread, so the wrapper's writer census
/// couldn't find it, and an orphan writing tools beside a new relay is
/// the one outcome this transport mustn't allow.
pub fn run_exec_relay(
    session: &str,
    pending: bool,
    codex_bin: &str,
    model: Option<&str>,
    arguments: &[String],
) -> i32 {
    use std::io::Write;
    let emit = Arc::new(|value: Value| {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = writeln!(handle, "{value}");
        let _ = handle.flush();
    });
    let state: SharedRelayState = Arc::new(Mutex::new(RelayState::default()));
    // The wrapper's group kill reaches this relay alone, because each
    // exec sits in a group of its own: the signal this thread takes is
    // how a stop or relaunch reaches the exec at all. It leaves only
    // once the group is gone, SIGKILL escalation and an exec caught
    // mid-spawn included.
    if let Ok(mut signals) =
        signal_hook::iterator::Signals::new([libc::SIGTERM, libc::SIGINT, libc::SIGHUP])
    {
        let state = Arc::clone(&state);
        std::thread::spawn(move || {
            if let Some(signal) = signals.forever().next() {
                handle_stop_signal(&state, EXEC_TERM_GRACE);
                std::process::exit(128 + signal);
            }
        });
    }
    let stdin = std::io::stdin();
    relay_loop(
        std::io::BufReader::new(stdin),
        &emit,
        session,
        pending,
        codex_bin,
        model,
        arguments,
        &state,
        EXEC_TERM_GRACE,
    );
    0
}

#[allow(clippy::too_many_arguments)]
fn relay_loop(
    input: impl std::io::BufRead + Send + 'static,
    emit: &Arc<impl Fn(Value) + Send + Sync + 'static>,
    session: &str,
    pending: bool,
    codex_bin: &str,
    model: Option<&str>,
    arguments: &[String],
    state: &SharedRelayState,
    grace: Duration,
) {
    use std::io::{BufRead, Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let version = probe_version(codex_bin);
    let mut thread: Option<String> = (!pending).then(|| session.to_owned());
    if let Some(thread) = &thread {
        emit(json!({"codex_relay": "init", "session": thread,
                    "model": model.unwrap_or_default(), "version": version}));
    }
    let (sender, receiver) = mpsc::channel::<Value>();
    {
        let state = Arc::clone(state);
        let emit = Arc::clone(emit);
        std::thread::spawn(move || {
            let mut input = input;
            let mut row = String::new();
            loop {
                row.clear();
                match input.read_line(&mut row) {
                    Ok(0) | Err(_) => {
                        // The wrapper closed the relay's stdin, or died:
                        // the running exec ends with it, and nothing
                        // queued behind the close starts.
                        end_running_exec(&state, grace, false, true);
                        break;
                    }
                    Ok(_) => {}
                }
                let Ok(instruction) = serde_json::from_str::<Value>(&row) else {
                    continue;
                };
                match instruction["relay"].as_str() {
                    Some("interrupt") => {
                        let pid = end_running_exec(&state, grace, true, false);
                        let id = text_of(&instruction, "id");
                        emit(if pid.is_some() {
                            json!({"codex_relay": "control", "id": id})
                        } else {
                            json!({"codex_relay": "control", "id": id,
                                   "error": "no codex exec process is running"})
                        });
                    }
                    Some("turn") => {
                        emit(json!({"codex_relay": "queued",
                                    "id": text_of(&instruction, "id")}));
                        if sender.send(instruction).is_err() {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        });
    }

    while let Ok(instruction) = receiver.recv() {
        let id = text_of(&instruction, "id");
        let text = text_of(&instruction, "text");
        let effort = instruction["effort"].as_str().map(str::to_owned);
        let mut turn = Turn::new(&id);
        let started = std::time::Instant::now();
        if state.lock().is_ok_and(|guard| guard.closed) {
            turn.reason = "the relay's stdin closed before the turn started".to_owned();
            turn.terminal = Some("failed".to_owned());
            for value in turn.finish(false, None, "", started.elapsed().as_millis() as u64) {
                emit(value);
            }
            continue;
        }
        let mut command = Command::new(codex_bin);
        command
            .args(exec_arguments(
                thread.as_deref(),
                model,
                effort.as_deref(),
                arguments,
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.process_group(0);
        // The backstop behind the signal thread and stdin close: a
        // relay killed outright takes the exec's leader with it
        // instead of orphaning it. It reaches the leader alone,
        // which is why the signal thread waits a claimed spawn out
        // rather than leaning on this.
        let parent = std::process::id();
        // SAFETY: the closure calls only async-signal-safe libc
        // functions and reads nothing it doesn't own.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                ) != 0
                    || u32::try_from(libc::getppid()).ok() != Some(parent)
                {
                    libc::_exit(125);
                }
                Ok(())
            });
        }
        if !claim_spawn(state) {
            turn.reason = "the relay's stdin closed before the turn started".to_owned();
            turn.terminal = Some("failed".to_owned());
            for value in turn.finish(false, None, "", started.elapsed().as_millis() as u64) {
                emit(value);
            }
            continue;
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                release_spawn(state);
                turn.reason = format!("the codex exec process could not start: {error}");
                turn.terminal = Some("failed".to_owned());
                for value in turn.finish(false, None, "", started.elapsed().as_millis() as u64) {
                    emit(value);
                }
                continue;
            }
        };
        let pid = child.id();
        let closed = register_exec(state, pid, &id);
        if closed {
            // The close raced the spawn; the escalation half of
            // `end_running_exec` still owes this group a SIGKILL.
            end_running_exec(state, grace, false, true);
        }
        // The prompt goes in on its own thread: a long brief and a child
        // already filling its stdout would otherwise wait on each other.
        if let Some(mut stdin) = child.stdin.take() {
            std::thread::spawn(move || {
                let _ = stdin.write_all(text.as_bytes());
            });
        }
        let stderr = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                text
            })
        });
        let mut fatal_ended = false;
        if let Some(out) = child.stdout.take() {
            let mut reader = std::io::BufReader::new(out);
            let mut row = String::new();
            loop {
                row.clear();
                match reader.read_line(&mut row) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if let Ok(event) = serde_json::from_str::<Value>(&row) {
                    for value in turn.translate(&event, model, &version, &mut thread) {
                        emit(value);
                    }
                    if turn.fatal.is_some() && !fatal_ended {
                        // A thread this lane doesn't own doesn't get to
                        // keep writing while its turn is already failed.
                        fatal_ended = true;
                        end_running_exec(state, grace, false, false);
                    }
                }
            }
        }
        let status = child.wait().ok();
        let was_interrupted = state
            .lock()
            .ok()
            .and_then(|mut guard| {
                guard
                    .running
                    .take_if(|running| running.pid == pid && running.turn == id)
            })
            .is_some_and(|running| running.interrupted);
        // The leader being reaped settles nothing on its own. Where
        // this turn's group was asked to end, the result — and with
        // it the next turn, and the relay's own exit when stdin has
        // closed behind it — waits until the group was seen gone,
        // SIGKILL included. Returning first is what let an obedient
        // leader's deaf tool child outlive the relay on a plain
        // stdin close, since the escalation thread died with the
        // process, and a child still holding stderr can't hold the
        // join below open past its kill either. A group nobody asked
        // to end isn't waited for: what a turn that finished
        // normally left running is the lane's own business.
        wait_for_ending_group(state, pid);
        let stderr = stderr
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        for value in turn.finish(
            was_interrupted,
            status,
            &stderr,
            started.elapsed().as_millis() as u64,
        ) {
            emit(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    const THREAD: &str = "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd2";

    #[test]
    fn an_interactive_profile_launches_an_argv_both_exec_forms_take() {
        // What an interactive Codex profile plus agentctl's own rendering
        // actually carries: TUI spellings, the bypass, a launcher flag,
        // no-MCP pairs and the non-login-shell setting.
        let launch = exec_launch(&strings(&[
            "--no-alt-screen",
            "--model",
            "model-a",
            "--effort",
            "high",
            "--no-daemon",
            "--search",
            "-s",
            "workspace-write",
            "-C",
            "/elsewhere",
            "--add-dir",
            "/more",
            "-p",
            "work",
            "--yolo",
            "--dangerously-enable-internet-mode",
            "-c",
            "mcp_servers.meta_core.enabled=false",
            "-c",
            "allow_login_shell=false",
            "-c",
            "model_reasoning_effort=high",
            "-c",
            "service_tier=fast",
        ]));
        assert_eq!(launch.model.as_deref(), Some("model-a"));
        assert_eq!(
            launch.arguments,
            strings(&[
                BYPASS,
                "--dangerously-enable-internet-mode",
                "-c",
                "mcp_servers.meta_core.enabled=false",
                "-c",
                "allow_login_shell=false",
            ])
        );
        for dropped in ["--no-alt-screen", "--no-daemon", "--search", "-p work"] {
            assert!(
                launch.dropped.iter().any(|item| item == dropped),
                "{dropped} in {:?}",
                launch.dropped
            );
        }
        assert_eq!(
            exec_arguments(None, Some("model-a"), Some("high"), &launch.arguments)[..3],
            strings(&["exec", "--json", "--skip-git-repo-check"])[..]
        );
        let resumed = exec_arguments(
            Some(THREAD),
            Some("model-a"),
            Some("high"),
            &launch.arguments,
        );
        assert_eq!(&resumed[..3], &strings(&["exec", "resume", THREAD])[..]);
        assert!(resumed.contains(&"model_reasoning_effort=\"high\"".to_owned()));
        assert_eq!(resumed.last().map(String::as_str), Some("-"));
        // The writer census reads exactly this spelling.
        let mut argv = vec!["codex"];
        argv.extend(resumed.iter().map(String::as_str));
        assert!(super::super::wrapper::argv_names_session(&argv, THREAD));
    }

    #[test]
    fn approvals_and_trust_refuse_by_name() {
        for bad in [
            strings(&["--trust"]),
            strings(&["--dangerously-bypass-hook-trust"]),
            strings(&["-a", "on-request"]),
            strings(&["--approve-for-me"]),
            strings(&["-s", "workspace-write", BYPASS]),
            strings(&["-c", "approval_policy=\"on-request\""]),
            strings(&["-c", "projects.\"/w\".trust_level=\"trusted\""]),
            strings(&["--ephemeral"]),
            strings(&["resume", THREAD]),
            strings(&["-C", "/elsewhere"]),
            // Attached short values are the same options by name.
            strings(&["-aon-request"]),
            strings(&["-sworkspace-write", BYPASS]),
            strings(&["-C/elsewhere"]),
            strings(&["-capproval_policy=\"on-request\""]),
            strings(&["--", "--yolo"]),
            strings(&["--cd=/elsewhere"]),
        ] {
            let error = validate_arguments(&bad).expect_err("refused");
            assert!(
                error.contains("headless") || error.contains("wrapper") || error.contains("relay"),
                "{bad:?}: {error}"
            );
        }
        assert!(validate_arguments(&strings(&[BYPASS, "--no-alt-screen"])).is_ok());
        // A value that reads as a refused word is a value.
        assert!(validate_arguments(&strings(&["--model", "resume", BYPASS])).is_ok());
        let trust = validate_arguments(&strings(&["--trust"])).unwrap_err();
        assert!(trust.contains("never trusts a folder"), "{trust}");
        // The bypass is judged on the rendered exec: a flag another
        // option consumes as its value, or one behind `--`, isn't one.
        assert!(rendered_bypass(&strings(&["--yolo"])));
        assert!(rendered_bypass(&strings(&["--no-alt-screen", BYPASS])));
        assert!(rendered_bypass(&strings(&["-mmodel-a", "--yolo"])));
        for missing in [
            strings(&["--color", "--yolo"]),
            strings(&["--model", "--yolo"]),
            strings(&["--color=--yolo"]),
            strings(&["--", "--yolo"]),
            strings(&["--yolo=false"]),
            strings(&["-c", "--yolo"]),
        ] {
            assert!(!rendered_bypass(&missing), "{missing:?}");
            assert!(
                !exec_launch(&missing)
                    .arguments
                    .iter()
                    .any(|argument| argument == BYPASS),
                "{missing:?}"
            );
        }
        // An attached model still renders as the model.
        assert_eq!(
            exec_launch(&strings(&["-mmodel-a", "--yolo"]))
                .model
                .as_deref(),
            Some("model-a")
        );
    }

    #[test]
    fn a_turn_translates_and_the_thread_is_learned_first() {
        let mut turn = Turn::new("u1");
        let mut thread = None;
        let mut lines = Vec::new();
        for event in [
            json!({"type": "thread.started", "thread_id": THREAD}),
            json!({"type": "item.completed", "item": {"id": "item_0", "type": "error",
                   "message": "Model metadata not found.", "severity": "warning"}}),
            json!({"type": "turn.started"}),
            json!({"type": "item.started", "item": {"id": "item_1",
                   "type": "command_execution", "command": "cargo test", "status": "in_progress"}}),
            json!({"type": "item.completed", "item": {"id": "item_1",
                   "type": "command_execution", "command": "cargo test",
                   "aggregated_output": "ok\n", "exit_code": 0, "status": "completed"}}),
            json!({"type": "item.completed", "item": {"id": "item_2",
                   "type": "agent_message", "text": "DONE: it works"}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 1000,
                   "cached_input_tokens": 800, "output_tokens": 50,
                   "reasoning_output_tokens": 10}}),
        ] {
            lines.extend(turn.translate(&event, Some("model-a"), "0.178.0", &mut thread));
        }
        assert_eq!(thread.as_deref(), Some(THREAD));
        assert_eq!(lines[0]["codex_relay"], "init");
        assert_eq!(lines[0]["session"], THREAD);
        lines.extend(turn.finish(false, None, "", 12));
        let harness = CodexHarness::new(true);
        let signals: Vec<Signal> = lines
            .iter()
            .flat_map(|value| harness.parse(value))
            .collect();
        assert!(matches!(&signals[0], Signal::Init { session, .. } if session == THREAD));
        // Parsing an init doesn't clear pending on its own: only the
        // wrapper adopting the thread in memory may do that.
        assert!(harness.session_is_pending());
        harness.note_discovered_session();
        assert!(!harness.session_is_pending());
        assert!(signals.iter().any(|signal| matches!(
            signal,
            Signal::ToolStarted { tool, .. } if tool == "Bash"
        )));
        assert!(signals.iter().any(|signal| matches!(
            signal,
            Signal::Text(text) if text.contains("DONE")
        )));
        let Some(Signal::Result {
            subtype,
            usage,
            failure,
            ..
        }) = signals.last()
        else {
            panic!("a result last: {signals:?}");
        };
        assert_eq!(subtype, "success");
        assert!(failure.is_none());
        // Cached input isn't counted twice.
        assert_eq!(usage["input_tokens"], 200);
        assert_eq!(usage["cache_read_input_tokens"], 800);
    }

    #[test]
    fn errors_settle_only_on_a_terminal_and_a_silent_exit_is_named() {
        let mut turn = Turn::new("u1");
        let mut thread = Some(THREAD.to_owned());
        for event in [
            json!({"type": "turn.started"}),
            json!({"type": "error", "message": "Reconnecting... 1/5"}),
            json!({"type": "error", "message": "Reconnecting... 2/5"}),
            json!({"type": "turn.failed", "error": {"message": "unexpected status 404"}}),
        ] {
            turn.translate(&event, None, "0.178.0", &mut thread);
        }
        let lines = turn.finish(false, None, "banner\n", 3);
        assert_eq!(lines.last().unwrap()["terminal"], "failed");
        assert_eq!(lines.last().unwrap()["reason"], "unexpected status 404");

        // A failure before the turn started stays unstarted, and the
        // launcher banner never stands in for its reason.
        let mut turn = Turn::new("u2");
        let lines = turn.finish(
            false,
            None,
            "Codex CLI at Meta\nUsing AI Gateway\nerror: no such thread\n",
            3,
        );
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["reason"], "error: no such thread");

        // An interrupted turn was taken, whatever its stream said.
        let mut turn = Turn::new("u3");
        let lines = turn.finish(true, None, "", 3);
        assert_eq!(lines[0]["codex_relay"], "started");
        assert_eq!(lines[1]["terminal"], "cancelled");
    }

    #[test]
    fn the_rollout_proves_by_unique_prompt_and_fails_closed() {
        let root = std::env::temp_dir().join(format!(
            "codex-headless-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let day = root.join("sessions/2026/12/21");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join(format!("rollout-2026-12-21T11-38-17-{THREAD}.jsonl"));
        let record = |kind: &str, payload: Value| {
            json!({"timestamp": "2026-12-21T19:38:17.580Z", "type": kind, "payload": payload})
                .to_string()
        };
        std::fs::write(
            &rollout,
            [
                record(
                    "session_meta",
                    json!({"id": THREAD, "cwd": "/w", "source": "exec"}),
                ),
                record(
                    "event_msg",
                    json!({"type": "task_started", "turn_id": "t1"}),
                ),
                record(
                    "event_msg",
                    json!({"type": "user_message", "message": "do the work\n"}),
                ),
                record(
                    "response_item",
                    json!({"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "do the work\n"}]}),
                ),
            ]
            .join("\n"),
        )
        .unwrap();
        // An old rollout is still found, with no day cap.
        assert_eq!(rollout_path(&root, THREAD), rollout);
        assert_eq!(
            rollout_verdict(&rollout, "do the work"),
            TranscriptVerdict::Received
        );
        // Zero matches prove nothing: the live smoke's started turn
        // left `task_started` with no `user_message`, so a readable
        // rollout without the prompt is unknown, never absent.
        assert_eq!(
            rollout_verdict(&rollout, "never sent"),
            TranscriptVerdict::Unknown
        );
        assert_eq!(
            rollout_verdict(&root.join("missing.jsonl"), "do the work"),
            TranscriptVerdict::Unknown
        );
        // The same prompt twice is ambiguous, and a torn row carrying it
        // defeats an absence proof.
        let mut text = std::fs::read_to_string(&rollout).unwrap();
        text.push('\n');
        text.push_str(&record(
            "event_msg",
            json!({"type": "user_message", "message": "do the work"}),
        ));
        std::fs::write(&rollout, &text).unwrap();
        assert_eq!(
            rollout_verdict(&rollout, "do the work"),
            TranscriptVerdict::Unknown
        );
        std::fs::write(
            &rollout,
            "{\"type\":\"event_msg\",\"payload\":{\"message\":\"never sent",
        )
        .unwrap();
        assert_eq!(
            rollout_verdict(&rollout, "never sent"),
            TranscriptVerdict::Unknown
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_wrong_thread_fails_the_turn_and_a_drifted_version_warns_once() {
        let other = "01a29a1c-a248-7ab1-aa49-1c3f61e5dbd3";
        let mut turn = Turn::new("u1");
        let mut thread = Some(THREAD.to_owned());
        let lines = turn.translate(
            &json!({"type": "thread.started", "thread_id": other}),
            None,
            "0.178.0",
            &mut thread,
        );
        assert!(lines.is_empty(), "no init for a thread nobody owns");
        assert_eq!(thread.as_deref(), Some(THREAD), "never overwritten");
        assert!(turn.fatal.is_some());
        // Whatever the wrong thread says next changes nothing.
        assert!(turn
            .translate(
                &json!({"type": "turn.completed", "usage": {}}),
                None,
                "0.178.0",
                &mut thread
            )
            .is_empty());
        let lines = turn.finish(true, None, "", 3);
        assert_eq!(lines.last().unwrap()["terminal"], "failed");
        assert!(lines.last().unwrap()["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(other) && reason.contains(THREAD)));

        // Init names the probed version, and a drift warns once.
        assert_eq!(
            parse_version("Codex CLI at Meta\ncodex-cli 0.179.1\n"),
            "0.179.1"
        );
        assert_eq!(parse_version("banner only\n"), "");
        let harness = CodexHarness::new(false);
        let init = json!({"codex_relay": "init", "session": THREAD,
                          "model": "m", "version": "0.179.1"});
        let signals = harness.parse(&init);
        assert!(matches!(
            &signals[0],
            Signal::VersionMismatch { expected, actual }
                if expected == TESTED_VERSION && actual == "0.179.1"
        ));
        assert!(matches!(&signals[1], Signal::Init { version, .. } if version == "0.179.1"));
        let again = harness.parse(&init);
        assert_eq!(again.len(), 1, "one warning a launch: {again:?}");
    }

    fn relay_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codex-relay-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A fake `codex`: it answers `--version`, logs each exec's argv,
    /// and shapes the turn by the prompt it read — `hang` and
    /// `ignore-term` stay running with a tool child beside them,
    /// `leader-obeys` dies on SIGTERM itself while its tool child
    /// ignores the signal and holds none of the pipes,
    /// `wrong-thread` names another lane's thread and stays, and
    /// anything else completes. A staying exec names its pids before
    /// it prints any event, because the relay may rightly kill the
    /// group the moment it reads one.
    fn fake_codex(root: &Path) -> PathBuf {
        let fake = root.join("codex");
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "codex-cli 0.178.0"; exit 0; fi
printf '%s\n' "$*" >> __ROOT__/argv.log
prompt=$(cat)
case "$prompt" in
  *ignore-term*) trap '' TERM ;;
esac
case "$prompt" in
  *wrong-thread*)
    sleep 300 &
    echo $! > __ROOT__/child.pid
    echo $$ > __ROOT__/exec.pid
    printf '%s\n' '{"type":"thread.started","thread_id":"01a29a1c-a248-7ab1-aa49-1c3f61e5dbd3"}'
    wait
    ;;
  *leader-obeys*)
    (trap '' TERM; exec sleep 300) </dev/null >/dev/null 2>/dev/null &
    echo $! > __ROOT__/child.pid
    echo $$ > __ROOT__/exec.pid
    printf '%s\n' '{"type":"thread.started","thread_id":"__THREAD__"}'
    printf '%s\n' '{"type":"turn.started"}'
    wait
    ;;
  *hang*|*ignore-term*)
    sleep 300 &
    echo $! > __ROOT__/child.pid
    echo $$ > __ROOT__/exec.pid
    printf '%s\n' '{"type":"thread.started","thread_id":"__THREAD__"}'
    printf '%s\n' '{"type":"turn.started"}'
    wait
    ;;
  *)
    printf '%s\n' '{"type":"thread.started","thread_id":"__THREAD__"}'
    printf '%s\n' '{"type":"turn.started"}'
    printf '%s\n' '{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"ok"}}'
    printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":3,"cached_input_tokens":0,"output_tokens":1}}'
    ;;
esac
"#
        .replace("__ROOT__", &root.display().to_string())
        .replace("__THREAD__", THREAD);
        std::fs::write(&fake, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fake
    }

    struct RelayRun {
        writer: Option<std::os::unix::net::UnixStream>,
        lines: Arc<Mutex<Vec<Value>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl RelayRun {
        fn start(fake: &Path, session: &str, pending: bool) -> Self {
            Self::start_with_grace(fake, session, pending, Duration::from_millis(200))
        }

        fn start_with_grace(fake: &Path, session: &str, pending: bool, grace: Duration) -> Self {
            let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
            let lines = Arc::new(Mutex::new(Vec::new()));
            let emit = {
                let lines = Arc::clone(&lines);
                Arc::new(move |value: Value| lines.lock().unwrap().push(value))
            };
            let state: SharedRelayState = Arc::new(Mutex::new(RelayState::default()));
            let fake = fake.display().to_string();
            let session = session.to_owned();
            let handle = std::thread::spawn(move || {
                relay_loop(
                    std::io::BufReader::new(reader),
                    &emit,
                    &session,
                    pending,
                    &fake,
                    Some("model-a"),
                    &strings(&[BYPASS]),
                    &state,
                    grace,
                );
            });
            Self {
                writer: Some(writer),
                lines,
                handle: Some(handle),
            }
        }

        fn send(&mut self, value: Value) {
            use std::io::Write;
            let writer = self.writer.as_mut().unwrap();
            writeln!(writer, "{value}").unwrap();
            writer.flush().unwrap();
        }

        fn turn(&mut self, id: &str, text: &str) {
            self.send(json!({"relay": "turn", "id": id, "text": text, "effort": "high"}));
        }

        /// Wait on the condition itself, with a generous backstop: these
        /// tests must pass on a hot machine, and no assertion below
        /// reads a clock.
        fn wait(&self, what: &str, ready: impl Fn(&[Value]) -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while std::time::Instant::now() < deadline {
                if ready(&self.lines.lock().unwrap()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{what}: {:?}", self.lines.lock().unwrap());
        }

        fn completed(&self, id: &str) -> Value {
            self.wait("the turn completed", |lines| {
                lines
                    .iter()
                    .any(|value| value["codex_relay"] == "completed" && value["id"] == id)
            });
            self.lines
                .lock()
                .unwrap()
                .iter()
                .find(|value| value["codex_relay"] == "completed" && value["id"] == id)
                .unwrap()
                .clone()
        }

        fn close_and_join(&mut self) {
            drop(self.writer.take());
            self.handle.take().unwrap().join().unwrap();
        }
    }

    /// Dead now, with no polling: every caller reaches this only
    /// after something that promised the group gone — a settled
    /// turn, a joined relay loop, a returned stop handler, an
    /// exited relay process — and a poll here would let a detached
    /// escalation thread that happened to still be alive in the
    /// test process cover for a relay that left too early.
    fn assert_dead(root: &Path, name: &str) {
        let pid: i32 = std::fs::read_to_string(root.join(name))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only checks that the process exists.
        assert!(
            unsafe { libc::kill(pid, 0) != 0 },
            "{name} {pid} still runs"
        );
    }

    #[test]
    fn the_relay_runs_one_exec_a_turn_and_resumes_the_thread_it_learned() {
        let root = relay_root("turns");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start(&fake, "00000000-0000-7000-8000-000000000000", true);
        relay.turn("u1", "first");
        assert_eq!(relay.completed("u1")["terminal"], "completed");
        relay.turn("u2", "second");
        assert_eq!(relay.completed("u2")["terminal"], "completed");
        // An interrupt with nothing running refuses rather than
        // acknowledging nothing.
        relay.send(json!({"relay": "interrupt", "id": "agentctl-1"}));
        relay.wait("the idle interrupt refused", |lines| {
            lines.iter().any(|value| {
                value["codex_relay"] == "control"
                    && value["error"]
                        .as_str()
                        .is_some_and(|error| error.contains("no codex exec"))
            })
        });
        relay.close_and_join();
        let argv = std::fs::read_to_string(root.join("argv.log")).unwrap();
        let mut runs = argv.lines();
        let first = runs.next().unwrap();
        assert!(first.starts_with("exec --json"), "{first}");
        assert!(!first.contains("resume"), "{first}");
        let second = runs.next().unwrap();
        assert!(
            second.starts_with(&format!("exec resume {THREAD} --json")),
            "{second}"
        );
        let lines = relay.lines.lock().unwrap();
        assert_eq!(
            lines
                .iter()
                .filter(|value| value["codex_relay"] == "queued")
                .count(),
            2
        );
        assert!(lines.iter().any(|value| value["session"] == THREAD));
        // Init names the version the relay probed from the binary.
        assert!(lines
            .iter()
            .any(|value| value["codex_relay"] == "init" && value["version"] == "0.178.0"));
        drop(lines);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_fresh_exec_never_outlives_its_relay_and_an_interrupt_escalates() {
        // Stdin close ends the running group, tool child included: a
        // fresh exec's argv names no thread, so nothing else could
        // find it after a stop or relaunch.
        let root = relay_root("orphan");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start(&fake, "00000000-0000-7000-8000-000000000000", true);
        relay.turn("u1", "hang");
        relay.wait("the turn started", |lines| {
            lines.iter().any(|value| value["codex_relay"] == "started")
        });
        relay.wait("the exec named its pids", |_| {
            root.join("exec.pid").exists() && root.join("child.pid").exists()
        });
        relay.close_and_join();
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        let _ = std::fs::remove_dir_all(&root);

        // An exec that ignores SIGTERM takes a SIGKILL after the grace,
        // and the interrupt still belongs to its own turn.
        let root = relay_root("escalate");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start(&fake, THREAD, false);
        relay.turn("u1", "ignore-term");
        relay.wait("the turn started", |lines| {
            lines.iter().any(|value| value["codex_relay"] == "started")
        });
        relay.send(json!({"relay": "interrupt", "id": "agentctl-1"}));
        assert_eq!(relay.completed("u1")["terminal"], "cancelled");
        relay.close_and_join();
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_relay_ends_an_exec_that_names_another_lane_s_thread() {
        let root = relay_root("mismatch");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start(&fake, THREAD, false);
        relay.turn("u1", "wrong-thread");
        let completed = relay.completed("u1");
        assert_eq!(completed["terminal"], "failed", "{completed}");
        assert!(completed["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not this lane's thread")));
        relay.close_and_join();
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        // The wrong thread was never reported as the lane's session.
        assert!(relay
            .lines
            .lock()
            .unwrap()
            .iter()
            .all(|value| value["session"].as_str().is_none_or(|s| s == THREAD)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_leader_that_obeys_sigterm_still_takes_its_deaf_tool_child_with_it() {
        // #1233 headless-codex review, proven against the real
        // relay: the SIGKILL was keyed to the running slot, so a
        // leader that obeyed SIGTERM while a tool child ignoring it
        // held none of the pipes let the loop reap the leader and
        // empty the slot inside the grace, and the kill was
        // cancelled over a child still writing. Group death cancels
        // the kill now, and leader death doesn't. The grace is long
        // enough that the leader is ordinarily reaped well inside
        // it; nothing here reads a clock, so a host hot enough to
        // close that window still passes on the same assertions.
        //
        // An interrupt settles only once the group is gone, and the
        // lane then takes its next turn rather than the child
        // writing beside it.
        let root = relay_root("leader-obeys-interrupt");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start_with_grace(&fake, THREAD, false, Duration::from_secs(1));
        relay.turn("u1", "leader-obeys");
        relay.wait("the turn started", |lines| {
            lines.iter().any(|value| value["codex_relay"] == "started")
        });
        relay.send(json!({"relay": "interrupt", "id": "agentctl-1"}));
        assert_eq!(relay.completed("u1")["terminal"], "cancelled");
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        relay.turn("u2", "second");
        assert_eq!(relay.completed("u2")["terminal"], "completed");
        relay.close_and_join();
        let _ = std::fs::remove_dir_all(&root);

        // A plain stdin close is the sharper case: the loop settling
        // the turn is also the relay leaving, so returning before
        // the group is gone takes the escalation thread with the
        // process even where the kill itself wasn't cancelled.
        let root = relay_root("leader-obeys-close");
        let fake = fake_codex(&root);
        let mut relay = RelayRun::start_with_grace(&fake, THREAD, false, Duration::from_secs(1));
        relay.turn("u1", "leader-obeys");
        relay.wait("the turn started", |lines| {
            lines.iter().any(|value| value["codex_relay"] == "started")
        });
        relay.close_and_join();
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stop_signal_after_the_leader_was_reaped_waits_for_the_ending_group() {
        // The asynchronous half (#1233 headless-codex): an interrupt
        // ends the group, the loop reaps a leader that obeyed and
        // empties the slot, and only then does the stop signal land.
        // Nothing is running for the handler to end, so keying its
        // wait to the running slot let it exit the process over a
        // tool child still inside its grace. The handler's own
        // grace here is shorter than the ending group's clock on
        // purpose: it waits for the group, not for a budget.
        use std::os::unix::process::CommandExt;
        let root = relay_root("stop-after-reap");
        let state: SharedRelayState = Arc::new(Mutex::new(RelayState::default()));
        assert!(claim_spawn(&state));
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "(trap '' TERM; exec sleep 300) </dev/null >/dev/null 2>/dev/null & \
                 echo $! > {}/child.pid; echo $$ > {}/exec.pid; wait",
                root.display(),
                root.display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command.process_group(0);
        let mut exec = command.spawn().unwrap();
        let pid = exec.id();
        wait_for_file(&root.join("exec.pid"));
        wait_for_file(&root.join("child.pid"));
        assert!(!register_exec(&state, pid, "u1"));
        assert_eq!(
            end_running_exec(&state, Duration::from_secs(2), true, false),
            Some(pid)
        );
        // The loop's half: reap the obedient leader and take the
        // slot, exactly what used to cancel the kill.
        exec.wait().unwrap();
        state.lock().unwrap().running = None;
        handle_stop_signal(&state, Duration::from_millis(200));
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        assert!(state.lock().unwrap().ending.is_empty());
        assert!(state.lock().unwrap().closed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stop_signals_remaining_budget_beats_a_full_grace_asked_first() {
        // The dedup this set mustn't do (#1233 headless-codex): a
        // loop registering an exec into a relay the stop already
        // closed asks with the full grace, and the stop then asks
        // with only what's left of its budget. Keeping the first
        // clock would put the SIGKILL past the wrapper's on a slow
        // spawn, so the hour standing in for the full grace here
        // mustn't be the clock that ends the group.
        use std::os::unix::process::CommandExt;
        let root = relay_root("stop-remaining-budget");
        let state: SharedRelayState = Arc::new(Mutex::new(RelayState::default()));
        assert!(claim_spawn(&state));
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "(trap '' TERM; exec sleep 300) </dev/null >/dev/null 2>/dev/null & \
                 echo $! > {}/child.pid; echo $$ > {}/exec.pid; wait",
                root.display(),
                root.display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command.process_group(0);
        let mut exec = command.spawn().unwrap();
        let pid = exec.id();
        wait_for_file(&root.join("exec.pid"));
        wait_for_file(&root.join("child.pid"));
        state.lock().unwrap().closed = true;
        assert!(register_exec(&state, pid, "u1"));
        assert_eq!(
            end_running_exec(&state, Duration::from_secs(3600), false, true),
            Some(pid)
        );
        let (done, stopped) = std::sync::mpsc::channel();
        {
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                handle_stop_signal(&state, Duration::from_millis(200));
                let _ = done.send(());
            });
        }
        // The loop's half again: nothing clears the group while the
        // leader stands unreaped, SIGKILL or not.
        exec.wait().unwrap();
        state.lock().unwrap().running = None;
        stopped
            .recv_timeout(Duration::from_secs(60))
            .expect("the stop waited out the full grace instead of its own budget");
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Wait for a file the fake writes, on the condition itself.
    fn wait_for_file(path: &Path) {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !path.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "{} never appeared",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_stop_signal_waits_for_an_exec_caught_mid_spawn() {
        // #1233 review: the spawn is claimed and the group exists,
        // but nothing has registered it when the stop lands. The
        // handler must wait for the registration and then end the
        // whole group, tool child included, where exiting at once
        // left parent-death to kill the leader alone.
        use std::os::unix::process::CommandExt;
        let root = relay_root("mid-spawn");
        let state: SharedRelayState = Arc::new(Mutex::new(RelayState::default()));
        assert!(claim_spawn(&state));
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "trap '' TERM; sleep 300 & echo $! > {}/child.pid; \
                 echo $$ > {}/exec.pid; wait",
                root.display(),
                root.display()
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command.process_group(0);
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        // The turn loop reaps its exec; reaping here is that half.
        let reaper = std::thread::spawn(move || child.wait());
        wait_for_file(&root.join("exec.pid"));
        wait_for_file(&root.join("child.pid"));
        let stop = {
            let state = Arc::clone(&state);
            std::thread::spawn(move || handle_stop_signal(&state, Duration::from_millis(200)))
        };
        // The stop has closed the relay and found the spawn standing.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !state.lock().unwrap().closed {
            assert!(
                std::time::Instant::now() < deadline,
                "the stop never closed"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            register_exec(&state, pid, "u1"),
            "a late registration hears that the relay closed"
        );
        stop.join().unwrap();
        let _ = reaper.join();
        assert_dead(&root, "exec.pid");
        assert_dead(&root, "child.pid");
        // And a claim after the close bars the spawn outright.
        assert!(!claim_spawn(&state));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Set in the child process the signal-thread test starts: the
    /// fake `codex` that child runs as the real relay.
    const RELAY_CHILD: &str = "AGENTCTL_CODEX_RELAY_CHILD";

    #[test]
    fn the_signal_thread_ends_the_exec_group_before_the_relay_leaves() {
        use std::io::Write;
        if let Ok(fake) = std::env::var(RELAY_CHILD) {
            std::process::exit(run_exec_relay(
                THREAD,
                false,
                &fake,
                Some("model-a"),
                &strings(&[BYPASS]),
            ));
        }
        // The real relay process and its signal thread, not
        // `relay_loop` in-process (#1233 review): a relaunch or a
        // dropping wrapper sends exactly this SIGTERM while an exec
        // and its tool child ignore theirs, and the relay may leave
        // only once its own SIGKILL — well inside the wrapper's
        // grace, by the compile-time margin — has ended the group.
        let spawn_relay = |fake: &Path| {
            std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    "headless::codex::tests::the_signal_thread_ends_the_exec_group_before_the_relay_leaves",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(RELAY_CHILD, fake)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start the relay")
        };
        let stop_and_wait = |relay: &mut std::process::Child| {
            // SAFETY: the relay is this test's own child.
            unsafe {
                libc::kill(relay.id() as i32, libc::SIGTERM);
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                match relay.try_wait().unwrap() {
                    Some(status) => return status,
                    None => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the relay never left after its stop signal"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        };
        // Both shapes of a group that won't go quietly. Where the
        // leader ignores SIGTERM too, the slot stays standing and
        // even the old kill landed; where the leader obeys and its
        // deaf tool child holds none of the pipes, the loop reaps
        // the leader inside the grace, and that is the orphan the
        // review drove through this exact process.
        for (name, prompt) in [
            ("signal-thread", "ignore-term"),
            ("signal-obeys", "leader-obeys"),
        ] {
            let root = relay_root(name);
            let fake = fake_codex(&root);
            let mut relay = spawn_relay(&fake);
            writeln!(
                relay.stdin.as_mut().unwrap(),
                "{}",
                json!({"relay": "turn", "id": "u1", "text": prompt, "effort": "high"})
            )
            .unwrap();
            wait_for_file(&root.join("exec.pid"));
            wait_for_file(&root.join("child.pid"));
            let status = stop_and_wait(&mut relay);
            assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{name}: {status}");
            assert_dead(&root, "exec.pid");
            assert_dead(&root, "child.pid");
            let _ = std::fs::remove_dir_all(&root);
        }

        // A signal before any exec exists: the version probe is still
        // standing, a turn sits in the pipe, and the relay leaves
        // without ever spawning that turn's exec.
        let root = relay_root("signal-early");
        let fake = root.join("codex");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo $$ > {}/probe.pid; \
                 exec sleep 120; fi\nprintf '%s\\n' \"$*\" >> {}/argv.log\n",
                root.display(),
                root.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut relay = spawn_relay(&fake);
        wait_for_file(&root.join("probe.pid"));
        writeln!(
            relay.stdin.as_mut().unwrap(),
            "{}",
            json!({"relay": "turn", "id": "u1", "text": "hang", "effort": "high"})
        )
        .unwrap();
        let status = stop_and_wait(&mut relay);
        assert_eq!(status.code(), Some(128 + libc::SIGTERM), "{status}");
        assert!(
            !root.join("argv.log").exists(),
            "no exec was spawned for the queued turn"
        );
        // The probe the relay left behind is this test's to end.
        if let Ok(pid) = std::fs::read_to_string(root.join("probe.pid")) {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                // SAFETY: the fake probe this test's relay spawned.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
