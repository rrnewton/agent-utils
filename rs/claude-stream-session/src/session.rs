//! One persistent `claude -p --input-format stream-json` process, driven turn by turn.
//!
//! The process stays warm across [`Session::complete`] calls, so a caller pays process
//! startup once instead of per turn. A turn that finds the process dead fails by name and
//! the next call respawns; recycling policy (turns, tokens) belongs to the caller's pool,
//! which reads [`Session::turns`] and [`Session::tokens`] and drops the session.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::protocol;

/// How to start one session process.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// The harness program (a path, for tests and non-default installs).
    pub program: String,
    /// Model passed as `--model`, when set.
    pub model: Option<String>,
    /// Effort passed as `--effort`, when set.
    pub effort: Option<String>,
    /// Extra operator arguments, validated against [`protocol::RESERVED_ARGUMENTS`].
    pub arguments: Vec<String>,
    /// Optional explicit full argv override (for stream-json harnesses such as `agy` whose
    /// CLI flags differ from `claude`'s). When `Some`, `program` is invoked with these exact
    /// arguments instead of `protocol::protocol_arguments()` + `--tools ""`.
    pub raw_argv: Option<Vec<String>>,
    /// Optional working directory for the child process (e.g. an empty sandbox directory).
    pub working_dir: Option<PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            program: "claude".to_owned(),
            model: None,
            effort: None,
            arguments: Vec::new(),
            raw_argv: None,
            working_dir: None,
        }
    }
}

/// One completed turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    /// The assistant text of the turn, blocks joined in order.
    pub text: String,
    /// Total tokens the turn reported (input + output), when it reported usage.
    pub tokens: Option<u64>,
}

/// Why a turn could not complete.
#[derive(Debug)]
pub enum Error {
    /// The session process could not be started or written to.
    Spawn(std::io::Error),
    /// The session process ended before the turn's `result` line.
    Died,
    /// The harness answered with an error result.
    Refused(String),
    /// The harness output could not be understood.
    Shape(String),
    /// The turn did not finish within the configured deadline.
    Timeout(Duration),
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(error) => write!(formatter, "session could not start: {error}"),
            Self::Died => write!(formatter, "session ended mid-turn"),
            Self::Refused(message) => write!(formatter, "session refused: {message}"),
            Self::Shape(message) => {
                write!(formatter, "session answered unusably: {message}")
            }
            Self::Timeout(limit) => {
                write!(formatter, "session timed out after {}s", limit.as_secs())
            }
        }
    }
}

impl std::error::Error for Error {}

/// A warm session process. Not `Sync`: one turn at a time, in call order.
pub struct Session {
    config: SessionConfig,
    session_id: String,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout_rx: Option<Receiver<String>>,
    turns: u64,
    tokens: u64,
}

impl Session {
    /// Start the process now, so the first turn does not pay startup.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when the program cannot be started, or a plain message when the
    /// configured arguments are reserved.
    pub fn spawn(config: SessionConfig) -> Result<Self, Error> {
        if config.raw_argv.is_none() {
            protocol::validate_arguments(&config.arguments).map_err(Error::Shape)?;
        }
        let session_id = protocol::random_uuid().map_err(Error::Spawn)?;
        let mut session = Self {
            config,
            session_id,
            child: None,
            stdin: None,
            stdout_rx: None,
            turns: 0,
            tokens: 0,
        };
        session.start()?;
        Ok(session)
    }

    fn start(&mut self) -> Result<(), Error> {
        let argv = if let Some(raw) = &self.config.raw_argv {
            raw.clone()
        } else {
            let mut argv = protocol::protocol_arguments();
            argv.extend(protocol::effective_arguments(&self.config.arguments, false));
            // A summariser session never runs tools: an empty tool list, always.
            argv.push("--tools".to_owned());
            argv.push(String::new());
            if let Some(model) = &self.config.model {
                argv.push("--model".to_owned());
                argv.push(model.clone());
            }
            if let Some(effort) = &self.config.effort {
                argv.push("--effort".to_owned());
                argv.push(effort.clone());
            }
            argv
        };
        let mut cmd = Command::new(&self.config.program);
        cmd.args(&argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(dir) = &self.config.working_dir {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(Error::Spawn)?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        self.child = Some(child);
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            self.kill();
            return Err(Error::Died);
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
        Ok(())
    }

    fn kill(&mut self) {
        self.stdin.take();
        self.stdout_rx.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Whether the process is still running.
    pub fn alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Turns completed on this process.
    #[must_use]
    pub fn turns(&self) -> u64 {
        self.turns
    }

    /// Tokens reported across this process's turns.
    #[must_use]
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// Run one turn and return its text, respawning first if the process died.
    ///
    /// # Errors
    ///
    /// [`Error`] when the process cannot run or the turn fails; a dead process fails the
    /// in-flight turn as [`Error::Died`] rather than silently replaying it.
    pub fn complete(&mut self, prompt: &str) -> Result<Turn, Error> {
        self.complete_with_timeout(prompt, None)
    }

    /// Run one turn with an optional wall-clock timeout; kills the child on timeout.
    ///
    /// # Errors
    ///
    /// [`Error::Timeout`] if the turn does not complete within `timeout`.
    pub fn complete_with_timeout(
        &mut self,
        prompt: &str,
        timeout: Option<Duration>,
    ) -> Result<Turn, Error> {
        if !self.alive() {
            self.kill();
            self.start()?;
        }
        let uuid = protocol::random_uuid().map_err(Error::Spawn)?;
        let line = protocol::input_line(&uuid, prompt, &self.session_id);
        let stdin = self.stdin.as_mut().ok_or(Error::Died)?;
        stdin.write_all(line.as_bytes()).map_err(|_| Error::Died)?;
        stdin.flush().map_err(|_| Error::Died)?;

        let deadline = timeout.map(|limit| Instant::now() + limit);
        let mut text = String::new();
        let mut tokens = None;
        loop {
            let raw = {
                let rx = self.stdout_rx.as_ref().ok_or(Error::Died)?;
                match deadline {
                    Some(end) => {
                        let remaining = end.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            self.kill();
                            return Err(Error::Timeout(timeout.unwrap_or_default()));
                        }
                        match rx.recv_timeout(remaining) {
                            Ok(line) => line,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                self.kill();
                                return Err(Error::Timeout(timeout.unwrap_or_default()));
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Died),
                        }
                    }
                    None => rx.recv().map_err(|_| Error::Died)?,
                }
            };
            let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
                continue;
            };
            match value.get("type").and_then(Value::as_str) {
                Some("assistant") => {
                    if let Some(blocks) =
                        value.pointer("/message/content").and_then(Value::as_array)
                    {
                        for block in blocks {
                            if block.get("type").and_then(Value::as_str) == Some("text") {
                                if let Some(part) = block.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        text.push('\n');
                                    }
                                    text.push_str(part);
                                }
                            }
                        }
                    }
                }
                Some("result") => {
                    if let Some(usage) = value.get("usage") {
                        let total = usage.get("total_tokens").and_then(Value::as_u64);
                        tokens = total.or_else(|| {
                            let sum =
                                |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
                            Some(sum("input_tokens") + sum("output_tokens"))
                        });
                    }
                    let is_error = value
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let subtype = value.get("subtype").and_then(Value::as_str);
                    let ok = !is_error && (subtype == Some("success") || subtype.is_none());
                    if ok {
                        if text.is_empty() {
                            if let Some(result) = value
                                .get("result")
                                .or_else(|| value.get("response"))
                                .and_then(Value::as_str)
                            {
                                text = result.to_owned();
                            }
                        }
                        self.turns += 1;
                        if let Some(tokens) = tokens {
                            self.tokens += tokens;
                        }
                        return Ok(Turn { text, tokens });
                    }
                    let message = value
                        .get("result")
                        .or_else(|| value.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or("error result")
                        .to_owned();
                    return Err(Error::Refused(message));
                }
                Some("error") => {
                    let message = value
                        .get("message")
                        .or_else(|| value.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or("error result")
                        .to_owned();
                    return Err(Error::Refused(message));
                }
                _ => {}
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}
