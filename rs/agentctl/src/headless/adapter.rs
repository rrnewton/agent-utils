//! The headless harness-adapter seam (`#1232 headless-harness-adapters`).
//!
//! The wrapper owns the durable queue, the typed event log, approvals and
//! recovery; everything that differs between harnesses lives behind this
//! trait: launch arguments, the wire form of one queued input, translation
//! of harness output into [`Signal`]s, control lines, and the transcript
//! that proves an input was received. [`super::claude`] is the first
//! implementation, and Muse, Pi, Antigravity and Codex follow it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::claude::{self, Signal};
use super::{agy, codex, muse, pi};

/// What a harness transcript proves about one queued input (#2668).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptVerdict {
    /// A turn for the input began: the model has it.
    Received,
    /// No turn ever began for the input: the model provably never read it.
    Absent,
    /// Neither can be proved; callers fail closed.
    Unknown,
}

/// Environment variable `name` as a launched harness sees it: this
/// process's value, then launch `environment` entries in order, then
/// `unset_env` removals — the order the wrapper applies them at spawn.
pub(crate) fn effective_env_os(
    name: &str,
    environment: &[String],
    unset_env: &[String],
) -> Option<std::ffi::OsString> {
    let mut value = std::env::var_os(name);
    for entry in environment {
        if let Some((key, entry_value)) = entry.split_once('=') {
            if key == name {
                value = Some(std::ffi::OsString::from(entry_value));
            }
        }
    }
    if unset_env.iter().any(|removed| removed == name) {
        value = None;
    }
    value
}

/// One headless harness the wrapper can drive. Adapters may keep
/// per-launch state (a protocol's server version, a session it confirmed),
/// so the wrapper holds one instance per agent, not a shared static.
pub trait HarnessAdapter: std::fmt::Debug + Send + Sync {
    /// Harness name as records and `agentctl capabilities` spell it.
    fn name(&self) -> &'static str;

    /// What `agentctl capabilities` reports for this harness.
    fn capabilities(&self) -> Value;

    /// Attach wrapper-local state after the wrapper has acquired its lock.
    fn for_run(
        &self,
        _directory: &Path,
        _session: &str,
    ) -> std::io::Result<Option<Arc<dyn HarnessAdapter>>> {
        Ok(None)
    }

    /// Antigravity assigns a native conversation separate from the wrapper ID.
    fn launch_session(&self, session: &str, resume: bool) -> std::io::Result<(String, bool)> {
        Ok((session.to_owned(), resume))
    }

    /// Persist or verify the native conversation before delivering an input.
    fn record_init_session(&self, _session: &str) -> std::io::Result<()> {
        Ok(())
    }

    /// Admit a single input per turn, without batching or mid-turn input.
    fn serial_turns(&self) -> bool {
        false
    }

    /// Whether this protocol implements an interrupt command.
    fn supports_interrupt(&self) -> bool {
        true
    }

    /// The harness executable the wrapper runs when none is named.
    fn default_binary(&self) -> &'static str;

    /// Arguments after the harness command for one launch: the protocol
    /// arguments, the session argument (`resume` when a transcript already
    /// proves the session), and the operator arguments as this harness
    /// takes them.
    fn launch_arguments(
        &self,
        resume: bool,
        session: &str,
        arguments: &[String],
        approvals: bool,
    ) -> Vec<String>;

    /// Lines the wrapper writes as soon as the harness starts, before any
    /// queued input (a protocol handshake, a session open). `arguments`
    /// are the operator arguments `launch_arguments` was given. Most
    /// harnesses need none.
    fn hello_lines(
        &self,
        resume: bool,
        session: &str,
        cwd: &Path,
        effort: Option<&str>,
        arguments: &[String],
        approvals: bool,
    ) -> Vec<String> {
        let _ = (resume, session, cwd, effort, arguments, approvals);
        Vec::new()
    }

    /// Lines the wrapper writes once the harness's session has opened
    /// (its first [`Signal::Init`]), before any queued input: settings a
    /// protocol can only apply to an open session. Most harnesses need none.
    fn session_opened_lines(
        &self,
        session: &str,
        effort: Option<&str>,
        arguments: &[String],
        approvals: bool,
    ) -> Vec<String> {
        let _ = (session, effort, arguments, approvals);
        Vec::new()
    }

    /// Warnings about one launch the wrapper logs at spawn, such as
    /// operator arguments this harness's launch left off. Most have none.
    fn launch_warnings(&self, arguments: &[String]) -> Vec<String> {
        let _ = arguments;
        Vec::new()
    }

    /// Whether queued inputs must wait for the harness's first
    /// [`Signal::Init`] (a handshake has to open the session first).
    fn needs_init_before_input(&self) -> bool {
        false
    }

    /// Whether an [`Signal::Init`] opens a turn. Claude Code emits
    /// `system/init` at the start of every turn; a session host that
    /// reports its session once at open (Muse) does not.
    fn init_begins_turn(&self) -> bool {
        true
    }

    /// Whether the session an [`Signal::Init`] names replaces the
    /// recorded one. Most harnesses run the session agentctl minted, so
    /// an init naming another proves nothing worth recording; Codex
    /// mints its own thread on the first turn, and that thread is the
    /// lane's session from then on.
    fn adopts_discovered_session(&self) -> bool {
        false
    }

    /// Whether the wrapper may write an input while a turn runs. A
    /// per-turn subprocess takes no steering, and an input handed to
    /// its relay mid-turn can't be recalled: a tombstone, an expiry, a
    /// supersede and a bare interrupt's hold would all become no-ops
    /// for the whole turn. Such lanes keep every input in the durable
    /// queue until the turn ends, where that machinery still applies.
    fn takes_mid_turn_input(&self) -> bool {
        true
    }

    /// Whether the recorded session is still a placeholder agentctl
    /// minted, not one the harness has. Only a harness that mints its
    /// own session answers true, and only until the wrapper adopts
    /// the real one in memory.
    fn session_is_pending(&self) -> bool {
        false
    }

    /// The wrapper adopted the session the harness minted, in memory
    /// at least: the placeholder is gone whatever the record write
    /// did, so a relaunch resumes the real session rather than an id
    /// that never existed.
    fn note_discovered_session(&self) {}

    /// How long an idle lane may take to start an input it acknowledged,
    /// when the harness needs more than the wrapper's default. A
    /// per-turn subprocess whose launcher does its own setup is the case.
    fn ack_deadline(&self) -> Option<std::time::Duration> {
        None
    }

    /// A fresh caller-chosen input identifier.
    fn new_input_id(&self) -> std::io::Result<String>;

    /// The wire form of one queued input. `effort` is the launch's declared
    /// reasoning effort, for harnesses that take it per input.
    fn input_line(&self, uuid: &str, text: &str, session: &str, effort: Option<&str>) -> String;

    /// What one parsed harness output value means to the wrapper.
    fn parse(&self, line: &Value) -> Vec<Signal>;

    /// The wire form that interrupts the running turn. `turn` is the
    /// exact turn the harness reported started and has not finished
    /// (#3091), never a written-but-unstarted input.
    fn interrupt_line(&self, request_id: &str, session: &str, turn: Option<&str>) -> String;

    /// Whether an interrupt must name that exact turn. Muse serve
    /// resolves an omitted `turnId` to whatever runs at admission, so
    /// the wrapper refuses instead of interrupting a turn it cannot
    /// name; Claude Code's control request and the exec relay have no
    /// turn name to give.
    fn interrupt_needs_turn(&self) -> bool {
        false
    }

    /// The wire form that refuses a control request the wrapper does not serve.
    fn control_error_line(&self, request_id: &str, error: &str) -> String;

    /// The wire form that answers permission prompt `request_id`, or
    /// `None` when this prompt offers no choice that carries the decision
    /// (#3473 agentctl-stuck-turn-selfheal). An adapter must never answer
    /// with an empty line: the wrapper used to write those empty bytes and
    /// log a denial the harness never saw, and the turn hung for a day and
    /// a half. `requirement` and `choices` carry the prompt's own decision
    /// stage and offered choices for harnesses whose answer names them,
    /// and `control_id` is the wrapper's own ID for this request, so the
    /// host's answer can be told from an input's. The boolean says
    /// whether the line carries `message` to the model; a reject choice
    /// that takes no feedback doesn't, so the wrapper queues the reason
    /// itself rather than letting a denial read as a bare failure.
    #[allow(clippy::too_many_arguments)]
    fn permission_answer_line(
        &self,
        request_id: &str,
        allow: bool,
        input: &Value,
        message: &str,
        requirement: Option<&Value>,
        choices: &[super::claude::ApprovalChoice],
        session: &str,
        control_id: &str,
    ) -> Option<(String, bool)>;

    /// A receipt written as soon as a permission prompt is presented,
    /// for harnesses whose wire separates presenting a prompt from
    /// deciding it (Muse's MSP presentation receipt).
    fn permission_receipt_line(
        &self,
        request: &super::claude::PermissionRequest,
    ) -> Option<String> {
        let _ = request;
        None
    }

    /// Whether this launch asks the wrapper (rather than nobody, or the
    /// harness itself) to answer permission prompts.
    fn asks_wrapper(&self, arguments: &[String], approvals: bool) -> bool;

    /// Replace values that look like credentials in `text`.
    fn mask_secrets(&self, text: &str) -> String;

    /// The refusal text the model reads for a denied call.
    fn denial_text(&self, text: &str) -> String;

    /// The harness configuration directory, for transcript lookups.
    fn config_directory(&self) -> Option<PathBuf>;

    /// The configuration directory under a launch environment: profile
    /// `launch_env`/`unset_env` can move where the harness really
    /// writes its transcript, so recovery must look where the harness
    /// was told to write, not where this process would (#2668 review).
    /// The default ignores the launch environment.
    fn config_directory_in(
        &self,
        _environment: &[String],
        _unset_env: &[String],
    ) -> Option<PathBuf> {
        self.config_directory()
    }

    /// The transcript of `session` running in `cwd`, when the harness keeps one.
    fn transcript_path(&self, cwd: &Path, session: &str, config: &Path) -> PathBuf;

    /// Whether the transcript proves the model received input `uuid`.
    fn transcript_received(&self, transcript: &Path, uuid: &str) -> bool;

    /// Whether the transcript proves the model received the input with
    /// this `uuid` and queue `text`. Harnesses whose journal records the
    /// submitted prompt but not the caller id (Muse serve) prove by
    /// prompt; the default is the id proof alone.
    fn transcript_received_for(&self, transcript: &Path, uuid: &str, _text: &str) -> bool {
        self.transcript_received(transcript, uuid)
    }

    /// Whether the transcript proves no turn ever began for the input
    /// with this `uuid` and queue `text` (#2668). `true` is a positive
    /// proof of absence: the transcript was genuinely consulted and
    /// holds no turn for the input, so the input may return to its
    /// pending lane. Any doubt — an unreadable or unlocatable
    /// transcript, a torn record, an ambiguous match — is `false`, and
    /// the caller fails closed. The default proves nothing.
    fn transcript_proves_absent(&self, _transcript: &Path, _uuid: &str, _text: &str) -> bool {
        false
    }

    /// Received, absent or unknown for one input, judged in one
    /// transcript read where the harness supports it (recovery over a
    /// crash-loop backlog must not re-read a large transcript per
    /// item). `written_at` is when the wrapper wrote the input (unix
    /// seconds), when the queue item records it: transcript activity
    /// that can only be ordered against the write (a queued-input
    /// record carrying no input id) is judged against it, and unknown
    /// ordering fails closed. The default composes the two proofs above
    /// and ignores the write time.
    fn transcript_verdict(
        &self,
        transcript: &Path,
        uuid: &str,
        text: &str,
        _written_at: Option<f64>,
    ) -> TranscriptVerdict {
        if self.transcript_received_for(transcript, uuid, text) {
            TranscriptVerdict::Received
        } else if self.transcript_proves_absent(transcript, uuid, text) {
            TranscriptVerdict::Absent
        } else {
            TranscriptVerdict::Unknown
        }
    }

    /// Whether this harness's transcript proof names the caller input
    /// id itself. A proof by submitted prompt alone (Muse serve)
    /// records a combined batch prompt, never a member's own text, so
    /// it cannot see batch members one by one: they are never returned
    /// on it (#2668 review).
    fn transcript_proof_names_input_id(&self) -> bool {
        false
    }

    /// Lines of each tool result kept as its preview by default.
    fn preview_lines(&self) -> usize;

    /// Whether `session` is a session identifier this harness accepts.
    fn valid_session_id(&self, session: &str) -> bool;

    /// Refuse operator arguments this harness cannot run headless.
    fn validate_arguments(&self, arguments: &[String]) -> Result<(), String>;
}

/// Every adapter this build can run headless, in report order. Each call
/// builds fresh instances: an adapter's per-launch state belongs to one
/// agent's wrapper.
#[must_use]
pub fn adapters() -> Vec<Arc<dyn HarnessAdapter>> {
    vec![
        Arc::new(claude::ClaudeHarness),
        Arc::new(muse::MuseHarness::serve()),
        Arc::new(pi::PiHarness::default()),
        Arc::new(agy::AgyHarness::default()),
        Arc::new(codex::CodexHarness::default()),
    ]
}

/// The adapter for harness `name`, when this build has one.
#[must_use]
pub fn adapter_for(name: &str) -> Option<Arc<dyn HarnessAdapter>> {
    adapters()
        .into_iter()
        .find(|adapter| adapter.name() == name)
}

/// Names of the harnesses this build can run headless.
#[must_use]
pub fn harness_names() -> Vec<&'static str> {
    adapters().iter().map(|adapter| adapter.name()).collect()
}

/// The declared reasoning effort in launch `arguments` (`--effort LEVEL`
/// or `--effort=LEVEL`), as `start` and `run-headless` record it (#1216).
#[must_use]
pub fn declared_effort(arguments: &[String]) -> Option<&str> {
    let mut iter = arguments.iter();
    while let Some(argument) = iter.next() {
        if argument == "--effort" {
            return iter.next().map(String::as_str);
        }
        if let Some(level) = argument.strip_prefix("--effort=") {
            return Some(level);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_names_match_the_adapters() {
        assert_eq!(harness_names(), ["claude", "muse", "pi", "agy", "codex"]);
        assert!(adapter_for("claude").is_some());
        assert!(adapter_for("muse").is_some());
        assert!(adapter_for("pi").is_some());
        assert!(adapter_for("codex").is_some());
        assert!(adapter_for("agy").is_some());
        assert!(adapter_for("a-future-harness").is_none());
    }

    #[test]
    fn declared_effort_reads_both_spellings() {
        assert_eq!(
            declared_effort(&["--effort".into(), "high".into()]),
            Some("high")
        );
        assert_eq!(declared_effort(&["--effort=max".into()]), Some("max"));
        assert_eq!(declared_effort(&["--model".into(), "m".into()]), None);
    }
}
