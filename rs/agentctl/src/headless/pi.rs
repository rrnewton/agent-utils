//! Pi over its RPC mode (#3128 agentctl-pi-headless).
//!
//! `pi --mode rpc` reads one JSON command per line and streams the
//! same session events its JSON mode writes, so the wrapper's queue,
//! event log and recovery map onto it directly: `get_state` opens the
//! session, `prompt` carries one queued input, `agent_settled` ends
//! the turn, and `abort` interrupts it.
//!
//! Approvals never wait here, for two separate reasons. Pi does not
//! ask before tool calls, so there is no tool-approval policy to
//! mediate and [`HarnessAdapter::asks_wrapper`] is always false. An
//! extension dialog (`select`, `confirm`, `input`, `editor`) does
//! block — Pi waits for an `extension_ui_response` with the matching
//! id, and the prompt's own response waits behind it, which a live
//! probe with Pi's demo extension showed. The adapter therefore
//! surfaces every dialog as a control request the wrapper answers at
//! once with a cancellation, which is the answer Pi documents for a
//! dismissed dialog. Fire-and-forget UI requests expect no response
//! and are ignored.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use agent_harness::pi as session;
use serde_json::{json, Value};

use super::adapter::{effective_env_os, HarnessAdapter};
use super::claude::{InputState, Signal, TurnFailure};

/// The Pi build this adapter's wire forms were checked against.
const TESTED_VERSION: &str = "1.10.0";
/// The wrapper's own ids for the opening lines, so a refused setting
/// can be told from a refused prompt.
const STATE_ID: &str = "agentctl-get-state";
const THINKING_ID: &str = "agentctl-set-thinking";

/// Pi RPC. The adapter remembers whether a run is streaming, because
/// Pi refuses a mid-stream prompt that names no streaming behaviour,
/// and the one queued input whose start Pi reports only as a user
/// message with no caller id.
#[derive(Debug, Default)]
pub struct PiHarness {
    streaming: AtomicBool,
    queued: Mutex<Option<(String, String)>>,
    /// The provider error the run's last assistant message carried,
    /// held until `agent_settled` ends that run (#3091): Pi reports
    /// the error on the message and settles without one, so settling
    /// alone would file a failed turn as a success.
    failure: Mutex<Option<TurnFailure>>,
}

fn result(subtype: &str) -> Signal {
    result_with(subtype, None)
}

fn result_with(subtype: &str, failure: Option<TurnFailure>) -> Signal {
    Signal::Result {
        // Pi's RPC events name no turn, so none is invented (#3091).
        turn_id: None,
        subtype: subtype.to_owned(),
        duration_ms: None,
        usage: Value::Null,
        cost_usd: None,
        denials: Vec::new(),
        failure,
    }
}

/// One Pi failure, typed as far as its wire goes (#3091): Pi gives a
/// masked message and no kind, status or retry verdict, so the class
/// stays `failed` and the rest stays absent rather than guessed.
fn failure(message: &str) -> TurnFailure {
    TurnFailure {
        class: "failed".to_owned(),
        kind: None,
        message: super::events::excerpt(&super::claude::mask_secrets(message), 1000),
        retryable: None,
        http_status: None,
        quota: None,
        request_denied: None,
    }
}

/// One RPC command as a JSONL line. The newline is the whole point:
/// the wrapper writes lines verbatim, and Pi reads a command only at
/// its newline, so a bare JSON object leaves the handshake — and
/// every queued input behind it — waiting forever. A live drill
/// found exactly that.
fn line(value: Value) -> String {
    let mut text = value.to_string();
    text.push('\n');
    text
}

fn input(uuid: &str, state: InputState) -> Signal {
    Signal::Input {
        uuid: uuid.to_owned(),
        state,
    }
}

impl PiHarness {
    fn take_queued(&self, uuid: &str) {
        let mut queued = self.queued.lock().expect("queued input");
        if queued.as_ref().is_some_and(|(id, _)| id == uuid) {
            *queued = None;
        }
    }

    /// What one `response` means. Pi answers every command with the
    /// caller's id, so the command name decides the signal.
    fn response(&self, value: &Value) -> Vec<Signal> {
        let id = value["id"].as_str().unwrap_or_default();
        let command = value["command"].as_str().unwrap_or_default();
        let error = || {
            super::claude::mask_secrets(value["error"].as_str().unwrap_or("Pi refused the command"))
        };
        if value["success"] != true {
            return match command {
                // Opening the session failed: the wrapper logs it and
                // restarts the harness, as it does for Muse.
                "get_state" => vec![Signal::SessionOpenFailed { message: error() }],
                "set_thinking_level" => vec![Signal::SessionConfigFailed {
                    setting: "reasoning_effort".to_owned(),
                    message: error(),
                }],
                // A prompt Pi rejected before acceptance never ran.
                // While a run streams, returning it to its lane is
                // right, because the turn it missed is still going.
                // At idle there is no turn to protect, so the failure
                // ends the input instead of looping on it forever.
                "prompt" | "compact" if self.streaming.load(Ordering::SeqCst) => {
                    self.take_queued(id);
                    vec![input(id, InputState::Cancelled)]
                }
                "prompt" | "compact" => {
                    self.take_queued(id);
                    let message = error();
                    vec![
                        input(id, InputState::Started),
                        Signal::Text(format!("Pi refused the input: {message}")),
                        result_with("error", Some(failure(&message))),
                    ]
                }
                _ => vec![Signal::ControlResponse {
                    request_id: id.to_owned(),
                    body: value.clone(),
                    error: Some(serde_json::json!(error())),
                }],
            };
        }
        match command {
            "get_state" => vec![Signal::Init {
                version: TESTED_VERSION.to_owned(),
                model: value["data"]["model"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                permission_mode: "none".into(),
                session: value["data"]["sessionId"]
                    .as_str()
                    .unwrap_or_default()
                    .into(),
                tools: 0,
            }],
            "prompt" => match value["data"]["disposition"].as_str() {
                // An extension command consumed it. No run follows at
                // idle — a live probe got `handled` and no
                // `agent_settled` — so the input settles here rather
                // than holding the wrapper busy forever. Mid-stream,
                // the running turn settles it.
                Some("handled") => {
                    self.take_queued(id);
                    let mut signals = vec![input(id, InputState::Started)];
                    if !self.streaming.load(Ordering::SeqCst) {
                        signals.push(result("success"));
                    }
                    signals
                }
                Some("queued") => vec![input(id, InputState::Queued)],
                _ => {
                    self.take_queued(id);
                    vec![input(id, InputState::Started)]
                }
            },
            // Compaction reports its own events; the response only
            // says the input was taken, and `compaction_end` settles
            // the turn.
            "compact" => vec![input(id, InputState::Started)],
            "set_thinking_level" => Vec::new(),
            _ => vec![Signal::ControlResponse {
                request_id: id.to_owned(),
                body: value.clone(),
                error: None,
            }],
        }
    }
}

impl HarnessAdapter for PiHarness {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn capabilities(&self) -> Value {
        json!({
            "schema": "agentctl-harness-capabilities/v1",
            "harness": "pi",
            "tested_harness_version": TESTED_VERSION,
            "transport": "rpc",
            "persistent": true,
            "mid_turn_input": true,
            "input_lifecycle": "by-caller-id",
            "receiver_record": "transcript-prompt",
            "interrupt": true,
            "cancel_queued": false,
            "compact": "command",
            "resume": "session-id",
            "self_started_turns": false,
            "send_boundary": "acceptance",
            "settle_on": "agent_settled",
            "streams_text": "per-message",
            // Pi asks nothing before tool calls, and extension
            // dialogs are cancelled at once, so no approval can wait.
            "approvals": false,
            "tool_events": true,
        })
    }

    fn default_binary(&self) -> &'static str {
        "pi"
    }

    fn launch_arguments(
        &self,
        resume: bool,
        session_id: &str,
        arguments: &[String],
        _approvals: bool,
    ) -> Vec<String> {
        let mut argv = vec!["--mode".into(), "rpc".into()];
        argv.extend([
            if resume { "--session" } else { "--session-id" }.into(),
            session_id.into(),
        ]);
        // The declared effort travels on the wire as a thinking
        // level. Its `--effort` spelling and the value behind it both
        // come off here: leaving the value would hand Pi a positional
        // prompt at startup.
        let mut iter = arguments.iter();
        while let Some(argument) = iter.next() {
            if argument == "--effort" {
                let _ = iter.next();
            } else if !argument.starts_with("--effort=") {
                argv.push(argument.clone());
            }
        }
        argv
    }

    fn hello_lines(
        &self,
        _resume: bool,
        _session: &str,
        _cwd: &Path,
        effort: Option<&str>,
        _arguments: &[String],
        _approvals: bool,
    ) -> Vec<String> {
        let mut lines = vec![line(json!({"id": STATE_ID, "type": "get_state"}))];
        if let Some(effort) = effort {
            lines.push(line(
                json!({"id": THINKING_ID, "type": "set_thinking_level",
                       "level": session::thinking_level(effort)}),
            ));
        }
        lines
    }

    fn needs_init_before_input(&self) -> bool {
        true
    }

    fn init_begins_turn(&self) -> bool {
        false
    }

    fn new_input_id(&self) -> std::io::Result<String> {
        super::claude::random_uuid()
    }

    fn input_line(&self, uuid: &str, text: &str, _session: &str, _effort: Option<&str>) -> String {
        if text == "/compact" {
            // Built-in TUI commands are not RPC prompt commands, so a
            // queued `/compact` becomes the compact command itself.
            return line(json!({"id": uuid, "type": "compact"}));
        }
        *self.queued.lock().expect("queued input") = Some((uuid.to_owned(), text.to_owned()));
        let mut command = json!({"id": uuid, "type": "prompt", "message": text});
        if self.streaming.load(Ordering::SeqCst) {
            // Without this Pi refuses a prompt while it streams.
            // Steering is what an urgent mid-turn input wants: it
            // lands after the current tool calls, before the next
            // model call.
            command["streamingBehavior"] = json!("steer");
        }
        line(command)
    }

    fn parse(&self, value: &Value) -> Vec<Signal> {
        match value["type"].as_str() {
            Some("response") => self.response(value),
            Some("agent_start") => {
                self.streaming.store(true, Ordering::SeqCst);
                *self.failure.lock().expect("run failure") = None;
                Vec::new()
            }
            Some("agent_settled") => {
                self.streaming.store(false, Ordering::SeqCst);
                // An aborted run reports the subtype the wrapper reads
                // as an interruption when it asked for one. A provider
                // error the run's assistant message carried ends the
                // turn as an error with its reason, never a success.
                let failure = self.failure.lock().expect("run failure").take();
                if value["aborted"] == true {
                    vec![result("error_during_execution")]
                } else if failure.is_some() {
                    vec![result_with("error", failure)]
                } else {
                    vec![result("success")]
                }
            }
            Some("message_end") if value["message"]["role"] == "user" => {
                // A queued steering message starting is the one start
                // Pi reports without the caller's id, so the exact
                // text the adapter wrote names it.
                let text = session::message_text(&value["message"]["content"]);
                let mut queued = self.queued.lock().expect("queued input");
                match queued.take() {
                    Some((id, written)) if written == text => {
                        vec![input(&id, InputState::Started)]
                    }
                    other => {
                        *queued = other;
                        Vec::new()
                    }
                }
            }
            Some("message_end") if value["message"]["role"] == "assistant" => {
                let text = session::message_text(&value["message"]["content"]);
                let mut signals = Vec::new();
                if !text.is_empty() {
                    signals.push(Signal::Text(text));
                }
                if value["message"]["stopReason"] == "error"
                    || value["message"]["errorMessage"].is_string()
                {
                    let error = value["message"]["errorMessage"]
                        .as_str()
                        .unwrap_or("the Pi turn ended on an error");
                    *self.failure.lock().expect("run failure") = Some(failure(error));
                    signals.push(Signal::Text(format!(
                        "Pi turn error: {}",
                        super::claude::mask_secrets(error)
                    )));
                }
                signals
            }
            Some("tool_execution_start") => {
                let tool = value["toolName"].as_str().unwrap_or_default().to_owned();
                // Pi's bash tool carries its command as args.command,
                // so a chat reply or a send is recognised exactly as
                // the other adapters recognise theirs.
                let reply = value["args"]["command"]
                    .as_str()
                    .and_then(super::reply::detect);
                vec![Signal::ToolStarted {
                    id: value["toolCallId"].as_str().unwrap_or_default().into(),
                    summary: super::claude::tool_summary(&tool, &value["args"]),
                    tool,
                    reply,
                }]
            }
            Some("tool_execution_end") => {
                let output = session::message_text(&value["result"]["content"]);
                let (preview, lines) =
                    super::claude::output_preview(&output, super::claude::PREVIEW_LINES);
                vec![Signal::ToolCompleted {
                    id: value["toolCallId"].as_str().unwrap_or_default().into(),
                    ok: value["isError"] != true,
                    bytes: output.len(),
                    preview,
                    lines,
                    denial: None,
                }]
            }
            Some("compaction_start") => vec![Signal::CompactStarted],
            Some("compaction_end") => {
                let manual = value["reason"] == "manual";
                let mut signals = vec![Signal::CompactCompleted {
                    trigger: if manual { "manual" } else { "auto" }.to_owned(),
                    pre_tokens: value["result"]["tokensBefore"].as_u64(),
                    post_tokens: value["result"]["estimatedTokensAfter"].as_u64(),
                }];
                // A manual compaction was a queued input of its own,
                // and no agent run settles it. Automatic compaction
                // happens inside a run that settles itself.
                if manual && !self.streaming.load(Ordering::SeqCst) {
                    let error = value["errorMessage"].as_str();
                    signals.push(if value["aborted"] == true || error.is_some() {
                        result_with(
                            "error",
                            Some(failure(error.unwrap_or("the Pi compaction was aborted"))),
                        )
                    } else {
                        result("success")
                    });
                }
                signals
            }
            Some("extension_ui_request") => {
                let method = value["method"].as_str().unwrap_or_default();
                if matches!(method, "select" | "confirm" | "input" | "editor") {
                    vec![Signal::UnknownControlRequest {
                        request_id: value["id"].as_str().unwrap_or_default().into(),
                        subtype: format!("extension dialog {method}"),
                    }]
                } else {
                    // notify, setStatus, setWidget, setTitle and
                    // set_editor_text expect no response.
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn interrupt_line(&self, id: &str, _session: &str, _turn: Option<&str>) -> String {
        line(json!({"id": id, "type": "abort"}))
    }

    fn control_error_line(&self, id: &str, _error: &str) -> String {
        // The only control request Pi sends is an extension dialog,
        // and a cancellation is the answer its protocol defines for
        // a dismissed one. An invented error response would leave
        // the dialog, and the prompt behind it, waiting.
        line(json!({"type": "extension_ui_response", "id": id, "cancelled": true}))
    }

    fn permission_answer_line(
        &self,
        _id: &str,
        _allow: bool,
        _input: &Value,
        _message: &str,
        _requirement: Option<&Value>,
        _choices: &[super::claude::ApprovalChoice],
        _session: &str,
        _control_id: &str,
    ) -> Option<(String, bool)> {
        None // This harness never asks the wrapper, so no answer can be built.
    }

    fn asks_wrapper(&self, _arguments: &[String], _approvals: bool) -> bool {
        false
    }

    fn mask_secrets(&self, text: &str) -> String {
        super::claude::mask_secrets(text)
    }

    fn denial_text(&self, text: &str) -> String {
        super::claude::denial_text(text)
    }

    fn config_directory(&self) -> Option<PathBuf> {
        self.config_directory_in(&[], &[])
    }

    fn config_directory_in(&self, environment: &[String], unset_env: &[String]) -> Option<PathBuf> {
        // The sessions directory itself, because that is what a
        // transcript lookup needs and what the environment can move.
        let read = |name: &str| {
            effective_env_os(name, environment, unset_env)
                .map(|value| value.to_string_lossy().into_owned())
        };
        let home = read("HOME").map(PathBuf::from);
        session::sessions_directory(home.as_deref(), &read)
    }

    fn transcript_path(&self, cwd: &Path, session_id: &str, config: &Path) -> PathBuf {
        session::find_session(config, Some(cwd), session_id).unwrap_or_else(|| {
            config
                .join(session::session_directory_name(cwd))
                .join(format!("{session_id}.jsonl"))
        })
    }

    fn transcript_received(&self, _transcript: &Path, _uuid: &str) -> bool {
        // Pi records the prompt, never the caller's input id.
        false
    }

    fn transcript_received_for(&self, transcript: &Path, _uuid: &str, text: &str) -> bool {
        std::fs::read_to_string(transcript).is_ok_and(|contents| {
            contents
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|value| {
                    value["type"] == "message"
                        && value["message"]["role"] == "user"
                        && session::message_text(&value["message"]["content"]) == text
                })
        })
    }

    fn preview_lines(&self) -> usize {
        super::claude::PREVIEW_LINES
    }

    fn valid_session_id(&self, session_id: &str) -> bool {
        !session_id.is_empty()
            && session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
    }

    fn validate_arguments(&self, arguments: &[String]) -> Result<(), String> {
        for argument in arguments {
            let key = argument
                .split_once('=')
                .map_or(argument.as_str(), |(k, _)| k);
            if crate::harness::pi::conversation_selector(argument)
                || matches!(key, "--mode" | "--print" | "-p" | "--export")
            {
                return Err(format!(
                    "{key:?} is the wrapper's to set: a headless Pi runs --mode rpc on the \
                     session its record names, so remove it from the harness arguments"
                ));
            }
            if key.starts_with("--permission") || key == "--approvals" {
                return Err(
                    "Pi has no tool-approval policy, so there is nothing to approve or \
                     refuse; remove the approval option"
                        .into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Value {
        json!({"type":"response","id":STATE_ID,"command":"get_state","success":true,
               "data":{"sessionId":"s1","model":{"id":"m1"},"thinkingLevel":"medium",
                       "isStreaming":false}})
    }

    #[test]
    fn the_lifecycle_maps_onto_the_wrapper() {
        let pi = PiHarness::default();
        assert!(matches!(pi.parse(&state())[0], Signal::Init { .. }));
        assert_eq!(
            pi.launch_arguments(
                false,
                "s1",
                &[
                    "--model".into(),
                    "m1".into(),
                    "--effort".into(),
                    "none".into()
                ],
                true
            ),
            ["--mode", "rpc", "--session-id", "s1", "--model", "m1"],
            "the effort value must not survive as a positional prompt"
        );
        assert_eq!(
            pi.launch_arguments(true, "s1", &["--effort=high".into()], true),
            ["--mode", "rpc", "--session", "s1"]
        );
        let hello = pi.hello_lines(false, "s1", Path::new("/w"), Some("none"), &[], true);
        assert!(hello[1].contains("\"off\""), "{hello:?}");

        let line = pi.input_line("u1", "do it", "s1", None);
        // Every wire line ends at a newline: Pi reads a command
        // only there, and the wrapper writes lines verbatim.
        for wire in hello
            .iter()
            .chain([&line, &pi.interrupt_line("i", "s1", None)])
        {
            assert!(wire.ends_with('\n'), "{wire:?}");
        }
        assert!(!line.contains("streamingBehavior"), "{line}");
        assert!(matches!(
            pi.parse(
                &json!({"type":"response","command":"prompt","id":"u1","success":true,
                             "data":{"disposition":"started"}})
            )[0],
            Signal::Input {
                state: InputState::Started,
                ..
            }
        ));
        assert!(pi.parse(&json!({"type":"agent_start"})).is_empty());
        assert!(matches!(
            pi.parse(&json!({"type":"message_end","message":{"role":"assistant",
                             "content":[{"type":"text","text":"DONE: ok"}]}}))[0],
            Signal::Text(_)
        ));
        assert!(matches!(
            pi.parse(&json!({"type":"agent_settled","aborted":false}))[0],
            Signal::Result { ref subtype, .. } if subtype == "success"
        ));
    }

    #[test]
    fn dialogs_are_cancelled_at_once_and_approvals_never_wait() {
        let pi = PiHarness::default();
        // The live shape: the dialog arrived before the prompt's own
        // response, and a cancellation released both.
        for method in ["select", "confirm", "input", "editor"] {
            let signals = pi.parse(&json!({"type":"extension_ui_request","id":"d1",
                                           "method":method,"title":"Allow?"}));
            assert!(
                matches!(signals[0], Signal::UnknownControlRequest { ref request_id, .. }
                         if request_id == "d1"),
                "{method}: {signals:?}"
            );
        }
        assert_eq!(
            pi.control_error_line("d1", "unused"),
            "{\"cancelled\":true,\"id\":\"d1\",\"type\":\"extension_ui_response\"}\n"
        );
        for method in [
            "notify",
            "setStatus",
            "setWidget",
            "setTitle",
            "set_editor_text",
        ] {
            assert!(
                pi.parse(&json!({"type":"extension_ui_request","id":"f1","method":method}))
                    .is_empty(),
                "{method} expects no response"
            );
        }
        assert!(!pi.asks_wrapper(&[], true));
        assert_eq!(pi.capabilities()["approvals"], false);
    }

    #[test]
    fn queued_handled_and_refused_inputs_all_settle() {
        let pi = PiHarness::default();
        // Handled at idle: no run follows, so the adapter settles it.
        let _ = pi.input_line("u1", "/rpc-input", "s1", None);
        let signals = pi.parse(&json!({"type":"response","command":"prompt","id":"u1",
                                       "success":true,"data":{"disposition":"handled"}}));
        assert_eq!(signals.len(), 2, "{signals:?}");
        assert!(matches!(signals[1], Signal::Result { .. }));

        // A steering input queued mid-stream starts when Pi writes
        // the exact user message, and only then.
        pi.parse(&json!({"type":"agent_start"}));
        let line = pi.input_line("u2", "steer now", "s1", None);
        assert!(line.contains("\"streamingBehavior\":\"steer\""), "{line}");
        assert!(matches!(
            pi.parse(
                &json!({"type":"response","command":"prompt","id":"u2","success":true,
                             "data":{"disposition":"queued"}})
            )[0],
            Signal::Input {
                state: InputState::Queued,
                ..
            }
        ));
        assert!(pi
            .parse(&json!({"type":"message_end","message":{"role":"user","content":"other"}}))
            .is_empty());
        assert!(matches!(
            pi.parse(&json!({"type":"message_end","message":{"role":"user","content":"steer now"}}))[0],
            Signal::Input { ref uuid, state: InputState::Started } if uuid == "u2"
        ));
        // Refused while streaming returns to its lane; the running
        // turn is not ended by somebody else's refusal.
        let signals = pi.parse(&json!({"type":"response","command":"prompt","id":"u3",
                                       "success":false,"error":"busy"}));
        assert!(matches!(
            signals[0],
            Signal::Input {
                state: InputState::Cancelled,
                ..
            }
        ));
        pi.parse(&json!({"type":"agent_settled","aborted":true}));
        let signals = pi.parse(&json!({"type":"response","command":"prompt","id":"u4",
                                       "success":false,"error":"token=abc123 refused"}));
        assert!(matches!(signals[1], Signal::Text(ref t) if !t.contains("abc123")));
        assert!(matches!(signals[2], Signal::Result { ref subtype, .. } if subtype == "error"));
    }

    #[test]
    fn interrupt_compact_and_opening_failures_reach_the_wrapper() {
        let pi = PiHarness::default();
        assert!(pi.interrupt_line("i1", "s1", None).contains("\"abort\""));
        // The abort response answers the waiting interrupt caller.
        assert!(matches!(
            pi.parse(&json!({"type":"response","command":"abort","id":"i1","success":true}))[0],
            Signal::ControlResponse { ref request_id, .. } if request_id == "i1"
        ));
        assert!(matches!(
            pi.parse(&json!({"type":"agent_settled","aborted":true}))[0],
            Signal::Result { ref subtype, .. } if subtype == "error_during_execution"
        ));
        assert!(matches!(
            pi.parse(
                &json!({"type":"response","command":"get_state","success":false,
                             "error":"no session"})
            )[0],
            Signal::SessionOpenFailed { .. }
        ));
        assert!(matches!(
            pi.parse(
                &json!({"type":"response","command":"set_thinking_level","success":false,
                             "error":"bad level"})
            )[0],
            Signal::SessionConfigFailed { .. }
        ));

        assert!(pi
            .input_line("c1", "/compact", "s1", None)
            .contains("\"compact\""));
        assert!(matches!(
            pi.parse(&json!({"type":"compaction_start","reason":"manual"}))[0],
            Signal::CompactStarted
        ));
        let signals = pi.parse(
            &json!({"type":"compaction_end","reason":"manual","aborted":false,
                                       "result":{"tokensBefore":150000,
                                                 "estimatedTokensAfter":32000}}),
        );
        assert_eq!(
            signals.len(),
            2,
            "a manual compaction settles its input: {signals:?}"
        );
        pi.parse(&json!({"type":"agent_start"}));
        assert_eq!(
            pi.parse(
                &json!({"type":"compaction_end","reason":"threshold","aborted":false,
                             "result":{"tokensBefore":1}})
            )
            .len(),
            1,
            "automatic compaction does not end the run around it"
        );
        // A provider error rides the assistant message while
        // agent_settled carries none, so the settled run must still
        // file as a typed error, never a success (#3091).
        pi.parse(&json!({"type":"agent_start"}));
        pi.parse(&json!({"type":"message_end","message":{"role":"assistant",
                         "stopReason":"error","errorMessage":"529 overloaded","content":[]}}));
        assert!(matches!(
            pi.parse(&json!({"type":"agent_settled","aborted":false}))[0],
            Signal::Result { ref subtype, ref failure, turn_id: None, .. }
                if subtype == "error"
                    && failure.as_ref().is_some_and(|f| f.message.contains("529"))
        ));
        // The next clean run is a success again.
        pi.parse(&json!({"type":"agent_start"}));
        assert!(matches!(
            pi.parse(&json!({"type":"agent_settled","aborted":false}))[0],
            Signal::Result { ref subtype, failure: None, .. } if subtype == "success"
        ));
        // A bash chat reply is recognised like the other adapters'.
        assert!(matches!(
            pi.parse(&json!({"type":"tool_execution_start","toolCallId":"c1",
                             "toolName":"bash","args":{"command":"agentctl chat reply --text hi"}}))[0],
            Signal::ToolStarted { ref reply, .. } if reply.is_some()
        ));
        for bad in [
            "--session",
            "--mode=rpc",
            "--no-session",
            "--permission-mode",
        ] {
            assert!(pi.validate_arguments(&[bad.into()]).is_err(), "{bad}");
        }
        assert!(pi.validate_arguments(&["--no-mcp".into()]).is_ok());
    }
}
