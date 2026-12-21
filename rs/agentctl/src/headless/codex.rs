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
//! settles, and every later turn, restart and revive resumes it. A prompt
//! written mid-turn is acknowledged as queued at once and runs as the next
//! turn, because a per-turn subprocess takes no steering. An interrupt
//! ends the running exec's process group.
//!
//! Approvals are off, and asking for them refuses by name rather than
//! parking a turn nobody can answer: the launch must carry Codex's
//! permission-bypass flag, an approval or sandbox option beside it is
//! refused, and so is any trust flag. Agentctl never adds `--trust`, so
//! Codex may ignore project configuration and hooks in a directory nobody
//! trusted; that is the honest posture, not a prompt in waiting.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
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
}

impl CodexHarness {
    /// A harness whose recorded session may still be pending.
    #[must_use]
    pub fn new(pending: bool) -> Self {
        Self {
            pending: AtomicBool::new(pending),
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

    fn ack_deadline(&self) -> Option<std::time::Duration> {
        // Every turn is a fresh Codex launch, and a launcher doing its
        // own setup on a loaded host can take minutes to reach
        // `turn.started`. The relay acknowledges the input as queued at
        // once; this bounds only how long an idle lane may then take to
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
                self.pending.store(false, Ordering::SeqCst);
                vec![Signal::Init {
                    version: TESTED_VERSION.to_owned(),
                    model: text_of(value, "model"),
                    permission_mode: "bypass".to_owned(),
                    session,
                    tools: 0,
                }]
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
        request_id: &str,
        _allow: bool,
        _input: &Value,
        _message: &str,
        _requirement: Option<&Value>,
        _choices: &[(String, String, String)],
        _session: &str,
    ) -> String {
        self.control_error_line(request_id, "Codex exec takes no approvals")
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
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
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
            "--remote" | "--cloud" | "--worktree" | "--last" | "--all" | "-C" | "--cd" => {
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

/// Received, absent or unknown for one prompt, in one rollout read
/// (#2668). Exactly one matching intake proves receipt and zero proves
/// absence; a repeated prompt, a torn record still carrying it, or a
/// rollout that can't be read prove nothing, and the caller fails
/// closed. A missing rollout proves nothing either, since the path is
/// found by search.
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
        TranscriptVerdict::Absent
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
    /// thread in `thread` as soon as Codex names it.
    fn translate(
        &mut self,
        event: &Value,
        model: Option<&str>,
        thread: &mut Option<String>,
    ) -> Vec<Value> {
        match event["type"].as_str() {
            Some("thread.started") => {
                let named = text_of(event, "thread_id");
                if named.is_empty() {
                    return Vec::new();
                }
                *thread = Some(named.clone());
                vec![json!({"codex_relay": "init", "session": named,
                            "model": model.unwrap_or_default()})]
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
        if interrupted {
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

/// The relay's persistent process (`agentctl headless-codex-exec-relay`,
/// an internal subcommand): the wrapper's harness for a Codex lane, in
/// the slot box where the lane holds one, so each exec it starts inherits
/// that box.
///
/// A turn instruction is acknowledged as queued the moment it arrives,
/// even mid-turn. The wrapper writes urgent inputs while a turn runs,
/// and an acknowledgement that waited for the running exec would let the
/// wrapper's deadline file a prompt the relay is holding perfectly well.
/// Interrupts land at once from the same reader thread, ending the
/// running exec's process group; no exec running is a refusal, not an
/// acknowledgement.
pub fn run_exec_relay(
    session: &str,
    pending: bool,
    codex_bin: &str,
    model: Option<&str>,
    arguments: &[String],
) -> i32 {
    use std::io::Write;
    let emit = std::sync::Arc::new(|value: Value| {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = writeln!(handle, "{value}");
        let _ = handle.flush();
    });
    let stdin = std::io::stdin();
    relay_loop(
        std::io::BufReader::new(stdin),
        &emit,
        session,
        pending,
        codex_bin,
        model,
        arguments,
    );
    0
}

fn relay_loop(
    input: impl std::io::BufRead + Send + 'static,
    emit: &std::sync::Arc<impl Fn(Value) + Send + Sync + 'static>,
    session: &str,
    pending: bool,
    codex_bin: &str,
    model: Option<&str>,
    arguments: &[String],
) {
    use std::io::{BufRead, Read, Write};
    use std::process::{Command, Stdio};
    use std::sync::{mpsc, Arc, Mutex};

    let mut thread: Option<String> = (!pending).then(|| session.to_owned());
    if let Some(thread) = &thread {
        emit(json!({"codex_relay": "init", "session": thread,
                    "model": model.unwrap_or_default()}));
    }
    let running: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
    let interrupted = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = mpsc::channel::<Value>();
    {
        let running = Arc::clone(&running);
        let interrupted = Arc::clone(&interrupted);
        let emit = Arc::clone(emit);
        std::thread::spawn(move || {
            let mut input = input;
            let mut row = String::new();
            loop {
                row.clear();
                match input.read_line(&mut row) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let Ok(instruction) = serde_json::from_str::<Value>(&row) else {
                    continue;
                };
                match instruction["relay"].as_str() {
                    Some("interrupt") => {
                        let pid = running.lock().ok().and_then(|slot| *slot);
                        if let Some(pid) = pid {
                            interrupted.store(true, Ordering::SeqCst);
                            // SAFETY: pid is the relay's own child, spawned
                            // in its own process group below.
                            unsafe {
                                libc::killpg(pid as i32, libc::SIGTERM);
                            }
                        }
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
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                turn.reason = format!("the codex exec process could not start: {error}");
                turn.terminal = Some("failed".to_owned());
                for value in turn.finish(false, None, "", started.elapsed().as_millis() as u64) {
                    emit(value);
                }
                continue;
            }
        };
        if let Ok(mut slot) = running.lock() {
            *slot = Some(child.id());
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
                    for value in turn.translate(&event, model, &mut thread) {
                        emit(value);
                    }
                }
            }
        }
        let status = child.wait().ok();
        if let Ok(mut slot) = running.lock() {
            *slot = None;
        }
        let stderr = stderr
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        let was_interrupted = interrupted.swap(false, Ordering::SeqCst);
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
            lines.extend(turn.translate(&event, Some("model-a"), &mut thread));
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
        assert!(!harness.pending.load(Ordering::SeqCst));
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
            turn.translate(&event, None, &mut thread);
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
        assert_eq!(
            rollout_verdict(&rollout, "never sent"),
            TranscriptVerdict::Absent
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
    fn the_relay_runs_one_exec_a_turn_and_resumes_the_thread_it_learned() {
        let root = std::env::temp_dir().join(format!(
            "codex-relay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let log = root.join("argv.log");
        let fake = root.join("codex");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\ncat > /dev/null\n\
                 printf '%s\\n' '{{\"type\":\"thread.started\",\"thread_id\":\"{THREAD}\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"turn.started\"}}'\n\
                 printf '%s\\n' '{{\"type\":\"item.completed\",\"item\":{{\"id\":\"i1\",\"type\":\"agent_message\",\"text\":\"ok\"}}}}'\n\
                 printf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":3,\"cached_input_tokens\":0,\"output_tokens\":1}}}}'\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let emit = {
            let lines = std::sync::Arc::clone(&lines);
            std::sync::Arc::new(move |value: Value| {
                lines.lock().unwrap().push(value);
            })
        };
        let input = concat!(
            "{\"relay\":\"turn\",\"id\":\"u1\",\"text\":\"first\",\"effort\":\"high\"}\n",
            "{\"relay\":\"turn\",\"id\":\"u2\",\"text\":\"second\",\"effort\":\"high\"}\n",
        );
        relay_loop(
            std::io::Cursor::new(input.to_owned()),
            &emit,
            "00000000-0000-7000-8000-000000000000",
            true,
            &fake.display().to_string(),
            Some("model-a"),
            &strings(&[BYPASS]),
        );
        let argv = std::fs::read_to_string(&log).unwrap();
        let mut runs = argv.lines();
        let first = runs.next().unwrap();
        assert!(first.starts_with("exec --json"), "{first}");
        assert!(!first.contains("resume"), "{first}");
        let second = runs.next().unwrap();
        assert!(
            second.starts_with(&format!("exec resume {THREAD} --json")),
            "{second}"
        );
        let lines = lines.lock().unwrap();
        // Both prompts were acknowledged as queued and the thread was reported.
        assert_eq!(
            lines
                .iter()
                .filter(|value| value["codex_relay"] == "queued")
                .count(),
            2
        );
        assert!(lines.iter().any(|value| value["session"] == THREAD));
        // An interrupt with nothing running refuses rather than
        // acknowledging nothing.
        let idle = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let emit_idle = {
            let idle = std::sync::Arc::clone(&idle);
            std::sync::Arc::new(move |value: Value| idle.lock().unwrap().push(value))
        };
        relay_loop(
            std::io::Cursor::new("{\"relay\":\"interrupt\",\"id\":\"agentctl-1\"}\n".to_owned()),
            &emit_idle,
            THREAD,
            false,
            &fake.display().to_string(),
            None,
            &[],
        );
        assert!(idle.lock().unwrap().iter().any(|value| {
            value["codex_relay"] == "control"
                && value["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("no codex exec"))
        }));
        let _ = std::fs::remove_dir_all(&root);
    }
}
