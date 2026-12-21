//! Antigravity's print-mode NDJSON stream.
//!
//! The process assigns its own conversation ID. The wrapper has a separate
//! generation ID, which selects an immutable binding in the agent directory.
//! The binding is written before the first queued prompt can leave the wrapper.

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::adapter::HarnessAdapter;
use super::claude::{self, InputState, Signal, TurnFailure};

#[derive(Debug, Default)]
pub struct AgyHarness {
    binding: Option<PathBuf>,
    stream: Mutex<Stream>,
}

#[derive(Debug, Default)]
struct Stream {
    conversation: Option<String>,
    input: Option<Input>,
    last_user_step: Option<u64>,
}

#[derive(Debug)]
struct Input {
    uuid: String,
    started: bool,
}

fn protocol_error(message: &str) -> Vec<Signal> {
    vec![Signal::ProtocolFailure(message.to_owned())]
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn valid_id(value: &str) -> bool {
    claude::is_uuid(value) && value == value.to_ascii_lowercase()
}

impl AgyHarness {
    fn binding_path(&self) -> io::Result<&Path> {
        self.binding
            .as_deref()
            .ok_or_else(|| io::Error::other("Antigravity session binding is not configured"))
    }

    fn read_binding(&self) -> io::Result<Option<String>> {
        let path = self.binding_path()?;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > 128 {
            return Err(io::Error::other(
                "invalid Antigravity conversation binding file",
            ));
        }
        let mut contents = String::new();
        file.take(129).read_to_string(&mut contents)?;
        let binding: String = serde_json::from_str(&contents).map_err(io::Error::other)?;
        if !valid_id(&binding) {
            return Err(io::Error::other(
                "invalid Antigravity conversation ID in binding",
            ));
        }
        Ok(Some(binding))
    }
}

impl HarnessAdapter for AgyHarness {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn capabilities(&self) -> Value {
        json!({
            "schema": "agentctl-harness-capabilities/v1",
            "harness": "agy",
            "tested_harness_version": "1.6.1",
            "transport": "stream-json",
            "persistent": true,
            "resume": "bound-conversation-id",
            "input_lifecycle": "serial-user-step",
            "mid_turn_input": false,
            "self_started_turns": false,
            "send_boundary": "acceptance",
            "settle_on": "started",
            "streams_text": "final-response",
            "interrupt": false,
            "cancel_queued": false,
            "approvals": false
        })
    }

    fn for_run(
        &self,
        directory: &Path,
        session: &str,
    ) -> io::Result<Option<Arc<dyn HarnessAdapter>>> {
        if !valid_id(session) {
            return Err(io::Error::other("invalid Antigravity wrapper session ID"));
        }
        Ok(Some(Arc::new(Self {
            binding: Some(directory.join(format!("agy-conversation-{session}.json"))),
            stream: Mutex::default(),
        })))
    }

    fn launch_session(&self, session: &str, _resume: bool) -> io::Result<(String, bool)> {
        Ok(self.read_binding()?.map_or_else(
            || (session.to_owned(), false),
            |conversation| (conversation, true),
        ))
    }

    fn record_init_session(&self, session: &str) -> io::Result<()> {
        if !valid_id(session) {
            return Err(io::Error::other(
                "Antigravity init carried an invalid conversation ID",
            ));
        }
        match self.read_binding()? {
            Some(bound) if bound == session => {}
            Some(_) => {
                return Err(io::Error::other(
                    "Antigravity init changed the bound conversation ID",
                ));
            }
            None => agent_queue::fsio::atomic_json_create(self.binding_path()?, &json!(session))?,
        }
        self.stream
            .lock()
            .expect("Antigravity stream lock")
            .conversation = Some(session.to_owned());
        Ok(())
    }

    fn default_binary(&self) -> &'static str {
        "agy"
    }

    fn launch_arguments(
        &self,
        resume: bool,
        session: &str,
        arguments: &[String],
        _approvals: bool,
    ) -> Vec<String> {
        *self.stream.lock().expect("Antigravity stream lock") = Stream::default();
        let mut argv: Vec<String> = [
            "--print=",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if resume {
            argv.extend(["--conversation".to_owned(), session.to_owned()]);
        }
        argv.extend_from_slice(arguments);
        argv
    }

    fn needs_init_before_input(&self) -> bool {
        true
    }

    fn init_begins_turn(&self) -> bool {
        false
    }

    fn serial_turns(&self) -> bool {
        true
    }

    fn supports_interrupt(&self) -> bool {
        false
    }

    fn new_input_id(&self) -> io::Result<String> {
        claude::random_uuid()
    }

    fn input_line(
        &self,
        uuid: &str,
        prompt: &str,
        _session: &str,
        _effort: Option<&str>,
    ) -> String {
        self.stream.lock().expect("Antigravity stream lock").input = Some(Input {
            uuid: uuid.to_owned(),
            started: false,
        });
        json!({"event": "user", "message": {"role": "user", "content": prompt}}).to_string()
    }

    fn parse(&self, line: &Value) -> Vec<Signal> {
        let mut stream = self.stream.lock().expect("Antigravity stream lock");
        match text(&line["event"]) {
            "init" => {
                if stream.conversation.is_some() {
                    return protocol_error("Antigravity sent another init on an open stream");
                }
                let init = &line["init"];
                let permission_mode = text(&init["permission_mode"]);
                if permission_mode != "always-proceed" {
                    return protocol_error(
                        "Antigravity stream did not report the configured noninteractive permission mode",
                    );
                }
                vec![Signal::Init {
                    version: String::new(),
                    model: text(&init["model"]).to_owned(),
                    permission_mode: permission_mode.to_owned(),
                    session: text(&line["conversation_id"]).to_owned(),
                    tools: init["tools"].as_array().map_or(0, Vec::len),
                }]
            }
            "step_update" => {
                let step = &line["step_update"];
                if stream.conversation.as_deref() != step["conversation_id"].as_str()
                    || stream.conversation.is_none()
                {
                    return protocol_error("Antigravity step belongs to an unbound conversation");
                }
                if step["step_type"] != "user_input" || step["state"] != "DONE" {
                    return Vec::new();
                }
                let Some(index) = step["step_index"].as_u64() else {
                    return protocol_error("Antigravity user step lacks an index");
                };
                if stream.last_user_step.is_some_and(|last| index <= last) {
                    return Vec::new();
                }
                let Some(input) = stream.input.as_mut().filter(|input| !input.started) else {
                    return protocol_error(
                        "Antigravity started a turn without a matching queued input",
                    );
                };
                input.started = true;
                let uuid = input.uuid.clone();
                stream.last_user_step = Some(index);
                vec![Signal::Input {
                    uuid,
                    state: InputState::Started,
                }]
            }
            "result" => {
                let result = &line["result"];
                let Some(conversation) = stream.conversation.as_deref() else {
                    return protocol_error(
                        "Antigravity returned a result before binding a conversation",
                    );
                };
                if result["conversation_id"].as_str() != Some(conversation) {
                    return protocol_error("Antigravity result belongs to another conversation");
                }
                let Some(input) = stream.input.take() else {
                    return protocol_error("Antigravity returned a result with no queued turn");
                };
                result_signals(result, input)
            }
            _ => Vec::new(),
        }
    }

    fn interrupt_line(&self, _id: &str, _session: &str, _turn: Option<&str>) -> String {
        String::new()
    }

    fn control_error_line(&self, _id: &str, _error: &str) -> String {
        String::new()
    }

    fn permission_answer_line(
        &self,
        _id: &str,
        _allow: bool,
        _input: &Value,
        _message: &str,
        _requirement: Option<&Value>,
        _choices: &[(String, String, String)],
        _session: &str,
    ) -> String {
        String::new()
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
        None
    }

    fn transcript_path(&self, _cwd: &Path, _session: &str, _config: &Path) -> PathBuf {
        // The protocol does not provide a transcript that proves this input ID.
        PathBuf::new()
    }

    fn transcript_received(&self, _transcript: &Path, _uuid: &str) -> bool {
        false
    }

    fn preview_lines(&self) -> usize {
        4
    }

    fn valid_session_id(&self, session: &str) -> bool {
        valid_id(session)
    }

    fn validate_arguments(&self, arguments: &[String]) -> Result<(), String> {
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            match argument.as_str() {
                "--dangerously-skip-permissions" | "--sandbox" => {}
                "--model" | "--effort" | "--mode" | "--settings" => {
                    let Some(value) = arguments.next().filter(|value| !value.starts_with("--"))
                    else {
                        return Err(format!("Antigravity argument {argument:?} needs a value"));
                    };
                    if argument == "--effort"
                        && !matches!(
                            value.as_str(),
                            "none" | "low" | "medium" | "high" | "xhigh" | "max"
                        )
                    {
                        return Err(format!("unsupported Antigravity headless effort {value:?}"));
                    }
                }
                _ => {
                    return Err(format!(
                        "unsupported Antigravity headless argument {argument:?}"
                    ));
                }
            }
        }
        Ok(())
    }
}

fn result_signals(result: &Value, input: Input) -> Vec<Signal> {
    let status = text(&result["status"]);
    if status.is_empty() {
        return protocol_error("Antigravity result lacks a terminal status");
    }
    let success = status == "SUCCESS";
    let response = result["response"].as_str();
    if success && (!input.started || response.is_none()) {
        return protocol_error("Antigravity reported success without a started turn and response");
    }
    let mut signals = Vec::new();
    if let Some(response) = response.filter(|_| success) {
        signals.push(Signal::Text(response.to_owned()));
    }
    let failure = (!success).then(|| {
        let error = &result["error"];
        let message = error
            .as_str()
            .or_else(|| error["message"].as_str())
            .filter(|message| !message.is_empty())
            .unwrap_or(status);
        let code = error["code"].as_str().unwrap_or(status);
        let http_status = error["http_status"].as_u64();
        let class = match (code, http_status) {
            ("RESOURCE_EXHAUSTED", _) => "quota",
            ("RATE_LIMITED", _) | (_, Some(429)) => "rate_limit",
            ("UNAUTHENTICATED", _) | (_, Some(401)) => "auth",
            _ => "provider",
        };
        TurnFailure {
            class: class.to_owned(),
            kind: Some(super::events::excerpt(code, 80)),
            message: super::events::excerpt(&claude::mask_secrets(message), claude::DETAIL_BYTES),
            retryable: None,
            http_status,
            quota: None,
            request_denied: None,
        }
    });
    signals.push(Signal::Result {
        turn_id: Some(input.uuid),
        subtype: if success {
            "success"
        } else {
            "error_during_execution"
        }
        .to_owned(),
        duration_ms: result["duration_seconds"]
            .as_f64()
            .filter(|seconds| *seconds >= 0.0)
            .map(|seconds| (seconds * 1000.0) as u64),
        usage: result["usage"].clone(),
        cost_usd: None,
        denials: Vec::new(),
        failure,
    });
    signals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_cross_conversation_and_unstarted_success() {
        let adapter = AgyHarness::default();
        let conversation = "21111111-2222-4333-8444-555555555555";
        adapter.stream.lock().unwrap().conversation = Some(conversation.to_owned());
        adapter.input_line("input-1", "probe", "", None);
        let other = json!({"event": "result", "result": {
            "conversation_id": "31111111-2222-4333-8444-555555555555",
            "status": "SUCCESS", "response": "wrong",
        }});
        assert!(matches!(
            adapter.parse(&other).as_slice(),
            [Signal::ProtocolFailure(_)]
        ));
        let unstarted = json!({"event": "result", "result": {
            "conversation_id": conversation, "status": "SUCCESS", "response": "unstarted",
        }});
        assert!(matches!(
            adapter.parse(&unstarted).as_slice(),
            [Signal::ProtocolFailure(_)]
        ));
    }

    #[test]
    fn reserves_stream_and_conversation_arguments() {
        let adapter = AgyHarness::default();
        for flag in [
            "--conversation",
            "--input-format",
            "--output-format",
            "--print",
        ] {
            assert!(adapter
                .validate_arguments(&[flag.to_owned(), "value".to_owned()])
                .is_err());
        }
    }
}
