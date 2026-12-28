//! Durable, serialized messaging for interactive agents hosted by Herdr.
//!
//! This module owns durable FIFO files, target validation, idle/done readiness, atomic multiline
//! submission, working-state confirmation, and at-most-once quarantine after an ambiguous pane
//! injection. Queue and target locks use the command's stable, package-independent disk format.

use std::borrow::Cow;
use std::ffi::CString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

#[cfg(test)]
pub(crate) use agent_queue::fsio::DIRECTORY_SYNC_HOOK;
use agent_queue::fsio::{transition, LockRank, RankedLock, Waiter};
#[cfg(test)]
use agent_queue::queue::json_paths;
pub use agent_queue::queue::CancelOutcome;
pub use agent_queue::queue::MessageState as QueueMessageState;
use agent_queue::queue::{
    delivery_attempts, failed_metadata, identifiers, identifiers_if_directory, load_message,
    message_id_from_path, pending_in_queue_order, quarantine_raw, recover_inflight,
    repend_stranded_inflight, set_aside, set_aside_reason, unix_seconds,
    DirectoryIdentity as QueueDirectoryIdentity, Lane, QueueDirectories, TYPING_EVIDENCE_KEYS,
};
pub use agent_queue::schema::SendKind;
use fs2::FileExt;
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::client::{AgentPaneInfo, CustomProcessIdentity, HerdrClient, Pane};
use crate::error::{AdapterError, AdapterErrorKind, EXIT_BUSY, EXIT_TIMEOUT};
use crate::submission::{PromptTerminal, Submission};

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// #731 agentctl-paste-tail-flush: the minimum quiet gap between two
/// deliveries of one burst to the same pane, and the bound on waiting for
/// the harness to accept the previous one (editor empty) before typing
/// the next. Bursts typed back-to-back are what split multi-line pastes.
const BURST_MIN_GAP: Duration = Duration::from_millis(250);
const BURST_ACCEPT_BOUND: Duration = Duration::from_secs(10);

/// Identity assertions for one already-running interactive Herdr agent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Target {
    /// Exact pane identifier, when known.
    pub pane_id: Option<String>,
    /// Agent name associated with the stable session value, when known.
    pub session_agent: Option<String>,
    /// Stable interactive-agent session value, when known.
    pub session_value: Option<String>,
    /// Expected live agent implementation.
    pub expected_agent: Option<String>,
    /// Expected live workspace label.
    pub expected_workspace: Option<String>,
    /// Expected live working directory.
    pub expected_cwd: Option<PathBuf>,
}

/// Overall state produced by one queue drain.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueOutcome {
    /// Every valid prompt examined by this drain was confirmed delivered.
    Delivered,
    /// At least one prompt remains safely queued before injection.
    Pending,
    /// At least one prompt may have been injected and was quarantined rather than retried.
    PossiblySubmitted,
    /// Nothing was delivered and at least one prompt was set aside
    /// untyped (#3091): a cancelled send is not a delivered one.
    Cancelled,
    /// At least one prompt has no durable artifact in any queue
    /// state (#3091): it vanished, so nothing may claim it.
    Unknown,
}

impl QueueOutcome {
    /// Return the stable machine-readable spelling used by both packages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Pending => "pending",
            Self::PossiblySubmitted => "possibly_submitted",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

/// Structured outcome of one durable queue send or drain operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QueueResult {
    /// Identifier of the prompt created by `send`, or an empty string for a plain drain.
    pub message_id: String,
    /// Prompt identifiers whose working transition was confirmed.
    pub delivered: Vec<String>,
    /// Prompt identifiers retained in `failed` because retrying could be unsafe.
    pub quarantined: Vec<String>,
    /// Prompt identifiers that remain safe in `inbox`.
    pub pending: Vec<String>,
    /// Prompt identifiers set aside untyped in `cancelled/`: a tombstone named them, or their
    /// `not_after` passed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cancelled: Vec<String>,
    /// Prompt identifiers with no artifact in any state (#3091).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
    /// Prompt identifiers this send's `supersede_key` set aside untyped at enqueue: older
    /// pending copies of the same notice, retained in `cancelled/` as superseded.
    pub superseded: Vec<String>,
    /// Readiness or identity failure that stopped FIFO progress.
    pub blocked: Option<String>,
    /// The prompt `blocked` is about, when it names one: watch reports it with its age. Not part
    /// of the command's JSON output, which stays as other drainers of the queue print it.
    #[serde(skip)]
    pub blocked_id: Option<String>,
    /// Prompt identifiers in `delivered` that this drain didn't type: a filing the
    /// transcript check proved delivered, or one a processed record or another
    /// settlement already answered, so an earlier drain typed it (#2875). Watch
    /// needs the split, because counting those as typed this pass credits the pass
    /// with input it never sent (#1434). Not part of the command's JSON output, where
    /// `delivered` already names them.
    #[serde(skip)]
    pub reclassified: Vec<String>,
    /// Machine-readable aggregate state.
    pub outcome: QueueOutcome,
}

impl QueueResult {
    /// The prompts this drain itself typed and confirmed: `delivered` with the
    /// reclassified filings taken back out, one delivered copy per reclassified
    /// copy, so a prompt that was both reclassified and typed under a duplicate
    /// identifier still counts once for the typing.
    pub(crate) fn typed(&self) -> Vec<String> {
        let mut reclassified = self.reclassified.clone();
        self.delivered
            .iter()
            .filter(
                |id| match reclassified.iter().position(|other| other == *id) {
                    Some(index) => {
                        reclassified.remove(index);
                        false
                    }
                    None => true,
                },
            )
            .cloned()
            .collect()
    }

    /// Fold a later probe of the same drain into this result: what either probe
    /// settled stays settled, while the later probe decides what still waits and
    /// why it stopped. A drain that probes again must not lose the recovery or
    /// reclassification its first probe did (#1434).
    pub(crate) fn absorb(&mut self, later: Self) {
        // Proof can arrive between probes: an item an earlier probe
        // quarantined and this one reclassified isn't retained in failed/
        // any more, so that earlier copy leaves the list. What the later
        // probe itself quarantined stays, duplicate identifier or not.
        for id in &later.reclassified {
            if let Some(index) = self.quarantined.iter().position(|other| other == id) {
                self.quarantined.remove(index);
            }
        }
        self.delivered.extend(later.delivered);
        self.quarantined.extend(later.quarantined);
        self.cancelled.extend(later.cancelled);
        self.unknown.extend(later.unknown);
        self.superseded.extend(later.superseded);
        self.reclassified.extend(later.reclassified);
        self.pending = later.pending;
        self.blocked = later.blocked;
        self.blocked_id = later.blocked_id;
        // The interactive drain never fills `unknown`, but a vanished
        // item outranks every other state where one exists (#3091), so
        // folding probes may not downgrade it to a wait.
        self.outcome = if !self.unknown.is_empty() {
            QueueOutcome::Unknown
        } else if self.blocked.is_some() || !self.pending.is_empty() {
            // Work still queued is never Delivered (#3131): a retry
            // that typed one prompt judged nothing about the rest.
            QueueOutcome::Pending
        } else if self.quarantined.is_empty() {
            QueueOutcome::Delivered
        } else {
            QueueOutcome::PossiblySubmitted
        };
    }
}

/// Validated live-agent identity plus observational queue state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QueueStatus {
    /// Resolved live pane identifier.
    pub pane_id: String,
    /// Live interactive-agent implementation, when reported.
    pub agent: Option<String>,
    /// Native live Herdr agent state.
    pub agent_status: String,
    /// Herdr's own agent state before agentctl's screen-derived override, when one overrode
    /// it (#734 chat-status-disagreement); `agent_status` stays the derived state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub herdr_agent_status: Option<String>,
    /// Agent name from the stable session identity, when present.
    pub session_agent: Option<String>,
    /// Stable session value, when present.
    pub session_value: Option<String>,
    /// Owning workspace identifier.
    pub workspace_id: String,
    /// Live pane working directory.
    pub cwd: String,
    /// Prompt identifiers waiting safely before injection.
    pub pending: Vec<String>,
    /// Age in seconds of the oldest pending chat-bridge (owner) prompt, from
    /// its `queued_at` (#1372): other senders defer behind a pending chat
    /// prompt at most their own cap, then proceed or alarm, instead of
    /// deferring forever. Absent when no chat prompt waits or none records
    /// a queue time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_chat_age_seconds: Option<u64>,
    /// When the oldest pending chat prompt was queued (Unix milliseconds),
    /// beside its age so a reader can recompute the age at any later moment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_chat_queued_at_millis: Option<u64>,
    /// Age in seconds of the oldest pending prompt of any kind, from its
    /// `queued_at` (#1479): how long the queue's head has waited, beside when
    /// it was queued. Absent when nothing waits or nothing records a time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_age_seconds: Option<u64>,
    /// When the oldest pending prompt was queued (Unix milliseconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_queued_at_millis: Option<u64>,
    /// Pending prompts whose last refusal was `composer_unreadable`, with the
    /// recorded `delivery_error` detail. Empty for every other session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub composer_unreadable: Vec<ComposerUnreadablePending>,
    /// Pending prompts whose paste the pane has not drawn (an
    /// [`crate::submission::INPUT_STALLED_KIND`] refusal, #1085
    /// muse-send-staged-unsubmitted): the harness is not taking terminal input, the prompt is
    /// not delivered, and every prompt queued after it waits. Empty for every other session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub input_stalled: Vec<InputStalledPending>,
    /// The idle-gated slash a working pane holds ahead of ordinary
    /// prompts (#3180 codex-goal-pending-retype), from the live pane and
    /// the queue order. Absent while no slash has ordinary work behind it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_of_line_block: Option<HeadOfLineBlock>,
    /// Prompt identifiers behind the durable injection-intent barrier.
    pub inflight: Vec<String>,
    /// Prompt identifiers retained after malformed or ambiguous delivery.
    pub failed: Vec<String>,
    /// Failed entries with sender, first line and arrival label, newest
    /// first (#903 queue-failed-digest). Empty for every other session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_entries: Vec<crate::failed_digest::FailedEntry>,
}

/// One pending prompt held by an unreadable composer.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComposerUnreadablePending {
    /// Stable prompt identifier, also in `pending`.
    pub message_id: String,
    /// The recorded `delivery_error` detail (kind `composer_unreadable`).
    pub delivery_error: String,
}

/// The head-of-line block of [`QueueStatus::head_of_line_block`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct HeadOfLineBlock {
    /// The held slash prompt, also in `pending`.
    pub message_id: String,
    /// Its command word alone, never its arguments.
    pub command: String,
    /// Ordinary prompts queued behind it, which a drain passes it for.
    pub ordinary_behind: usize,
    /// The reason a drain recorded, or the same words composed here.
    pub reason: String,
}

/// One pending prompt whose paste the pane has not drawn: see [`QueueStatus::input_stalled`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InputStalledPending {
    /// Stable prompt identifier, also in `pending`.
    pub message_id: String,
    /// When its paste was typed and first found undrawn (Unix seconds), when recorded.
    pub stranded_at: Option<u64>,
    /// The recorded `delivery_error` detail.
    pub delivery_error: String,
}

/// One durable prompt that was not confirmed delivered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndeliveredMessage {
    /// Human-readable diagnostic.
    pub message: String,
    /// Stable prompt identifier.
    pub message_id: String,
    /// Durable artifact holding the prompt, or the queue root that
    /// holds no artifact for it (`Unknown`, #3091).
    pub artifact: PathBuf,
    /// Whether the prompt is still queued, so a later drain may type it (#2874
    /// agentctl-send-pending-no-recipient): sending it again under a new id would then
    /// deliver it twice. False when this send provably queued nothing, and
    /// for a prompt set aside or vanished, which no drain types.
    pub still_queued: bool,
    /// The prompt the drain that produced this outcome stopped on, when
    /// it named one, as [`QueueResult::blocked_id`] does. A send's own
    /// prompt may wait behind that one, and the probe loop's
    /// composer-unreadable backoff belongs to the blocked prompt rather
    /// than to the loop, so the loop needs to know when it changes
    /// (#3412 agentctl-muse-settings-notice). Internal, like
    /// `blocked_id`: the command's JSON doesn't carry it.
    pub blocked_id: Option<String>,
}

/// Typed failure outcomes for interactive-agent delivery.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentError {
    /// Herdr itself or its control protocol is unavailable.
    Client(AdapterError),
    /// Delivery could not proceed, with no more specific send outcome.
    Delivery(String),
    /// The named agent's record directory is proved absent under a
    /// registry that lists (#3094 bridge-herdr-path). Only that earns
    /// this type: a corrupt record, a pending rename, a directory that
    /// cannot be inspected, and an absent or unreadable registry or
    /// `agents/` parent stay delivery failures, and ordinary commands
    /// keep the delivery exit code.
    UnknownAgent(String),
    /// A guard refused the command before anything changed (exit 1,
    /// not busy: retrying unchanged refuses again).
    Refused(String),
    /// Nothing was injected; the durable prompt remains safe to retry.
    Pending(UndeliveredMessage),
    /// Injection may have succeeded; an automatic retry could duplicate a turn.
    PossiblySubmitted(UndeliveredMessage),
    /// The queue set the prompt aside untyped (#3091): not pending,
    /// because no later drain types it.
    Cancelled(UndeliveredMessage),
    /// The prompt has no artifact in any queue state (#3091): it
    /// vanished, so neither pending nor safe to retry may claim it.
    Unknown(UndeliveredMessage),
}

impl AgentError {
    fn delivery(message: impl Into<String>) -> Self {
        Self::Delivery(message.into())
    }

    /// Return the process status assigned to this failure.
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Client(error) => error.exit_code(),
            Self::Delivery(_) | Self::UnknownAgent(_) | Self::Pending(_) => EXIT_BUSY,
            Self::Refused(_) => 1,
            Self::PossiblySubmitted(_) => EXIT_TIMEOUT,
            Self::Cancelled(_) => RECEIPT_SET_ASIDE,
            Self::Unknown(_) => RECEIPT_UNKNOWN,
        }
    }

    /// Return the durable message details for typed send outcomes.
    #[must_use]
    pub const fn undelivered(&self) -> Option<&UndeliveredMessage> {
        match self {
            Self::Pending(message)
            | Self::PossiblySubmitted(message)
            | Self::Cancelled(message)
            | Self::Unknown(message) => Some(message),
            Self::Client(_) | Self::Delivery(_) | Self::UnknownAgent(_) | Self::Refused(_) => None,
        }
    }

    /// Return the stable machine-readable outcome for typed send failures.
    #[must_use]
    pub const fn outcome(&self) -> Option<QueueOutcome> {
        match self {
            Self::Client(_) | Self::Delivery(_) | Self::UnknownAgent(_) | Self::Refused(_) => None,
            Self::Pending(_) => Some(QueueOutcome::Pending),
            Self::PossiblySubmitted(_) => Some(QueueOutcome::PossiblySubmitted),
            Self::Cancelled(_) => Some(QueueOutcome::Cancelled),
            Self::Unknown(_) => Some(QueueOutcome::Unknown),
        }
    }

    /// Report whether repeating the same send is known to be safe: only when nothing was typed
    /// AND the prompt is not still queued (#2874 agentctl-send-pending-no-recipient). A pending
    /// prompt left in its queue is typed by a later drain, so a resend under a new id would
    /// deliver it twice; `still_queued` and the `receipt` command say where it is instead.
    #[must_use]
    pub const fn safe_to_retry(&self) -> bool {
        matches!(self, Self::Pending(message) if !message.still_queued)
    }

    /// Whether the prompt of a typed send outcome is still queued for a later drain.
    #[must_use]
    pub const fn still_queued(&self) -> bool {
        match self {
            Self::Pending(message) => message.still_queued,
            // Filed, set-aside and vanished prompts are never typed again.
            Self::PossiblySubmitted(_)
            | Self::Cancelled(_)
            | Self::Unknown(_)
            | Self::Client(_)
            | Self::Delivery(_)
            | Self::UnknownAgent(_)
            | Self::Refused(_) => false,
        }
    }

    /// The resend decision for a typed send outcome, in words a sender acts on: never resend a
    /// queued or possibly-submitted prompt under a new id; resend one that provably queued
    /// nothing.
    #[must_use]
    pub fn resend(&self) -> &'static str {
        match self {
            Self::Pending(message) if message.still_queued => {
                "do not resend: it is still queued and a later drain types it; follow it with \
                 the receipt command"
            }
            Self::Pending(_) => "resend: nothing was queued or typed",
            Self::PossiblySubmitted(_) => {
                "do not resend blindly: it may have been typed; the receipt command says whether \
                 it reached the pane"
            }
            Self::Cancelled(_) => {
                "do not expect delivery: the queue set it aside untyped; the receipt \
                 command says why, and a new send is a new decision"
            }
            Self::Unknown(_) => {
                "do not resend blindly: the queue holds no artifact for it in any \
                 state, so check the receipt command before sending anything again"
            }
            Self::Client(_) | Self::Delivery(_) | Self::UnknownAgent(_) | Self::Refused(_) => {
                "see the error"
            }
        }
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(error) => fmt::Display::fmt(error, formatter),
            Self::Delivery(message) | Self::UnknownAgent(message) | Self::Refused(message) => {
                formatter.write_str(message)
            }
            Self::Pending(message)
            | Self::PossiblySubmitted(message)
            | Self::Cancelled(message)
            | Self::Unknown(message) => formatter.write_str(&message.message),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<AdapterError> for AgentError {
    fn from(error: AdapterError) -> Self {
        Self::Client(error)
    }
}

/// Result type used by durable interactive-agent operations.
pub type AgentResult<T> = std::result::Result<T, AgentError>;

/// Herdr operations required by the durable interactive-agent transport.
pub trait AgentApi: Send + Sync {
    /// List every live pane.
    fn panes(&self) -> crate::error::Result<Vec<Pane>>;
    /// Read validated identity and readiness fields for one pane.
    fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo>;
    /// Resolve one exact workspace identifier to its live label.
    fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String>;
    /// Atomically type and submit one prompt.
    fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()>;
    /// Wait for a native agent-state transition.
    fn wait_agent_status(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
    ) -> crate::error::Result<()>;
    /// Read rendered terminal text.
    fn read(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
    ) -> crate::error::Result<String>;

    /// Read the visible rows with SGR styling retained, for composer
    /// inspection (#2874/#2875): the faint placeholder cells a plain read
    /// cannot tell from typed text are blanked by the composer reader.
    fn read_visible_screen(&self, pane_id: &str) -> crate::error::Result<String> {
        self.read(pane_id, "visible", Some(crate::submission::SCREEN_LINES))
    }

    /// Cancellation-aware pane enumeration used by long-running service owners.
    fn panes_with_runtime(&self, _runtime: &dyn AgentRuntime) -> crate::error::Result<Vec<Pane>> {
        self.panes()
    }
    /// Cancellation-aware pane inspection used by long-running service owners.
    fn pane_info_with_runtime(
        &self,
        pane_id: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<AgentPaneInfo> {
        self.pane_info(pane_id)
    }
    /// Cancellation-aware workspace inspection used by long-running service owners.
    fn workspace_label_with_runtime(
        &self,
        workspace_id: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<String> {
        self.workspace_label(workspace_id)
    }
    /// Cancellation-aware prompt submission used by long-running service owners.
    fn run_with_runtime(
        &self,
        pane_id: &str,
        text: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<()> {
        self.run(pane_id, text)
    }
    /// Submit one prompt and report how the submission was established.
    ///
    /// The default hands the prompt to [`AgentApi::run_with_runtime`], which
    /// proves nothing, so the queue then waits for a native working transition.
    /// A raw slash command needs managed pane proof (#2838), so the default
    /// refuses one before typing; a client that can prove it overrides this.
    fn submit_with_runtime(
        &self,
        pane_id: &str,
        text: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Submission> {
        if runtime.raw_slash().is_some() {
            return Ok(Submission::NotStaged(format!(
                "pane {pane_id}: a raw slash command needs managed pane proof; nothing was typed"
            )));
        }
        self.run_with_runtime(pane_id, text, runtime)
            .map(|()| Submission::Unconfirmed)
    }
    /// Cancellation-aware native status wait used by long-running service owners.
    fn wait_agent_status_with_runtime(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<()> {
        self.wait_agent_status(pane_id, status, timeout_ms)
    }
    /// Cancellation-aware pane read used by long-running service owners.
    fn read_with_runtime(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<String> {
        self.read(pane_id, source, lines)
    }
    /// Verify an idle Codex composer when its native status is unknown.
    ///
    /// Implementations must independently prove the same live recipient around the screen
    /// observation. Unsupported adapters leave unknown status unready.
    fn codex_idle_ready_with_runtime(
        &self,
        _info: &AgentPaneInfo,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<bool> {
        Ok(false)
    }
    /// The session a pane's foreground harness argv resumes, when the pane
    /// reports no session of its own (#947): a resumed Muse names its
    /// session only in `muse ... resume <id>`, which Herdr does not report.
    /// The default cannot tell.
    fn foreground_session(
        &self,
        _pane_id: &str,
        _session_agent: &str,
    ) -> crate::error::Result<Option<String>> {
        Ok(None)
    }
    /// Cancellation-aware [`AgentApi::foreground_session`].
    fn foreground_session_with_runtime(
        &self,
        pane_id: &str,
        session_agent: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Option<String>> {
        self.foreground_session(pane_id, session_agent)
    }
    /// Pin the pane's foreground harness process; `None` when it cannot be pinned.
    ///
    /// This is the one process-identity seam for managed and plain clients alike: the
    /// Herdr and tmux clients reuse the identity proofs their managed paths already use.
    fn harness_identity(
        &self,
        _pane_id: &str,
        _kind: &str,
    ) -> crate::error::Result<Option<CustomProcessIdentity>> {
        Ok(None)
    }
    /// Is the pinned harness process still the pane's foreground harness process?
    fn verify_harness_identity(
        &self,
        _pane_id: &str,
        _expected: &CustomProcessIdentity,
    ) -> crate::error::Result<bool> {
        Err(AdapterError::unavailable(
            "harness process verification is unavailable",
        ))
    }
    /// Whether this client already checks the delivery recipient around every input
    /// effect itself, as a managed workspace client does against its record. The shared
    /// drain then adds no second, weaker claim-time pin; a plain client gets that pin.
    fn guards_delivery_recipient(&self) -> bool {
        false
    }
    /// Whether this client types a follow-up into a working Muse pane only through Muse's
    /// verified editor path (#505 agentctl-muse-followup). A client that would fall back to
    /// Herdr's native prompt, with no empty-editor proof, leaves a working Muse waiting.
    fn verifies_muse_followups(&self) -> bool {
        false
    }
    /// Whether this client's `working` wait after an unconfirmed submission proves on screen that
    /// the pane took the prompt, as a verified submission receipt does: an idle Muse pane's wait
    /// returns only once the prompt left its editor for a new user turn, its input queue or its
    /// journal. A drain then counts the delivery as verified, so a chat request typed into an
    /// idle Muse earns its ✅ receipt like one steered into a working Muse (#700
    /// chat-receipt-idle-muse). Herdr's lifecycle state alone proves nothing about the prompt.
    fn working_wait_proves_printed(&self) -> bool {
        false
    }
    /// How the harness's own transcript proves it took `text` as an accepted user
    /// turn at or after `since` (Unix seconds), when it does (#1882
    /// agentctl-false-failed-deliveries). A drain consults this when screen
    /// verification is about to file the delivery failed, and once more,
    /// positively, before it closes a confirmed record (#3160
    /// delivered-transcript-proof): the transcript is an extra positive
    /// proof either way, never a reason to type again. The default client
    /// cannot tell.
    fn transcript_took_with_runtime(
        &self,
        _info: &AgentPaneInfo,
        _text: &str,
        _since: f64,
        _runtime: &dyn AgentRuntime,
    ) -> Option<String> {
        None
    }
    /// Take a prompt this delivery staged back out of the pane's editor at the
    /// caller's real submission deadline (#2683): `Ok(Some(detail))` when the
    /// editor is proved empty with no acceptance of the prompt, so nothing was
    /// submitted and the prompt stays pending; `Ok(None)` when this client has
    /// no staged prompt of its own there (or cannot prove whose the text is, so
    /// it is left untouched); `Err(detail)` when the staged prompt was this
    /// delivery's but taking it back could not prove that, so the caller keeps
    /// the outcome possibly submitted and says why. The default has no staged
    /// prompt to take back. Called only once the whole submission wait has run
    /// out, never at an intermediate chunk of it.
    fn withdraw_staged_prompt(
        &self,
        _pane_id: &str,
        _runtime: &dyn AgentRuntime,
    ) -> std::result::Result<Option<String>, String> {
        Ok(None)
    }
    /// Submit a draft that agentctl itself typed and the harness left unsent in the pane's
    /// editor, so that it no longer holds every later prompt (#720 agentctl-muse-stale-draft).
    /// `Ok(Some(evidence))` once one was submitted; `Ok(None)` when the editor holds no draft,
    /// one agentctl did not type (left alone, since a person may be typing it, and refused by
    /// the readiness wait as `staged`), or this client cannot tell whose a draft is; an error
    /// saying why when a draft agentctl typed would not leave the editor. The default cannot
    /// tell.
    fn recover_stale_draft_with_runtime(
        &self,
        _pane_id: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Option<String>> {
        Ok(None)
    }
    /// Whether the pane's editor holds `text`, the prompt a drain is about to deliver, as an
    /// earlier attempt of agentctl's pasted it and left it unsent with no record of typing it
    /// (#2399 agentctl-muse-delivery-unrecorded-paste): see
    /// [`crate::stale_draft::prompt_being_delivered`]. `Ok(true)` lets the readiness wait take
    /// the pane as ready, and the delivery then submits that copy instead of typing the prompt
    /// again; an error says why a draft that may be this prompt is left alone. The default
    /// cannot tell.
    fn holds_prompt_being_delivered_with_runtime(
        &self,
        _pane_id: &str,
        _text: &str,
        _runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<bool> {
        Ok(false)
    }
}

impl AgentApi for HerdrClient {
    fn recover_stale_draft_with_runtime(
        &self,
        pane_id: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Option<String>> {
        let Some(queue) = runtime.typed_prompts_queue() else {
            return Ok(None);
        };
        let harness =
            HerdrClient::pane_info_with_cancellation(self, pane_id, &|| runtime.cancelled())?
                .agent
                .unwrap_or_default();
        if !crate::submission::verified(&harness) {
            return Ok(None);
        }
        let terminal = HerdrTerminal {
            client: self,
            runtime,
        };
        crate::submission::recover_typed_draft(&terminal, pane_id, &harness, &queue, runtime)
    }

    fn verifies_muse_followups(&self) -> bool {
        // #697 send-muse-while-working: this record-free client is the direct-pane
        // transport (legacy send/drain and any queue drainer built on it). The
        // readiness gate only consults this for Muse (FollowupPolicy::WhenVerified)
        // and still requires the screen to show a running turn over an empty
        // editor before anything is typed; the submission then uses Herdr's
        // prompt with lifecycle confirmation. Hard-coding false made every
        // direct-pane delivery to a busy adopted Muse wait out its full ready
        // timeout (900 s by default) although the screen was typeable.
        true
    }

    fn panes(&self) -> crate::error::Result<Vec<Pane>> {
        HerdrClient::panes(self, None)
    }

    fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
        HerdrClient::pane_info(self, pane_id)
    }

    fn harness_identity(
        &self,
        pane_id: &str,
        kind: &str,
    ) -> crate::error::Result<Option<CustomProcessIdentity>> {
        HerdrClient::harness_identity(self, pane_id, kind)
    }

    fn verify_harness_identity(
        &self,
        pane_id: &str,
        expected: &CustomProcessIdentity,
    ) -> crate::error::Result<bool> {
        HerdrClient::verify_harness_identity(self, pane_id, expected)
    }

    fn foreground_session(
        &self,
        pane_id: &str,
        session_agent: &str,
    ) -> crate::error::Result<Option<String>> {
        HerdrClient::foreground_session(self, pane_id, session_agent)
    }

    fn foreground_session_with_runtime(
        &self,
        pane_id: &str,
        session_agent: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Option<String>> {
        HerdrClient::foreground_session_with_cancellation(self, pane_id, session_agent, &|| {
            runtime.cancelled()
        })
    }

    fn codex_idle_ready_with_runtime(
        &self,
        info: &AgentPaneInfo,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<bool> {
        self.codex_idle_ready_with_cancellation(info, &|| runtime.cancelled())
    }

    fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String> {
        HerdrClient::workspace_label(self, workspace_id)
    }

    fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
        HerdrClient::prompt_agent(self, pane_id, text)
    }

    fn wait_agent_status(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
    ) -> crate::error::Result<()> {
        HerdrClient::wait_agent_status(self, pane_id, status, timeout_ms)
    }

    fn read(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
    ) -> crate::error::Result<String> {
        HerdrClient::read(self, pane_id, source, lines)
    }

    fn read_visible_screen(&self, pane_id: &str) -> crate::error::Result<String> {
        self.read_screen_with_cancellation(pane_id, &|| false)
    }

    fn panes_with_runtime(&self, runtime: &dyn AgentRuntime) -> crate::error::Result<Vec<Pane>> {
        HerdrClient::panes_with_cancellation(self, None, &|| runtime.cancelled())
    }

    fn pane_info_with_runtime(
        &self,
        pane_id: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<AgentPaneInfo> {
        HerdrClient::pane_info_with_cancellation(self, pane_id, &|| runtime.cancelled())
    }

    fn workspace_label_with_runtime(
        &self,
        workspace_id: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<String> {
        HerdrClient::workspace_label_with_cancellation(self, workspace_id, &|| runtime.cancelled())
    }

    fn run_with_runtime(
        &self,
        pane_id: &str,
        text: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<()> {
        HerdrClient::prompt_agent_with_cancellation(self, pane_id, text, &|| runtime.cancelled())
    }

    fn submit_with_runtime(
        &self,
        pane_id: &str,
        text: &str,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<Submission> {
        // A bare slash command is proved only on a managed pane, whose
        // recipient and harness answer are checked around the typing
        // (#2838); this record-free direct client can prove neither, so it
        // types nothing rather than borrowing the queue's authorization.
        if runtime.raw_slash().is_some() {
            return Ok(Submission::NotStaged(format!(
                "pane {pane_id}: a raw slash command needs managed pane proof, which the \
                 direct Herdr client does not have; nothing was typed"
            )));
        }
        let cancelled = || runtime.cancelled();
        let harness = match HerdrClient::pane_info_with_cancellation(self, pane_id, &cancelled) {
            Ok(info) => info.agent.unwrap_or_default(),
            Err(error) => {
                return Ok(Submission::NotStaged(format!(
                    "pane {pane_id}: harness lookup failed before typing: {error}"
                )))
            }
        };
        if crate::submission::verifies(&harness, text) {
            let terminal = HerdrTerminal {
                client: self,
                runtime,
            };
            // Inside the pane's locks only for a short stage window (#884
            // pane-lock-held-on-unobserved-paste): a paste not drawn by then is reported
            // stranded, the drain releases every lock, and a later pass presses Enter on it
            // once it shows; it is never typed again, even once it is surely lost.
            return crate::pane_admission::admit(
                pane_id,
                &sender_or(runtime, "agentctl"),
                &runtime.audit_id(),
                "verified",
                || {
                    crate::submission::submit_verified(
                        &terminal,
                        pane_id,
                        &harness,
                        text,
                        crate::submission::in_lock_timeouts(),
                        runtime,
                    )
                },
            );
        }
        crate::pane_admission::admit(
            pane_id,
            &sender_or(runtime, "agentctl"),
            &runtime.audit_id(),
            "unconfirmed",
            || {
                // Stamped only once admission has the pane (#3029
                // pane-admission-state-failures), and still before the
                // first input effect: an admission refusal typed nothing,
                // so it must leave no typing stamp for delivery or
                // recovery to read as a prompt that may have been typed.
                runtime.input_started();
                HerdrClient::prompt_agent_with_cancellation(self, pane_id, text, &cancelled)?;
                runtime.note_input_written(INPUT_PROMPT);
                Ok(Submission::Unconfirmed)
            },
        )
    }

    fn wait_agent_status_with_runtime(
        &self,
        pane_id: &str,
        status: &str,
        timeout_ms: u64,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<()> {
        HerdrClient::wait_agent_status_with_cancellation(self, pane_id, status, timeout_ms, &|| {
            runtime.cancelled()
        })
    }

    fn read_with_runtime(
        &self,
        pane_id: &str,
        source: &str,
        lines: Option<usize>,
        runtime: &dyn AgentRuntime,
    ) -> crate::error::Result<String> {
        HerdrClient::read_with_cancellation(self, pane_id, source, lines, &|| runtime.cancelled())
    }
}

/// Herdr pane operations bound to one cancellation source.
struct HerdrTerminal<'a> {
    client: &'a HerdrClient,
    runtime: &'a dyn AgentRuntime,
}

impl PromptTerminal for HerdrTerminal<'_> {
    fn composer_probe(
        &self,
        pane_id: &str,
        harness: &str,
    ) -> Option<crate::submission::ComposerProbe> {
        self.client
            .composer_probe(pane_id, harness, None, &|| self.runtime.cancelled())
    }
    fn read_screen(&self, pane_id: &str) -> crate::error::Result<String> {
        self.client
            .read_screen_with_cancellation(pane_id, &|| self.runtime.cancelled())
    }
    fn send_text(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
        self.client
            .send_text_with_cancellation(pane_id, text, &|| self.runtime.cancelled())
    }
    fn send_keys(&self, pane_id: &str, keys: &str) -> crate::error::Result<()> {
        self.client
            .send_keys_with_cancellation(pane_id, keys, &|| self.runtime.cancelled())
    }
}

/// The queue's own delivery-attempt bound: a prompt that reaches
/// it is filed, while a caller's smaller per-call budget only
/// stops that call.
const DEFAULT_MAX_ATTEMPTS: u64 = 3;

/// Timing and retry controls for one queue drain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DrainOptions {
    /// Maximum pre-injection wait for idle/done readiness.
    pub ready_timeout: Duration,
    /// Maximum post-injection wait for the native working transition.
    pub working_timeout: Duration,
    /// Maximum recorded delivery-attempt count accepted for a prompt. Also
    /// bounds composer-unreadable re-probes within one drain: see
    /// [`COMPOSER_RETRY_DELAYS`].
    pub max_attempts: u64,
    /// Also type into a Claude Code pane that Herdr reports `working`, and let Claude Code
    /// queue the prompt behind its current turn. The submission must still be verified against
    /// the composer, which must be empty before typing; a prompt Claude Code never accepts is
    /// taken back out of the composer and stays pending. Codex and Muse ordinary follow-ups are
    /// accepted while working by default (Muse steers its running turn with them). Slash commands
    /// and unsupported harnesses still wait for `idle` or `done`. Off by default for Claude.
    /// Ignored when `idle_only` is set.
    pub deliver_while_working: bool,
    /// Never type into a working pane on any harness: readiness requires
    /// `idle` or `done`, overriding every follow-up policy (Codex/Muse
    /// included). The recovery driver's drain action sets this so a
    /// queued prompt can never steer a live turn.
    pub idle_only: bool,
    /// Longest wait for the queue's delivery lock and the host-wide target lock; `None` waits
    /// until they are free.
    pub lock_timeout: Option<Duration>,
    /// Time after which the drain starts no further prompt, counted from its start; a prompt
    /// being typed is never interrupted, and readiness waits end by then. `None` is no limit.
    pub deadline: Option<Duration>,
    /// Most prompts the drain types; `None` is no limit.
    pub max_items: Option<usize>,
    /// For a send: the prompt's `not_after`, a Unix time in milliseconds after which no drain
    /// types it. Such a prompt goes to `inbox.v2/`, which only drainers that honour expiry and
    /// tombstones read.
    pub not_after: Option<u64>,
    /// Internal, off by default: type a working pane's ordinary backlog as one combined
    /// "N queued messages:" prompt instead of one prompt per message (#697
    /// send-muse-while-working). The owner turned it off (#698 chat-requests-unbatched): a
    /// harness that caps long pastes shows a batch as unreadable. Owner prompts (chat-bridge
    /// requests and console input) are never batched either way; see [`owner_prompt`].
    pub batch_working_backlog: bool,
    /// For a send: queue the prompt as raw (#1136 raw-message-bridge). Its document is
    /// marked `raw`, holds the bare text (no deferred-time opening is made of it), is never
    /// combined into a backlog batch, and keeps its queue place among owner prompts even
    /// when it opens with `/`. A drain that only types queued prompts ignores this.
    pub raw_prompt: bool,
    /// The registry's pending bound (`pending_expiry_seconds`, #2874
    /// agentctl-send-pending-no-recipient): before it types anything, the drain sets aside, as
    /// `expired`, every queued prompt that was never typed and was queued at least this long
    /// ago (see [`expire_pending`]). `None`, the default, sets nothing aside this way; the
    /// managed send and drain paths pass the registry's setting.
    pub pending_expiry: Option<Duration>,
    /// Watcher-only pacing; synchronous sends and manual drains leave it off.
    pub pace_messages: bool,
    /// Registry-derived owner budget for this recipient.
    pub pacing_budget: u32,
    /// Watcher state directory that owns pacing reminders and telemetry.
    /// `None` outside a watcher drain; pacing then writes neither file,
    /// so a manual drain cannot strand reminders in a queue root that
    /// the digest never reads (#3131 message-pacing).
    pub pacing_state_dir: Option<Arc<Path>>,
    /// The registered agent whose queue this drain types (#3131).
    /// Only the managed layer knows it: a pane target's
    /// `session_agent` is the harness kind, so pacing records
    /// nothing when this is absent or isn't a valid agent name,
    /// rather than writing a harness, a null, or a path.
    pub pacing_recipient: Option<String>,
    /// Registry tier0 and deadline policy for this drain.
    pub pacing_policy: agent_queue::pacing::Policy,
    /// Whether the drain proved the recipient idle or done; the drain
    /// fills this from the resolved pane, and unknown holds tier0.
    pub pacing_recipient_idle: bool,
    /// For a send: what kind of prompt this is, stamped as
    /// `send_kind` at enqueue (see [`SendKind`] for the producer
    /// table). There's no production `Default`, so every producer
    /// names its kind through [`Self::of_kind`] (or
    /// [`Self::with_send_kind`] on controls it was handed) and only
    /// the CLI says `ordinary` for its own traffic; a notice
    /// producer can't inherit work-bearing by silence. A drain that
    /// only types queued prompts ignores it, which is why its sites
    /// say the kind of the traffic around them, or `ordinary` with
    /// that reason written down. A raw slash command is stamped
    /// `raw` whatever this says.
    pub send_kind: SendKind,
    /// A managed probe loop owns the composer-unreadable backoff, so one
    /// locked attempt returns that refusal instead of sleeping through it
    /// under the lifecycle, delivery, target, and claim locks. The loop
    /// applies [`COMPOSER_RETRY_DELAYS`] with the same attempt and deadline
    /// bounds this drain would have used.
    pub(crate) defer_composer_backoff: bool,
    /// This zero-timeout probe serves a managed loop's real readiness
    /// budget, so a staged foreign draft earns #1775's composer-occupied
    /// ending instead of probe wording. Without it the loop classified
    /// the draft as busyness and waited out its whole budget, locks free
    /// but the serial watcher pass held (#3412
    /// agentctl-muse-settings-notice). Every readiness look the probe
    /// makes carries that ending — a slash with ordinary work behind it
    /// and the recheck after a yield included, because the loop treats
    /// probe wording as a wait and only a working pane holds a slash. A
    /// genuine zero budget, and a direct call, keep probe wording.
    pub(crate) probe_occupied_ending: bool,
}

impl DrainOptions {
    /// The usual controls for a send of `kind`. This is the one
    /// constructor, and the kind is its one required argument, so a
    /// producer that needs other controls spells them in a literal
    /// over `..DrainOptions::of_kind(kind)`.
    #[must_use]
    pub fn of_kind(kind: SendKind) -> Self {
        Self {
            ready_timeout: Duration::from_secs(900),
            working_timeout: Duration::from_secs(30),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            deliver_while_working: false,
            idle_only: false,
            lock_timeout: None,
            deadline: None,
            max_items: None,
            not_after: None,
            batch_working_backlog: false,
            raw_prompt: false,
            pending_expiry: None,
            pace_messages: false,
            pacing_budget: 12,
            pacing_state_dir: None,
            pacing_recipient: None,
            pacing_policy: agent_queue::pacing::Policy::default(),
            pacing_recipient_idle: false,
            send_kind: kind,
            defer_composer_backoff: false,
            probe_occupied_ending: false,
        }
    }

    /// These controls, sending `kind`. For a producer reusing
    /// controls it was handed, whose kind is the caller's traffic,
    /// not its own notice's.
    #[must_use]
    pub fn with_send_kind(mut self, kind: SendKind) -> Self {
        self.send_kind = kind;
        self
    }
}

/// Bounded backoff between composer-unreadable re-probes within one drain.
///
/// A `composer_unreadable` refusal typed nothing, so the drain waits this long
/// and probes the composer again instead of giving up: 15 s, then 60 s, then
/// 5 min. How many delays run is bounded by `max_attempts` (the default of 3
/// runs the first two), the drain deadline, and cancellation; a prompt that is
/// still unreadable afterwards stays pending for a later drain. Delivery stays
/// exactly-once through the usual inbox -> inflight -> processed flow.
pub const COMPOSER_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// Tests build controls in bulk and name a kind where the kind is
/// what they're checking, so they keep the short spelling the CLI's
/// own traffic would use. Production has no `Default` at all: see
/// [`DrainOptions::of_kind`].
#[cfg(test)]
impl Default for DrainOptions {
    fn default() -> Self {
        Self::of_kind(SendKind::Ordinary)
    }
}

/// A runtime that behaves as `inner` and also counts as cancelled from `until` on (by `inner`'s
/// clock): how a bounded drain stops waiting for a lock.
pub(crate) struct UntilRuntime<'a> {
    inner: &'a dyn AgentRuntime,
    until: Duration,
}

impl<'a> UntilRuntime<'a> {
    /// `inner`, cancelled once `limit` has passed from now.
    pub(crate) fn after(inner: &'a dyn AgentRuntime, limit: Duration) -> Self {
        Self {
            until: inner.monotonic().saturating_add(limit),
            inner,
        }
    }
}

impl AgentRuntime for UntilRuntime<'_> {
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        self.inner.raw_slash()
    }
    fn delivery_working_timeout(&self) -> Option<Duration> {
        self.inner.delivery_working_timeout()
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }

    fn cancelled(&self) -> bool {
        self.inner.cancelled() || self.inner.monotonic() >= self.until
    }

    fn deadline_free(&self) -> Option<&dyn AgentRuntime> {
        Some(self.inner.deadline_free().unwrap_or(self.inner))
    }

    fn deadline_remaining(&self) -> Option<Duration> {
        let own = self.until.saturating_sub(self.inner.monotonic());
        Some(
            self.inner
                .deadline_remaining()
                .map_or(own, |inner| own.min(inner)),
        )
    }

    fn input_started(&self) {
        self.inner.input_started();
    }
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.inner.record_input_started()
    }
    fn note_input_written(&self, kind: &str) {
        self.inner.note_input_written(kind);
    }
}

/// [`AgentRuntime::note_input_written`]: the paste of the prompt was written to the pane.
pub(crate) const INPUT_PASTE: &str = "paste";
/// [`AgentRuntime::note_input_written`]: a key was sent to the pane.
pub(crate) const INPUT_KEY: &str = "key";
/// [`AgentRuntime::note_input_written`]: the prompt and its submission key went in one command.
pub(crate) const INPUT_PROMPT: &str = "prompt";

/// The record field a drain stamps (Unix seconds) the first time Herdr confirms one input effect
/// of `kind`, or `None` for an unknown kind.
fn input_written_field(kind: &str) -> Option<&'static str> {
    match kind {
        INPUT_PASTE => Some("paste_written_at"),
        INPUT_KEY => Some("key_sent_at"),
        INPUT_PROMPT => Some("prompt_written_at"),
        _ => None,
    }
}

/// Injectable clock used to make readiness polling deterministic in tests and embedders.
pub trait AgentRuntime {
    /// Return a monotonic duration from an arbitrary fixed origin.
    fn monotonic(&self) -> Duration;
    /// Pause for at most `duration`.
    fn sleep(&self, duration: Duration);
    /// Return whether a service owner requested cancellation.
    fn cancelled(&self) -> bool {
        false
    }
    /// This runtime with any send deadline taken off, for typing one prompt to its end: a send's
    /// deadline ends its waits (for locks, for the pane to be ready, between prompts), but a
    /// prompt already being typed is finished first, bounded by the delivery's own working and
    /// stage timeouts (#2874 agentctl-send-pending-no-recipient). Cutting a paste or its
    /// verification at the deadline left the prompt possibly submitted, never retried, and
    /// its sender untold. A deadline wrapper returns what it wraps; `None`, the default, means
    /// this runtime carries no deadline of its own. Cancellation by the caller or a signal still
    /// stops typing.
    fn deadline_free(&self) -> Option<&dyn AgentRuntime> {
        None
    }
    /// How much of this runtime's deadline remains, when it carries one.
    /// A call that cannot observe [`Self::cancelled`] while it runs, such
    /// as one cloud history subprocess, takes this as its own timeout;
    /// `None` keeps that call's ordinary timeout.
    fn deadline_remaining(&self) -> Option<Duration> {
        None
    }
    /// Note that Herdr confirmed one input effect of this delivery in the target pane, right
    /// after it returned: the paste written ([`INPUT_PASTE`]), a key sent ([`INPUT_KEY`]), or a
    /// native prompt, text and submission key in one command ([`INPUT_PROMPT`]). A queue drain
    /// records the first of each on the inflight item, so a delivery that fails afterwards can
    /// say whether the prompt reached the pane (#2875 agentctl-misroute-quarantine-busy-target).
    /// The default ignores the note.
    fn note_input_written(&self, kind: &str) {
        let _ = kind;
    }
    /// Bound one native working-state wait so cancellation can be observed.
    fn delivery_wait_chunk(&self) -> Option<Duration> {
        None
    }
    /// Note that a queue drain typed the queued prompt `message_id` and verified the submission
    /// against the agent's composer: the pane printed the prompt after the submission key, or
    /// the prompt left the composer that was checked before typing, as when the agent queued it
    /// behind another prompt and showed nothing of it. A submission confirmed only by the pane's
    /// status is not noted. The drain calls this before it records the prompt as processed, so
    /// a note saved here is not lost when the drain stops in between. The default ignores the
    /// note.
    fn prompt_printed(&self, message_id: &str) {
        let _ = message_id;
    }
    /// Queue message ID this delivery serves, for the admission audit log.
    fn audit_id(&self) -> String {
        String::new()
    }
    /// Real sender of this delivery (from its sender header), for the audit.
    fn audit_sender(&self) -> String {
        String::new()
    }
    /// Note that a submission is about to make its first terminal input
    /// (its paste). A queue drain uses this to stamp `paste_started_at` on
    /// the inflight item: an inflight item stamped `paste_tracking` at the
    /// barrier but never `paste_started_at` was provably never typed, so
    /// recovery may return it to its inbox lane instead of quarantining it
    /// as `possibly_submitted` (see `queue::recover_inflight`). Every code
    /// path that types on behalf of a drain must call this before its
    /// first input effect. The default ignores the note.
    fn input_started(&self) {}
    /// [`Self::input_started`], saying whether the note was recorded durably (#2399
    /// agentctl-muse-delivery-unrecorded-paste). A queue drain's tracking runtime writes
    /// `paste_started_at` with a durable write and returns that write's error. A caller about
    /// to type refuses when it fails, with nothing typed: a paste the record does not show
    /// begun is later taken for one that never began, so a stop after it leaves the prompt
    /// pending with its paste in the editor, refused there as a draft agentctl did not type.
    /// The default notes it with [`Self::input_started`] and succeeds.
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.input_started();
        Ok(())
    }
    /// Whether a verified submission that the agent never accepts, so that the prompt is still
    /// staged in its composer when the submission deadline passes, should take the prompt back
    /// out of the composer and report it as not typed, rather than leave it there and report the
    /// outcome as unknown. A queue drain asks for this only when it types into a pane that is
    /// working, as `DrainOptions::deliver_while_working` allows. The default is `false`.
    fn withdraw_unaccepted_prompt(&self) -> bool {
        false
    }
    /// Whether a queue drain types the queued prompt `message_id` as one to take back out of the
    /// composer if the agent never accepts it, as [`Self::withdraw_unaccepted_prompt`] describes,
    /// whatever the pane's status. A sender that must never leave its prompt staged in the
    /// composer, such as a chat bridge's reply reminder, asks for this for its own prompt only:
    /// see [`WithdrawUnacceptedRuntime`]. The default is `false`.
    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        let _ = message_id;
        false
    }
    /// Optional harness-specific submission key for a working-pane follow-up.
    fn followup_key(&self) -> Option<&'static str> {
        None
    }
    /// The queue whose records say which prompts agentctl typed into the pane, when a queue
    /// drain is delivering: a draft it finds in the composer that matches one of them is
    /// submitted rather than left to hold every later prompt (#720 agentctl-muse-stale-draft).
    /// The default names none, and a draft is then only refused.
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        None
    }
    /// Note the numbered placeholder, without its blanks, that the harness drew in its composer
    /// for the paste just typed, such as `[Pastedtext#3+12lines]`. A queue drain records it on
    /// the prompt, since the paste's number tells that paste from any other of the same size if
    /// the harness leaves it unsent (#720 agentctl-muse-stale-draft). The default ignores it.
    fn paste_drawn_as(&self, label: &str) {
        let _ = label;
    }
    /// The placeholder [`AgentRuntime::paste_drawn_as`] noted for the paste just typed, if the
    /// harness drew one: read-back then accepts only that placeholder as the prompt taken (#1009
    /// agentctl-collapsed-paste-taken). The default knows none.
    fn drawn_paste_label(&self) -> Option<String> {
        None
    }
    /// Whether the prompt a queue drain is delivering was left stranded at the bottom of a TUI's
    /// screen by an earlier pass (its record carries `stranded_at`): the submission must not type
    /// it again, only press Enter until it leaves (#850 unknown-harness-mode). The default is
    /// `false`.
    fn stranded_retry(&self) -> bool {
        false
    }
    /// When an earlier pass left the prompt stranded (its record's `stranded_at`, Unix seconds),
    /// for a submission to tell a paste still due to be drawn from one that was lost (#884
    /// pane-lock-held-on-unobserved-paste). The default knows none.
    fn stranded_since(&self) -> Option<f64> {
        None
    }
    /// Whether this delivery has typed anything into the pane yet, when the runtime tracks it:
    /// a failure before the first input leaves the prompt safely pending, never possibly
    /// submitted (#884). The default does not know.
    fn typed_anything(&self) -> Option<bool> {
        None
    }
    /// Whether the second-Enter backstop (#1691 agentctl-second-enter) runs after a typing
    /// attempt. The default is `false` so embedders and tests opt in explicitly;
    /// [`SystemRuntime`] enables it unless `AGENTCTL_SECOND_ENTER=0`.
    fn second_enter_enabled(&self) -> bool {
        false
    }
    /// Note that the second Enter was pressed at Unix time `at`.
    fn note_second_enter(&self, at: f64) {
        let _ = at;
    }
    /// Note that the second Enter was skipped, with `reason`.
    fn note_second_enter_skipped(&self, reason: &str) {
        let _ = reason;
    }
    /// The valid raw slash provenance of the prompt a queue drain is
    /// delivering (#2838), when its document carries one: the text is one
    /// authorized bare slash line, to be proved by the harness's own answer
    /// on a managed pane and never typed again once typing may have begun.
    /// The default delivery is an ordinary prompt.
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        None
    }
    /// The drain's working timeout for this delivery, when a queue drain is
    /// delivering: the bound a submission that waits for a harness answer
    /// of its own (a raw slash command, #2838) keeps to, instead of the
    /// queue's later working wait. The default knows none.
    fn delivery_working_timeout(&self) -> Option<Duration> {
        None
    }
}

/// A runtime that behaves as `inner` and names the queue a drain delivers from: see
/// [`AgentRuntime::typed_prompts_queue`].
struct QueueRuntime<'a> {
    inner: &'a dyn AgentRuntime,
    queue: PathBuf,
}

impl AgentRuntime for QueueRuntime<'_> {
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        self.inner.raw_slash()
    }
    fn delivery_working_timeout(&self) -> Option<Duration> {
        self.inner.delivery_working_timeout()
    }
    fn stranded_retry(&self) -> bool {
        self.inner.stranded_retry()
    }
    fn stranded_since(&self) -> Option<f64> {
        self.inner.stranded_since()
    }
    fn paste_drawn_as(&self, label: &str) {
        self.inner.paste_drawn_as(label);
    }
    fn second_enter_enabled(&self) -> bool {
        self.inner.second_enter_enabled()
    }
    fn note_second_enter(&self, at: f64) {
        self.inner.note_second_enter(at);
    }
    fn note_second_enter_skipped(&self, reason: &str) {
        self.inner.note_second_enter_skipped(reason);
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }
    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn delivery_wait_chunk(&self) -> Option<Duration> {
        self.inner.delivery_wait_chunk()
    }
    fn audit_id(&self) -> String {
        self.inner.audit_id()
    }

    fn prompt_printed(&self, message_id: &str) {
        self.inner.prompt_printed(message_id);
    }
    fn input_started(&self) {
        self.inner.input_started();
    }
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.inner.record_input_started()
    }
    fn withdraw_unaccepted_prompt(&self) -> bool {
        self.inner.withdraw_unaccepted_prompt()
    }
    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        self.inner.withdraws_unaccepted(message_id)
    }
    fn followup_key(&self) -> Option<&'static str> {
        self.inner.followup_key()
    }
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        Some(self.queue.clone())
    }
    fn note_input_written(&self, kind: &str) {
        self.inner.note_input_written(kind);
    }
}

/// A runtime that behaves as `inner` and asks a verified submission to withdraw a prompt the
/// agent never accepts: see [`AgentRuntime::withdraw_unaccepted_prompt`].
struct WithdrawingRuntime<'a> {
    inner: &'a dyn AgentRuntime,
    followup_key: Option<&'static str>,
}

/// A runtime that behaves as `inner` and asks a queue drain to take the prompt `message_id` back
/// out of the composer if the agent never accepts it: see [`AgentRuntime::withdraws_unaccepted`].
pub(crate) struct WithdrawUnacceptedRuntime<'a> {
    pub(crate) inner: &'a dyn AgentRuntime,
    pub(crate) message_id: &'a str,
    free: std::sync::OnceLock<Option<Box<WithdrawUnacceptedRuntime<'a>>>>,
}

impl<'a> WithdrawUnacceptedRuntime<'a> {
    pub(crate) fn new(inner: &'a dyn AgentRuntime, message_id: &'a str) -> Self {
        Self {
            inner,
            message_id,
            free: std::sync::OnceLock::new(),
        }
    }
}

impl AgentRuntime for WithdrawUnacceptedRuntime<'_> {
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        self.inner.raw_slash()
    }
    fn delivery_working_timeout(&self) -> Option<Duration> {
        self.inner.delivery_working_timeout()
    }
    fn stranded_retry(&self) -> bool {
        self.inner.stranded_retry()
    }
    fn stranded_since(&self) -> Option<f64> {
        self.inner.stranded_since()
    }
    fn paste_drawn_as(&self, label: &str) {
        self.inner.paste_drawn_as(label);
    }
    fn second_enter_enabled(&self) -> bool {
        self.inner.second_enter_enabled()
    }
    fn note_second_enter(&self, at: f64) {
        self.inner.note_second_enter(at);
    }
    fn note_second_enter_skipped(&self, reason: &str) {
        self.inner.note_second_enter_skipped(reason);
    }
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        self.inner.typed_prompts_queue()
    }
    fn followup_key(&self) -> Option<&'static str> {
        self.inner.followup_key()
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }

    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }

    fn delivery_wait_chunk(&self) -> Option<Duration> {
        self.inner.delivery_wait_chunk()
    }

    fn audit_id(&self) -> String {
        self.inner.audit_id()
    }

    fn prompt_printed(&self, message_id: &str) {
        self.inner.prompt_printed(message_id);
    }

    fn withdraw_unaccepted_prompt(&self) -> bool {
        self.inner.withdraw_unaccepted_prompt()
    }

    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        message_id == self.message_id || self.inner.withdraws_unaccepted(message_id)
    }

    fn deadline_free(&self) -> Option<&dyn AgentRuntime> {
        // Typing keeps this wrapper, so a prompt the agent never accepts
        // is still taken back after the caller's deadline (#3073).
        self.free
            .get_or_init(|| {
                self.inner
                    .deadline_free()
                    .map(|inner| Box::new(WithdrawUnacceptedRuntime::new(inner, self.message_id)))
            })
            .as_deref()
            .map(|free| free as &dyn AgentRuntime)
    }

    fn deadline_remaining(&self) -> Option<Duration> {
        self.inner.deadline_remaining()
    }

    fn input_started(&self) {
        self.inner.input_started();
    }
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.inner.record_input_started()
    }
    fn note_input_written(&self, kind: &str) {
        self.inner.note_input_written(kind);
    }
}

impl AgentRuntime for WithdrawingRuntime<'_> {
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        self.inner.raw_slash()
    }
    fn delivery_working_timeout(&self) -> Option<Duration> {
        self.inner.delivery_working_timeout()
    }
    fn stranded_retry(&self) -> bool {
        self.inner.stranded_retry()
    }
    fn stranded_since(&self) -> Option<f64> {
        self.inner.stranded_since()
    }
    fn paste_drawn_as(&self, label: &str) {
        self.inner.paste_drawn_as(label);
    }
    fn second_enter_enabled(&self) -> bool {
        self.inner.second_enter_enabled()
    }
    fn note_second_enter(&self, at: f64) {
        self.inner.note_second_enter(at);
    }
    fn note_second_enter_skipped(&self, reason: &str) {
        self.inner.note_second_enter_skipped(reason);
    }
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        self.inner.typed_prompts_queue()
    }
    fn followup_key(&self) -> Option<&'static str> {
        self.followup_key.or_else(|| self.inner.followup_key())
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }

    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }

    fn delivery_wait_chunk(&self) -> Option<Duration> {
        self.inner.delivery_wait_chunk()
    }

    fn audit_id(&self) -> String {
        self.inner.audit_id()
    }

    fn prompt_printed(&self, message_id: &str) {
        self.inner.prompt_printed(message_id);
    }

    fn withdraw_unaccepted_prompt(&self) -> bool {
        true
    }

    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        self.inner.withdraws_unaccepted(message_id)
    }

    fn input_started(&self) {
        self.inner.input_started();
    }
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.inner.record_input_started()
    }
    fn note_input_written(&self, kind: &str) {
        self.inner.note_input_written(kind);
    }
}

/// A runtime that behaves as `inner` and stamps `paste_started_at` on one
/// inflight queue item the first time its submission reports
/// [`AgentRuntime::input_started`]. The stamp is best-effort by necessity
/// (the hook cannot fail the paste), on the same filesystem the barrier
/// write just succeeded on; if it is lost the item is only ever recovered
/// when no paste started, because the stamp is written before the input
/// it reports.
struct PasteTrackingRuntime<'a> {
    inner: &'a dyn AgentRuntime,
    inflight_path: PathBuf,
    document: std::cell::RefCell<Map<String, Value>>,
    /// The placeholder the harness drew for the paste: see [`AgentRuntime::paste_drawn_as`].
    paste_label: std::cell::RefCell<Option<String>>,
    /// The item was left stranded by an earlier pass: see [`AgentRuntime::stranded_retry`].
    stranded: bool,
    /// The drain's working timeout: see [`AgentRuntime::delivery_working_timeout`].
    working_timeout: Option<Duration>,
}

impl AgentRuntime for PasteTrackingRuntime<'_> {
    fn raw_slash(&self) -> Option<crate::sender_header::RawSlashProvenance> {
        valid_raw_slash(&self.document.borrow()).ok().flatten()
    }
    fn delivery_working_timeout(&self) -> Option<Duration> {
        self.working_timeout
    }
    fn stranded_retry(&self) -> bool {
        self.stranded || self.inner.stranded_retry()
    }
    fn stranded_since(&self) -> Option<f64> {
        if self.stranded {
            return self
                .document
                .borrow()
                .get("stranded_at")
                .and_then(Value::as_f64);
        }
        self.inner.stranded_since()
    }
    fn typed_anything(&self) -> Option<bool> {
        Some(self.document.borrow().contains_key("paste_started_at"))
    }
    fn paste_drawn_as(&self, label: &str) {
        *self.paste_label.borrow_mut() = Some(label.to_owned());
    }
    fn drawn_paste_label(&self) -> Option<String> {
        self.paste_label.borrow().clone()
    }
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        self.inner.typed_prompts_queue()
    }
    fn followup_key(&self) -> Option<&'static str> {
        self.inner.followup_key()
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }

    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }

    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }

    fn delivery_wait_chunk(&self) -> Option<Duration> {
        self.inner.delivery_wait_chunk()
    }

    fn audit_id(&self) -> String {
        self.inflight_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn audit_sender(&self) -> String {
        let document = self.document.borrow();
        if let Ok(Some(raw_slash)) = valid_raw_slash(&document) {
            return raw_slash.sender;
        }
        audit_sender_of(&document)
    }

    fn prompt_printed(&self, message_id: &str) {
        self.inner.prompt_printed(message_id);
    }

    fn withdraw_unaccepted_prompt(&self) -> bool {
        // #2838: a typed slash command is never taken back to be typed again.
        !self.document.borrow().contains_key("raw_slash") && self.inner.withdraw_unaccepted_prompt()
    }

    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        self.inner.withdraws_unaccepted(message_id)
    }

    fn second_enter_enabled(&self) -> bool {
        // #2838: no backstop Enter after a slash submission; it could
        // confirm whatever the command opened, or submit a second time.
        !self.document.borrow().contains_key("raw_slash") && self.inner.second_enter_enabled()
    }
    fn note_second_enter(&self, at: f64) {
        let mut document = self.document.borrow_mut();
        document.insert("second_enter_at".to_owned(), json!(at));
        let _ = atomic_json(&self.inflight_path, &Value::Object(document.clone()));
        self.inner.note_second_enter(at);
    }
    fn note_second_enter_skipped(&self, reason: &str) {
        let mut document = self.document.borrow_mut();
        document.insert("second_enter_skipped".to_owned(), json!(reason));
        let _ = atomic_json(&self.inflight_path, &Value::Object(document.clone()));
        self.inner.note_second_enter_skipped(reason);
    }
    fn input_started(&self) {
        let mut document = self.document.borrow_mut();
        if document.contains_key("paste_started_at") {
            return;
        }
        document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
        let _ = atomic_json(&self.inflight_path, &Value::Object(document.clone()));
    }
    /// The stamp, written before the input it reports or not at all: on a failed write the
    /// caller types nothing, and the item, unstamped, is still provably untyped (#2399).
    fn record_input_started(&self) -> std::result::Result<(), String> {
        let mut document = self.document.borrow_mut();
        if document.contains_key("paste_started_at") {
            return Ok(());
        }
        let mut stamped = document.clone();
        stamped.insert("paste_started_at".to_owned(), json!(unix_seconds()));
        atomic_json(&self.inflight_path, &Value::Object(stamped.clone()))
            .map_err(|error| error.to_string())?;
        *document = stamped;
        Ok(())
    }
    /// The first confirmed input effect of each kind, in memory and best-effort on the inflight
    /// item, as `note_second_enter` records: a failed write loses only the evidence, never the
    /// prompt.
    fn note_input_written(&self, kind: &str) {
        if let Some(field) = input_written_field(kind) {
            let mut document = self.document.borrow_mut();
            if !document.contains_key(field) {
                document.insert(field.to_owned(), json!(unix_seconds()));
                let _ = atomic_json(&self.inflight_path, &Value::Object(document.clone()));
            }
        }
        self.inner.note_input_written(kind);
    }
}

/// Stamps `paste_started_at` on every inflight item of one combined batch prompt when its
/// first terminal input happens, as [`PasteTrackingRuntime`] does for a single prompt.
struct BatchTrackingRuntime<'a> {
    inner: &'a dyn AgentRuntime,
    inflight_paths: Vec<PathBuf>,
    /// The placeholder the harness drew for the paste: see [`AgentRuntime::paste_drawn_as`].
    paste_label: std::cell::RefCell<Option<String>>,
    /// The first confirmed input effect of each kind: see [`AgentRuntime::note_input_written`].
    written: std::cell::RefCell<Map<String, Value>>,
    /// Whether input began, as [`PasteTrackingRuntime`]'s in-memory stamp says
    /// for one prompt: a stamp write that was lost must not read as nothing
    /// typed, and one the caller refused before typing must not read as typed.
    typed: std::cell::Cell<bool>,
}

impl AgentRuntime for BatchTrackingRuntime<'_> {
    fn typed_anything(&self) -> Option<bool> {
        Some(self.typed.get())
    }
    fn note_input_written(&self, kind: &str) {
        if let Some(field) = input_written_field(kind) {
            self.written
                .borrow_mut()
                .entry(field.to_owned())
                .or_insert_with(|| json!(unix_seconds()));
        }
        self.inner.note_input_written(kind);
    }
    fn audit_id(&self) -> String {
        self.inflight_paths
            .first()
            .and_then(|path| path.file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn audit_sender(&self) -> String {
        self.inflight_paths
            .first()
            .and_then(|path| load_message(path).ok())
            .map(|document| audit_sender_of(&document))
            .unwrap_or_default()
    }

    fn paste_drawn_as(&self, label: &str) {
        *self.paste_label.borrow_mut() = Some(label.to_owned());
    }
    fn drawn_paste_label(&self) -> Option<String> {
        self.paste_label.borrow().clone()
    }
    fn typed_prompts_queue(&self) -> Option<PathBuf> {
        self.inner.typed_prompts_queue()
    }
    fn followup_key(&self) -> Option<&'static str> {
        self.inner.followup_key()
    }
    fn monotonic(&self) -> Duration {
        self.inner.monotonic()
    }
    fn sleep(&self, duration: Duration) {
        self.inner.sleep(duration);
    }
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }
    fn delivery_wait_chunk(&self) -> Option<Duration> {
        self.inner.delivery_wait_chunk()
    }

    fn prompt_printed(&self, message_id: &str) {
        self.inner.prompt_printed(message_id);
    }
    fn withdraw_unaccepted_prompt(&self) -> bool {
        self.inner.withdraw_unaccepted_prompt()
    }
    fn withdraws_unaccepted(&self, message_id: &str) -> bool {
        self.inner.withdraws_unaccepted(message_id)
    }
    fn input_started(&self) {
        self.typed.set(true);
        self.inner.input_started();
        for path in &self.inflight_paths {
            if let Ok(mut document) = load_message(path) {
                if !document.contains_key("paste_started_at") {
                    document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
                    let _ = atomic_json(path, &Value::Object(document));
                }
            }
        }
    }
    /// Every member stamped before the combined paste, or the first failure (#2399).
    fn record_input_started(&self) -> std::result::Result<(), String> {
        self.inner.record_input_started()?;
        for path in &self.inflight_paths {
            let mut document = load_message(path).map_err(|error| error.to_string())?;
            if !document.contains_key("paste_started_at") {
                document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
                atomic_json(path, &Value::Object(document)).map_err(|error| error.to_string())?;
            }
        }
        self.typed.set(true);
        Ok(())
    }
}

/// Passes that find an earlier paste lost (never drawn in the whole late-paste
/// window) before the prompt is reported possibly submitted. The paste is
/// never typed again at any pass count (#884 item 4).
const MAX_LOST_PASTE_PASSES: u64 = 3;

/// Who an audit row names for `document`: its first line's sender header
/// when it has one, else the `sender_agent` stamp the enqueue recorded.
/// The header stays first so existing rows keep their meaning, while a
/// brief with framing above its hand-written header (a one-time
/// orientation) still gains the sender its enqueue read from the pristine
/// brief. Trusting the stamp grants nothing new, because whoever could
/// set it could already write the header into the text.
fn audit_sender_of(document: &Map<String, Value>) -> String {
    document
        .get("text")
        .and_then(Value::as_str)
        .and_then(|text| crate::sender_header::parse(text.lines().next()?))
        .map(|header| header.sender)
        .filter(|sender| !sender.trim().is_empty())
        .or_else(|| {
            document
                .get("sender_agent")
                .and_then(Value::as_str)
                .filter(|sender| !sender.trim().is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// The pending prompt, other than `identifier`, whose stranded paste the pane has not drawn
/// (its record carries `stranded_at` and an [`crate::submission::INPUT_STALLED_KIND`] refusal),
/// with that refusal; `None` when there is none (#1085 muse-send-staged-unsubmitted). A paste
/// reported lost no longer holds the queue.
pub(crate) fn input_stalled_by(
    directories: &QueueDirectories,
    identifier: &str,
) -> Option<(String, String)> {
    pending_in_queue_order(directories)
        .ok()?
        .into_iter()
        .find_map(|path| {
            let document = load_message(&path).ok()?;
            let id = document
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| message_id_from_path(&path).ok())?;
            let detail = document.get("delivery_error").and_then(Value::as_str)?;
            (id != identifier
                && document.contains_key("stranded_at")
                && crate::submission::is_input_stalled(detail)
                && !crate::submission::is_late_paste_lost(detail))
            .then(|| (id, detail.to_owned()))
        })
}

/// Record on a pending item that its prompt was left stranded at the bottom of a TUI's screen
/// (#850 unknown-harness-mode): when that was first seen, how many passes found it so, and the
/// text left there, which later passes flush with Enter and never type again. Logged on every
/// pass, with a one-time notice the first time.
fn note_stranded(document: &mut Map<String, Value>, identifier: &str, typed: &str, detail: &str) {
    if !document.contains_key("stranded_at") {
        document.insert("stranded_at".to_owned(), json!(unix_seconds()));
        eprintln!(
            "agentctl: notice: prompt {identifier} is stranded at the bottom of the screen; it \
             stays pending and later drains press Enter (never type it again) until it leaves"
        );
    }
    let passes = document
        .get("stranded_passes")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1);
    document.insert("stranded_passes".to_owned(), json!(passes));
    document.insert("typed_as".to_owned(), json!(typed));
    eprintln!("agentctl: prompt {identifier} stranded (pass {passes}): {detail}");
}

/// Remove the paste-tracking stamps before an item reaches a terminal
/// phase: they are recovery evidence for `inflight/` only, and terminal
/// queue documents must stay in the shared format (no other writer of
/// the format adds such fields).
fn strip_paste_stamps(document: &mut Map<String, Value>) {
    document.remove("paste_tracking");
    document.remove("inflight_from");
    document.remove("paste_started_at");
    document.remove("delivery_claimed_at");
}

/// Record on a prompt being filed processed whether its submission was proved
/// (#2615 chat-receipt-reaction-missing): typed and submitted with the composer
/// checked, taken on a screen-proving working wait, or recorded accepted in the
/// harness transcript. Whoever drained the queue leaves this proof in the record,
/// so a reader that was not the drainer — the chat bridge earning a receipt
/// reaction, above all — need not have seen the typing. An unproven delivery
/// carries no stamp, and a stale one never survives into its record.
fn record_verified_submission(document: &mut Map<String, Value>, verified: bool) {
    if verified {
        document.insert("verified_submission".to_owned(), Value::Bool(true));
    } else {
        document.remove("verified_submission");
    }
}

/// The words [`delivery_proof`] ends its screen-region proof with. That
/// proof rides in `transcript_proof` for older readers, but it is a look
/// at the pane, not at the harness's own transcript, and a receipt must
/// not call it one (#3160 delivered-transcript-proof).
const SCREEN_TAKEN_SUFFIX: &str = " shows the prompt above its composer, taken";

/// What kind of proof a `transcript_proof` string is: the screen's
/// transcript region, or the harness's own transcript.
fn recorded_proof_kind(proof: &str) -> &'static str {
    if proof.ends_with(SCREEN_TAKEN_SUFFIX) {
        "screen"
    } else {
        "harness_transcript"
    }
}

/// Record what proved a delivery being filed processed, and how strong
/// that proof is (#3160 delivered-transcript-proof). `delivered` used to
/// discard the screen evidence and leave a receipt with nothing but
/// `verified_submission`, so a sender told "the agent never saw it" had
/// no way to learn what the drain actually saw. The kinds are
/// `harness_transcript` (the harness's own record names the prompt),
/// `screen` (the composer was checked and the prompt left it, printed
/// above it or settled without coming back, or a screen-proving working
/// wait saw it taken), `native_goal` (Codex already held the exact
/// registered goal, so nothing was typed, #3180
/// codex-goal-pending-retype), and `lifecycle` (the pane reported working after
/// an unconfirmed submission, which names no prompt at all). A missing
/// transcript proof never downgrades the delivery: a prompt queued
/// behind a running turn, a harness with no transcript adapter, and a
/// transcript that has not flushed yet all look exactly like a lost
/// one, so absence is unproven rather than non-arrival, and the prompt
/// is never typed again on it.
fn record_delivery_proof(
    document: &mut Map<String, Value>,
    verified: bool,
    evidence: Option<&str>,
) {
    let (kind, evidence) = match document
        .get("transcript_proof")
        .and_then(Value::as_str)
        .filter(|proof| !proof.is_empty())
    {
        Some(proof) => (recorded_proof_kind(proof), proof.to_owned()),
        // Codex already held the exact registered goal, so nothing was
        // typed (#3180): the harness's own goal state proved it, which
        // is neither a screen look nor a transcript entry.
        None if verified
            && evidence.is_some_and(|evidence| evidence.starts_with("goal unchanged (native ")) =>
        {
            (
                "native_goal",
                evidence.expect("matched native-goal evidence").to_owned(),
            )
        }
        None if verified => (
            "screen",
            evidence
                .map(str::to_owned)
                .unwrap_or_else(|| "a screen-proving working wait saw the prompt taken".to_owned()),
        ),
        None => (
            "lifecycle",
            "the pane reported working after an unconfirmed submission; \
             no screen or harness-transcript proof names the prompt"
                .to_owned(),
        ),
    };
    document.insert("delivery_proof".to_owned(), json!(kind));
    document.insert("delivery_evidence".to_owned(), json!(evidence));
}

/// The proof kind a processed record carries, for its receipt: the kind
/// its drain recorded, or what an older record's stamps still prove. A
/// record from before `verified_submission` existed proves nothing, so
/// it answers `None` rather than guessing a kind for it.
fn delivery_proof_kind(document: &Map<String, Value>) -> Option<&'static str> {
    match document.get("delivery_proof").and_then(Value::as_str) {
        Some("harness_transcript") => return Some("harness_transcript"),
        Some("native_goal") => return Some("native_goal"),
        Some("screen") => return Some("screen"),
        Some("lifecycle") => return Some("lifecycle"),
        _ => {}
    }
    if let Some(proof) = document
        .get("transcript_proof")
        .and_then(Value::as_str)
        .filter(|proof| !proof.is_empty())
    {
        return Some(recorded_proof_kind(proof));
    }
    // A verified delivery with no transcript note was proved on screen;
    // an unverified one reached `processed/` on the working wait alone.
    // A paste label dates from before the stamp and means the verified
    // path drew the paste, as [`verified_submission`] already reads it.
    if document.get("verified_submission") == Some(&Value::Bool(true))
        || document
            .get("paste_label")
            .and_then(Value::as_str)
            .is_some_and(|label| !label.is_empty())
    {
        Some("screen")
    } else if document.contains_key("confirmed_at") && document.contains_key("delivery_pane") {
        Some("lifecycle")
    } else {
        None
    }
}

/// Set once the process is asked to terminate (SIGTERM or SIGINT), so every wait that
/// polls a [`SystemRuntime`] ends and its locks are released (#734 chat-status-disagreement:
/// hung drains and sends ignored termination for hours). Installed by
/// [`install_termination_handler`]; without it the flag is never set.
fn terminated_flag() -> &'static std::sync::Arc<std::sync::atomic::AtomicBool> {
    static FLAG: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicBool>> =
        std::sync::OnceLock::new();
    FLAG.get_or_init(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
}

/// Ask every [`SystemRuntime`] wait in this process to end: SIGTERM and SIGINT set the
/// termination flag instead of killing the process outright, so a drain or send waiting
/// on a lifecycle lock or an idle state reports, leaves its prompt pending, and releases
/// every lock it holds. Idempotent; a failure to register leaves default signal behaviour.
pub fn install_termination_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = signal_hook::flag::register(libc::SIGTERM, terminated_flag().clone());
        let _ = signal_hook::flag::register(libc::SIGINT, terminated_flag().clone());
        for (signal, line) in [
            (
                libc::SIGTERM,
                &b"agentctl: SIGTERM received; stopping\n"[..],
            ),
            (libc::SIGINT, &b"agentctl: SIGINT received; stopping\n"[..]),
        ] {
            // SAFETY: the action only calls clock_gettime and write and touches an atomic, all
            // async-signal-safe; it allocates nothing and takes no lock.
            let _ =
                unsafe { signal_hook::low_level::register(signal, move || note_termination(line)) };
        }
    });
}

/// When the first termination signal arrived, on the monotonic clock in nanoseconds; 0 for none.
static TERMINATION_AT_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Inside the signal handler: record when the first termination signal arrived and say so on
/// standard error at once, so the service's log shows each stop even when it finishes within
/// the guard's first poll (#870 agentctl-service-slow-stop). Async-signal-safe.
fn note_termination(line: &[u8]) {
    let now = monotonic_nanos().max(1);
    if TERMINATION_AT_NANOS
        .compare_exchange(
            0,
            now,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_ok()
    {
        // SAFETY: write is async-signal-safe and `line` is a valid buffer of its length.
        let _ = unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
    }
}

/// The monotonic clock in nanoseconds, read with clock_gettime (async-signal-safe).
fn monotonic_nanos() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes only the supplied timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    u64::try_from(now.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0))
}

/// Whether this process was asked to terminate, once [`install_termination_handler`] has run
/// (#870 agentctl-service-slow-stop): the one predicate every long wait of a service reads.
#[must_use]
pub fn termination_requested() -> bool {
    terminated_flag().load(std::sync::atomic::Ordering::Relaxed)
}

/// How long a service may take to stop after SIGTERM before [`spawn_termination_guard`] takes
/// over. The guard's cleanup can add four and a half seconds of phase budgets at its 1 s grace,
/// plus scans, and more when a clean cleanup reached the cleanup lock first, so a stubborn
/// unit can pass the 5 s a stop should take; those budgets stay far inside systemd's 90 s.
pub const SERVICE_STOP_GRACE: Duration = Duration::from_secs(3);

/// How often [`sleep_unless_terminated`] looks at the termination flag.
const TERMINATION_POLL: Duration = Duration::from_millis(100);

/// Sleep for `duration`, or until termination is requested, whichever comes first; whether the
/// whole duration passed. A plain sleep resumes after the signal that sets the flag, so a
/// service that sleeps between passes never saw SIGTERM (#870 agentctl-service-slow-stop).
pub fn sleep_unless_terminated(duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if termination_requested() {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        thread::sleep(left.min(TERMINATION_POLL));
    }
}

/// End a service that was asked to terminate but has not stopped `grace` later (#870
/// agentctl-service-slow-stop): a thread that waits for the termination flag, then for `done`
/// for up to `grace`, then logs what it abandons, as `in_flight` describes it, and ends the
/// process as SIGTERM's default
/// action would, so that systemd counts the stop as clean and never waits out its stop timeout.
/// Locks are released with the process, and queue documents are written atomically, so what was
/// in flight is left as a crash would leave it, for the next start to recover.
pub fn spawn_termination_guard(
    service: &'static str,
    grace: Duration,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    in_flight: fn() -> Option<String>,
) {
    let spawned = thread::Builder::new()
        .name("agentctl-termination-guard".to_owned())
        .spawn(move || {
            while !termination_requested() {
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                thread::sleep(TERMINATION_POLL);
            }
            crate::unit_cleanup::log_unit_processes(service, "at the termination request");
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if done.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                thread::sleep(TERMINATION_POLL / 2);
            }
            // A stop that finished in the last poll interval runs its own cleanup. One that
            // returns later is serialised with this guard by the lock in `end_unit_survivors`.
            if done.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let what = in_flight().map_or_else(String::new, |what| format!(" ({what})"));
            eprintln!(
                "agentctl: {service} did not stop within {:.0}s of the termination request; \
                 abandoning what is still in flight{what} and exiting",
                grace.as_secs_f64()
            );
            crate::unit_cleanup::end_unit_survivors(service, Duration::from_secs(1));
            terminate_as_signalled();
        });
    if let Err(error) = spawned {
        eprintln!("agentctl: {service}: the termination guard could not start: {error}");
    }
}

/// After a stop: log how long `service` took after the termination request, so a slow stop can
/// be told from a slow start, log the other processes still in its systemd unit, and end them
/// ([`crate::unit_cleanup::end_unit_survivors`]) so the unit's stop does not wait for them (#870
/// agentctl-service-slow-stop). Does nothing when no termination was requested.
pub fn log_stop_time(service: &str) {
    let received = TERMINATION_AT_NANOS.load(std::sync::atomic::Ordering::SeqCst);
    if received == 0 && !termination_requested() {
        return;
    }
    if received != 0 {
        let elapsed = monotonic_nanos().saturating_sub(received);
        eprintln!(
            "agentctl: {service} stopped {:.1}s after the termination request",
            Duration::from_nanos(elapsed).as_secs_f64()
        );
    }
    crate::unit_cleanup::log_unit_processes(service, "stopped");
    crate::unit_cleanup::end_unit_survivors(service, crate::unit_cleanup::SURVIVOR_GRACE);
}

/// End the process as SIGTERM's default action does; exit 143 if that somehow does not.
fn terminate_as_signalled() -> ! {
    // SAFETY: restoring the default disposition and signalling this process take scalar
    // arguments; the default action of SIGTERM ends the process.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_DFL);
        libc::kill(libc::getpid(), libc::SIGTERM);
    }
    thread::sleep(Duration::from_secs(1));
    std::process::exit(143)
}

/// Production wall-clock runtime for readiness polling.
#[derive(Clone, Debug)]
pub struct SystemRuntime {
    origin: Instant,
    terminated: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Default for SystemRuntime {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            terminated: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

impl SystemRuntime {
    /// Mark this runtime terminated, as the termination handler marks every runtime:
    /// its waits end at their next poll.
    pub fn note_terminated(&self) {
        self.terminated
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The audit sender for a delivery: its real sender when known, else `fallback`.
pub(crate) fn sender_or(runtime: &dyn AgentRuntime, fallback: &str) -> String {
    let sender = runtime.audit_sender();
    if sender.is_empty() {
        fallback.to_owned()
    } else {
        sender
    }
}

impl AgentRuntime for SystemRuntime {
    fn second_enter_enabled(&self) -> bool {
        !matches!(
            std::env::var("AGENTCTL_SECOND_ENTER").as_deref(),
            Ok("0") | Ok("false") | Ok("off")
        )
    }
    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn cancelled(&self) -> bool {
        terminated_flag().load(std::sync::atomic::Ordering::Relaxed)
            || self.terminated.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A runtime that waits in real time, as [`SystemRuntime`] does, and counts as cancelled once
/// `limit` has passed since it was made, whatever cancelled its caller: for a short step that
/// must still run after the caller's own runtime was cancelled, such as taking a prompt back out
/// of a queue during a stop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GraceRuntime {
    origin: Instant,
    limit: Duration,
}

impl GraceRuntime {
    /// A runtime whose waits end `limit` from now.
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            origin: Instant::now(),
            limit,
        }
    }
}

impl AgentRuntime for GraceRuntime {
    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }

    fn cancelled(&self) -> bool {
        self.origin.elapsed() >= self.limit
    }
}

/// Resolve by stable session when supplied, then revalidate every asserted field.
pub fn resolve_target<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
) -> AgentResult<AgentPaneInfo> {
    resolve_target_with_runtime(client, target, &SystemRuntime::default())
}

pub(crate) fn resolve_target_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    runtime: &dyn AgentRuntime,
) -> AgentResult<AgentPaneInfo> {
    resolve_target_bounded(client, target, runtime, None)
}

/// [`resolve_target_with_runtime`] under a fleet-listing deadline
/// (#2573 agentctl-list-fast): the deadline is checked before every
/// pane read of the session scan, so the scan itself is bounded, not
/// only the stages around it. One pane read already in flight can add
/// its own bound (the client's 30 s control timeout) past the deadline.
pub(crate) fn resolve_target_with_deadline<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    deadline: (Instant, Duration),
) -> AgentResult<AgentPaneInfo> {
    resolve_target_bounded(client, target, &SystemRuntime::default(), Some(deadline))
}

fn resolve_target_bounded<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    runtime: &dyn AgentRuntime,
    deadline: Option<(Instant, Duration)>,
) -> AgentResult<AgentPaneInfo> {
    let expired = |deadline: Option<(Instant, Duration)>| {
        deadline.is_some_and(|(at, _)| Instant::now() >= at)
    };
    validate_target_authority(target)?;
    let asserted_pane = target.pane_id.as_deref();
    let mut pane_id = target.pane_id.clone();
    if let Some(session_value) = target.session_value.as_deref() {
        let mut matches = Vec::new();
        for pane in client.panes_with_runtime(runtime).map_err(client_error)? {
            if expired(deadline) {
                return Err(AgentError::delivery(
                    crate::subagents::probe_timeout_message(deadline.expect("checked expired").1),
                ));
            }
            // A pane that closed between the listing and its read isn't
            // a live match and can't be a duplicate either, so the scan
            // passes it by, as the session-bind scan does. The asserted
            // pane keeps its refusal, since that one is the target's own
            // absence rather than a neighbour's; a session-only target
            // asserts none, so every missing pane is skipped and finding
            // nothing stays the conservative answer below. Any other
            // failure still ends the scan, because a pane nobody could
            // read might be reporting this session.
            let info = match client.pane_info_with_runtime(&pane.pane_id, runtime) {
                Ok(info) => info,
                Err(error)
                    if Some(pane.pane_id.as_str()) != asserted_pane
                        && crate::client::missing_target(&error.to_string()).is_some() =>
                {
                    continue;
                }
                Err(error) => return Err(client_error(error)),
            };
            // A pane that reports no session can still be the target when its
            // foreground harness argv resumes the session (#947); a reported
            // session stays authoritative and is never overridden by argv.
            let derived_value = if info.session_value.is_none() {
                target.session_agent.as_deref().and_then(|agent| {
                    client
                        .foreground_session_with_runtime(&pane.pane_id, agent, runtime)
                        .ok()
                        .flatten()
                })
            } else {
                None
            };
            let effective = info.session_value.as_deref().or(derived_value.as_deref());
            let agent_matches = target.session_agent.as_deref().is_none_or(|agent| {
                info.session_agent.as_deref() == Some(agent)
                    || (info.session_value.is_none() && effective == Some(session_value))
            });
            if effective == Some(session_value) && agent_matches {
                matches.push(pane.pane_id);
            }
        }
        if matches.len() != 1 {
            return Err(AgentError::delivery(format!(
                "expected exactly one live pane for session {session_value:?}, found {}",
                matches.len()
            )));
        }
        let resolved = matches.remove(0);
        if asserted_pane.is_some_and(|asserted| asserted != resolved) {
            return Err(AgentError::delivery(format!(
                "refusing session target pane {resolved:?}: expected exact pane {asserted_pane:?}"
            )));
        }
        pane_id = Some(resolved);
    }
    let pane_id = pane_id
        .ok_or_else(|| AgentError::delivery("target needs --pane or a stable session value"))?;
    if expired(deadline) {
        return Err(AgentError::delivery(
            crate::subagents::probe_timeout_message(deadline.expect("checked expired").1),
        ));
    }
    let info = client
        .pane_info_with_runtime(&pane_id, runtime)
        .map_err(client_error)?;
    // Validate against the argv-derived session when the pane reports none
    // (#947); the returned info keeps Herdr's reported fields untouched.
    if info.session_value.is_none() {
        if let Some(agent) = target.session_agent.as_deref() {
            if let Ok(Some(value)) =
                client.foreground_session_with_runtime(&pane_id, agent, runtime)
            {
                let mut validated = info.clone();
                validated.session_agent = Some(agent.to_owned());
                validated.session_value = Some(value);
                validate_target_with_runtime(client, &validated, target, runtime)?;
                return Ok(info);
            }
        }
    }
    validate_target_with_runtime(client, &info, target, runtime)?;
    Ok(info)
}

/// Whether a live pane cwd is the recorded directory (#2342
/// agentctl-deleted-cwd-pane-identity).
///
/// The ordinary match comes first, so a real directory literally named
/// `x (deleted)` is still itself. Otherwise only the kernel's one exact
/// ` (deleted)` suffix is accepted, and only when `lstat` proves the
/// suffixed path not found: an existing literal directory or dangling
/// link, and every other error, fail closed. The stripped path is then
/// compared as an ordinary cwd is, so a removed directory and one
/// recreated at the same path both match, while another path never does.
/// This resolver-only rule does not widen the recipient check before
/// typing or any ownership proof elsewhere.
fn pane_cwd_matches(reported: &str, recorded: &Path) -> AgentResult<bool> {
    if real_path(Path::new(reported))? == real_path(recorded)? {
        return Ok(true);
    }
    let Some(stripped) = reported.strip_suffix(" (deleted)") else {
        return Ok(false);
    };
    if stripped.is_empty() {
        return Ok(false);
    }
    match fs::symlink_metadata(reported) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Ok(real_path(Path::new(stripped))? == real_path(recorded)?)
        }
        _ => Ok(false),
    }
}

fn validate_target_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    target: &Target,
    runtime: &dyn AgentRuntime,
) -> AgentResult<()> {
    let mut failures = Vec::new();
    if let Some(expected) = target.expected_agent.as_deref() {
        if info.agent.as_deref() != Some(expected) {
            failures.push(format!("agent is {:?}, expected {expected:?}", info.agent));
        }
    }
    if let Some(expected) = target.session_agent.as_deref() {
        if info.session_agent.as_deref() != Some(expected) {
            failures.push(format!(
                "session agent is {:?}, expected {expected:?}",
                info.session_agent
            ));
        }
    }
    if let Some(expected) = target.session_value.as_deref() {
        if info.session_value.as_deref() != Some(expected) {
            failures.push(format!(
                "session is {:?}, expected {expected:?}",
                info.session_value
            ));
        }
    }
    if let Some(expected) = target.expected_workspace.as_deref() {
        let actual = client
            .workspace_label_with_runtime(&info.workspace_id, runtime)
            .map_err(client_error)?;
        if actual != expected {
            failures.push(format!("workspace is {actual:?}, expected {expected:?}"));
        }
    }
    if let Some(expected) = target.expected_cwd.as_deref() {
        if !pane_cwd_matches(&info.cwd, expected)? {
            failures.push(format!(
                "cwd is {:?}, expected {:?}",
                info.cwd,
                real_path(expected)?.display().to_string()
            ));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AgentError::delivery(format!(
            "refusing pane {}: {}",
            info.pane_id,
            failures.join("; ")
        )))
    }
}

/// Largest prompt `agentctl send` types into an interactive agent, in bytes (#705
/// oversized-prompt): agentctl types a prompt through one Herdr call, whose argument the
/// system refuses over 128 KiB, so a larger one could never be typed.
pub const MAX_TYPED_PROMPT_BYTES: usize = 120 * 1024;

/// Prompt size above which `agentctl send` warns (#705 oversized-prompt): every harness shows
/// a paste this long collapsed, and Muse caps it in its transcript.
pub const LARGE_PROMPT_BYTES: usize = 16 * 1024;

/// Check the size of a prompt for an interactive agent (#705 oversized-prompt): an error over
/// [`MAX_TYPED_PROMPT_BYTES`], a warning over [`LARGE_PROMPT_BYTES`], else nothing.
pub fn prompt_size_check(text: &str) -> Result<Option<String>, String> {
    let bytes = text.len();
    if bytes > MAX_TYPED_PROMPT_BYTES {
        return Err(format!(
            "the prompt is {bytes} bytes, over the {MAX_TYPED_PROMPT_BYTES}-byte limit for an \
             interactive agent: agentctl types a prompt through one Herdr call, and the system \
             refuses a single argument over 128 KiB, so nothing was queued; write the content \
             to a file and send a short prompt that names the file"
        ));
    }
    if bytes > LARGE_PROMPT_BYTES {
        return Ok(Some(format!(
            "the prompt is {} KiB; every harness shows a paste this long collapsed ([Pasted \
             text] in Claude Code, [Pasted Content] in Muse and Codex) and Muse caps it in its \
             transcript, so neither the agent nor a person watching may read it whole; consider \
             writing the content to a file and sending a short prompt that names the file",
            bytes.div_ceil(1024)
        )));
    }
    Ok(None)
}

/// Who a queued prompt is for and from, recorded on the item at enqueue (#2874
/// agentctl-send-pending-no-recipient): the recipient's agent name and generation, and the
/// sender's agent name, so every later state of the prompt names its recipient without
/// reading the queue's binding. The generation is recorded only as a token marker
/// ([`token_marker`]); a raw token never reaches a queue record or an output.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnqueueStamps {
    /// The recipient agent's registered name, when the sender addressed one.
    pub recipient_agent: Option<String>,
    /// The recipient generation's raw token; stamped as its marker only.
    pub recipient_token: Option<String>,
    /// The sender agent's registered name, when known; derived from the prompt's sender
    /// header or `$AGENTCTL_AGENT` when this is `None`, except for a raw slash
    /// command, whose sender is only ever the explicit one (#2838).
    pub sender_agent: Option<String>,
    /// The authorization to type the text as one bare slash line (#2838):
    /// the item goes to `inbox.v2/` marked `raw`, with this provenance
    /// recorded additively as `raw_slash`, however it was queued.
    pub raw_slash: Option<crate::sender_header::RawSlashProvenance>,
    /// The pacing tier this send asked for (#3131), carried here
    /// rather than in the environment, so an inherited value can
    /// neither stamp internal enqueues nor write a tier the typed
    /// queue item refuses. Only `update` and `blocker` are written.
    pub pacing_tier: Option<String>,
    /// Why a blocker is time-sensitive; written only beside a tier.
    pub pacing_reason: Option<String>,
    /// When a tier0 digest became owed; written only beside status.
    pub pacing_owed_since: Option<f64>,
    /// Entries in a tier0 digest flush.
    pub pacing_entry_count: Option<usize>,
    /// How a drain must order this item against the rest of its queue.
    /// An item carrying one is agentctl's own internal work (a fresh
    /// conversation's teaching or its notice), so the enqueue clears any
    /// pacing tier beside it and keeps it in ordinary `inbox/`.
    pub delivery_order: Option<agent_queue::queue::DeliveryOrder>,
    /// Derive no sender from the text or `$AGENTCTL_AGENT`: only an
    /// explicit `sender_agent` is stamped. Agentctl's own words must not
    /// borrow the shell that happened to queue them, much as a raw slash
    /// command's sender is only ever the explicit one.
    pub no_derived_sender: bool,
}

/// Why `provenance` is not one a raw slash command may carry, if it isn't:
/// a nonempty sender, an exact proof, and a sender generation id for every
/// agent proof and none for the owner console (#2838).
fn check_raw_slash_provenance(
    provenance: &crate::sender_header::RawSlashProvenance,
) -> std::result::Result<(), String> {
    if provenance.sender.trim().is_empty() {
        return Err("raw_slash sender must be a nonempty string".to_owned());
    }
    if !crate::sender_header::RAW_SLASH_PROOFS.contains(&provenance.proof.as_str()) {
        return Err(format!(
            "raw_slash proof {:?} is not one of {:?}",
            provenance.proof,
            crate::sender_header::RAW_SLASH_PROOFS
        ));
    }
    match (&provenance.sender_token, provenance.proof.as_str()) {
        (None, "owner-console") => Ok(()),
        (Some(_), "owner-console") => {
            Err("an owner-console raw_slash carries no sender_token".to_owned())
        }
        (Some(token), _) if !token.trim().is_empty() => Ok(()),
        _ => Err("an agent raw_slash proof needs a nonempty sender_token".to_owned()),
    }
}

/// The `raw_slash` value an enqueue records, `sender_token` only when the
/// provenance has one.
fn raw_slash_value(provenance: &crate::sender_header::RawSlashProvenance) -> Value {
    let mut value = json!({"sender": provenance.sender, "proof": provenance.proof});
    if let Some(token) = &provenance.sender_token {
        value["sender_token"] = json!(token);
    }
    value
}

/// The valid raw slash provenance `document` carries (#2838): `Ok(None)`
/// when it has no `raw_slash` key, an error when the key is present, `null`
/// included, but anything about the item is not exactly one authorized bare
/// slash line — the provenance, `raw`, the stored text as its own trimmed
/// slash line, and the text a drain would type. Unknown keys inside
/// `raw_slash` are additive and ignored, so a newer writer's fields do not
/// make the item malformed here.
fn valid_raw_slash(
    document: &Map<String, Value>,
) -> std::result::Result<Option<crate::sender_header::RawSlashProvenance>, String> {
    let Some(value) = document.get("raw_slash") else {
        return Ok(None);
    };
    let object = value
        .as_object()
        .ok_or_else(|| "raw_slash must be an object".to_owned())?;
    let string = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let provenance = crate::sender_header::RawSlashProvenance {
        sender: string("sender").unwrap_or_default(),
        proof: string("proof").unwrap_or_default(),
        sender_token: match object.get("sender_token") {
            None => None,
            Some(Value::String(token)) => Some(token.clone()),
            Some(_) => return Err("raw_slash sender_token must be a string".to_owned()),
        },
    };
    check_raw_slash_provenance(&provenance)?;
    if !raw_prompt(document) {
        return Err("a raw_slash item must be marked raw".to_owned());
    }
    let text = document
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "a raw_slash item has no string text".to_owned())?;
    if crate::sender_header::validate_raw_slash(text).as_deref() != Ok(text) {
        return Err(format!(
            "a raw_slash text must be exactly one trimmed slash line: {text:?}"
        ));
    }
    // A deferred opening or shown controls (`sent_at`/`opening`, `raw_text`)
    // that would make a drain type anything but the slash line is malformed,
    // never a command with words around it.
    if !typed_text(document).is_ok_and(|typed| typed == text) {
        return Err("a raw_slash item would not be typed as its slash line".to_owned());
    }
    Ok(Some(provenance))
}

/// A raw slash item
/// with any typing stamp, or the `possibly_submitted` flag alone, is
/// never typed again (#2838).
fn typing_may_have_reached(document: &Map<String, Value>) -> bool {
    agent_queue::queue::typing_may_have_reached(document)
}

/// The typing stamps without the stamp written *before* the first input
/// effect: on a not-staged ending `paste_started_at` alone is that stamp
/// and a refused effect (every confirmed write notes its own stamp, and a
/// paste left stranded or stalled says so in its detail), so it must not
/// condemn a command nothing typed (#2838). A pending item found carrying
/// it is different — no ending was recorded — and keeps
/// [`typing_may_have_reached`].
fn confirmed_typing_evidence(document: &Map<String, Value>) -> bool {
    document.get("typing_began") == Some(&Value::Bool(true))
        || TYPING_EVIDENCE_KEYS
            .iter()
            .filter(|key| **key != "paste_started_at")
            .any(|key| document.contains_key(*key))
}

/// File the pending raw slash item at `path` when no drain may type it
/// (#2838), and say whether it did: a malformed `raw_slash` is
/// `invalid_message` when nothing was ever typed, and an item typing may
/// already have reached — stranded, lost, stamped, or flagged
/// `possibly_submitted` with no stamp beside it — is
/// `possibly_submitted`, malformed or not. Neither is ever typed bare or
/// as an ordinary prompt.
fn file_untypable_raw_slash(
    directories: &QueueDirectories,
    path: &Path,
    document: &Map<String, Value>,
) -> AgentResult<bool> {
    if !document.contains_key("raw_slash") {
        return Ok(false);
    }
    let typed = typing_may_have_reached(document);
    let detail = match valid_raw_slash(document) {
        Err(why) => format!("invalid raw slash command (#2838): {why}"),
        Ok(_) if typed => "raw slash command may already have been typed (#2838): its record \
                           carries typing evidence, so it is never typed or flushed again"
            .to_owned(),
        Ok(_) => return Ok(false),
    };
    let mut document = document.clone();
    if typed {
        document.insert("typing_began".to_owned(), Value::Bool(true));
    }
    file_undelivered(
        directories,
        path,
        document,
        &detail,
        if typed {
            "possibly_submitted"
        } else {
            "invalid_message"
        },
    )?;
    Ok(true)
}

/// File a pending `raw_slash` item found in a headless queue (#2838), where
/// handing its bare text to the harness would interpret it with no idle
/// gate and no answer proof: typed evidence files possibly-submitted, an
/// untyped cancelled or expired item is set aside as usual (`None`), and
/// any other untyped one files `invalid_message` (proven not typed). The
/// caller holds the delivery lock and calls this only for a `raw_slash`
/// document; the return is the filing's `(outcome, detail)`.
pub(crate) fn file_headless_raw_slash(
    root: &Path,
    directories: &QueueDirectories,
    path: &Path,
    document: &Map<String, Value>,
) -> AgentResult<Option<(&'static str, String)>> {
    let typed = typing_may_have_reached(document);
    if !typed {
        if let Some((reason, detail)) = set_aside_reason(
            directories,
            &message_id_from_path(path)?,
            document,
            now_millis(),
        ) {
            set_aside(root, directories, path, document.clone(), reason, &detail)?;
            return Ok(None);
        }
    }
    let (outcome, detail) = if typed {
        (
            "possibly_submitted",
            "raw slash command may already have been typed (#2838) and a headless \
             harness has no pane to prove it by, so it is never handed over again"
                .to_owned(),
        )
    } else {
        (
            "invalid_message",
            "a raw slash command needs an interactive pane (#2838); this headless \
             queue cannot deliver it, so nothing was handed to the harness"
                .to_owned(),
        )
    };
    let mut document = document.clone();
    if typed {
        document.insert("typing_began".to_owned(), Value::Bool(true));
    }
    file_undelivered(directories, path, document, &detail, outcome)?;
    Ok(Some((outcome, detail)))
}

/// Whether any phase of `root` holds `message_id` as a `raw_slash` item
/// (#2838), by the key alone. An invalid id or unreadable item answers no:
/// the path that asked refuses those on its own terms.
pub(crate) fn id_holds_raw_slash(root: &Path, message_id: &str) -> bool {
    if agent_queue::queue::validate_message_id(message_id).is_err() {
        return false;
    }
    let filename = format!("{message_id}.json");
    QueueDirectories::new(root)
        .states()
        .iter()
        .any(|(directory, _)| {
            load_message(&directory.join(&filename))
                .is_ok_and(|document| document.contains_key("raw_slash"))
        })
}

/// A generation token's public marker, `sha256:<12 hex>` (#2743 convention): enough to tell
/// two generations apart in a receipt, never enough to act as one.
#[must_use]
pub fn token_marker(token: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(token.as_bytes()));
    format!("sha256:{}", &digest[..12])
}

/// The sender agent a prompt's own text names: its sender header's sender, when it has one.
/// pub(crate) for a caller that puts framing above a brief (the
/// one-time orientation): the hand-written header no longer stands
/// on the first line, so that caller reads it from the pristine
/// brief and stamps it explicitly.
pub(crate) fn header_sender(text: &str) -> Option<String> {
    text.lines()
        .next()
        .and_then(|first| crate::sender_header::parse(first.trim()))
        .map(|header| header.sender)
        .filter(|sender| !sender.trim().is_empty())
}

/// The sender to stamp on an item: the caller's word, else the prompt's sender header, else
/// `$AGENTCTL_AGENT` when it names one agent (no whitespace, no path separators).
fn stamped_sender(stamps: &EnqueueStamps, text: &str) -> Option<String> {
    // A raw slash command has no header to derive a sender from, and
    // `$AGENTCTL_AGENT` in the queueing process is not its sender (#2838):
    // only the explicit agent (never the owner console) is stamped.
    if stamps.raw_slash.is_some() || stamps.no_derived_sender {
        return stamps.sender_agent.clone();
    }
    if let Some(sender) = &stamps.sender_agent {
        return Some(sender.clone());
    }
    if let Some(sender) = header_sender(text) {
        return Some(sender);
    }
    std::env::var("AGENTCTL_AGENT").ok().filter(|name| {
        !name.trim().is_empty()
            && name.trim() == name
            && !name.contains(char::is_whitespace)
            && !name.contains(['/', '\\'])
    })
}

/// Persist one ordinary prompt before any readiness or transport
/// operation. Ordinary only: a producer sending anything else calls
/// [`enqueue_kind`], so nothing inherits work-bearing by silence.
pub fn enqueue(root: &Path, text: &str, message_id: Option<&str>) -> AgentResult<String> {
    enqueue_kind(root, text, message_id, SendKind::Ordinary)
}

/// [`enqueue`] for a prompt of `kind`.
pub fn enqueue_kind(
    root: &Path,
    text: &str,
    message_id: Option<&str>,
    kind: SendKind,
) -> AgentResult<String> {
    Ok(enqueue_internal(
        root,
        text,
        message_id,
        true,
        None,
        false,
        None,
        &SystemRuntime::default(),
        &EnqueueStamps::default(),
        kind,
    )?
    .id)
}

/// Persist one prompt; one with a `not_after`, a `supersede_key` or raw slash
/// provenance (#2838) goes to `inbox.v2/`, which drainers that do not honour
/// them never read. A supersede key forces the serializing lock:
/// the scan-and-set-aside must be exact against a concurrent drain.
#[allow(clippy::too_many_arguments)]
fn enqueue_internal(
    root: &Path,
    text: &str,
    message_id: Option<&str>,
    serialize: bool,
    not_after: Option<u64>,
    raw: bool,
    supersede_key: Option<&str>,
    runtime: &dyn AgentRuntime,
    stamps: &EnqueueStamps,
    kind: SendKind,
) -> AgentResult<agent_queue::queue::Enqueued> {
    if text.is_empty() {
        return Err(AgentError::delivery("message must not be empty"));
    }
    // A raw slash command is stored as exactly its validated trimmed line,
    // raw and in `inbox.v2/`, whatever path queued it (#2838) — a queue-only
    // caller passes `raw: false` and still cannot land it as an ordinary
    // prompt an older drainer would type.
    let slash_text = stamps
        .raw_slash
        .as_ref()
        .map(|provenance| {
            check_raw_slash_provenance(provenance)
                .and_then(|()| crate::sender_header::validate_raw_slash(text))
        })
        .transpose()
        .map_err(AgentError::delivery)?;
    let text = slash_text.as_deref().unwrap_or(text);
    let raw = raw || stamps.raw_slash.is_some();
    // What the drain would refuse every time is refused here, so the sender learns it (#2804).
    if let Some(refusal) = enqueue_refusal(text, raw, Some(MAX_TYPED_PROMPT_BYTES)) {
        return Err(AgentError::delivery(refusal));
    }
    if let Some(key) = supersede_key {
        agent_queue::queue::validate_supersede_key(key)?;
    }
    if stamps.delivery_order.is_some()
        && (not_after.is_some() || supersede_key.is_some() || stamps.raw_slash.is_some())
    {
        // The order belongs on an ordinary inbox item, where both
        // editions can drain it. A deadline, a supersede key or raw
        // slash provenance would move it to the lane only one of them
        // reads, so the combination is refused rather than quietly
        // filed where the teaching could never land.
        return Err(AgentError::delivery(
            "a delivery_order item stays in inbox/: it cannot also carry not_after, \
             a supersede key or raw slash provenance",
        ));
    }
    let waiter = RuntimeWaiter(runtime);
    let lane = if not_after.is_some() || supersede_key.is_some() || stamps.raw_slash.is_some() {
        Lane::InboxV2
    } else {
        Lane::Inbox
    };
    Ok(agent_queue::queue::enqueue_into_outcome(
        root,
        lane,
        message_id,
        serialize || supersede_key.is_some(),
        &waiter,
        |identifier| {
            let mut item = enqueued_item(identifier, text, raw);
            if let Some(not_after) = not_after {
                item[agent_queue::queue::NOT_AFTER] = json!(not_after);
            }
            if let Some(key) = supersede_key {
                item[agent_queue::queue::SUPERSEDE_KEY] = json!(key);
            }
            // A raw slash command is `raw` whatever the caller said:
            // its provenance is the proof, and raw isn't work.
            agent_queue::schema::stamp_send_kind(
                &mut item,
                if stamps.raw_slash.is_some() {
                    SendKind::Raw
                } else {
                    kind
                },
            );
            // The recipient and sender, recorded at enqueue (#2874): additive fields an
            // older reader carries in the item's extra map and never acts on.
            if let Some(agent) = &stamps.recipient_agent {
                item["recipient_agent"] = json!(agent);
            }
            if let Some(token) = &stamps.recipient_token {
                item["recipient_token"] = json!(token_marker(token));
            }
            if let Some(sender) = stamped_sender(stamps, text) {
                item["sender_agent"] = json!(sender);
            }
            if let Some(order) = &stamps.delivery_order {
                item[agent_queue::queue::DELIVERY_ORDER] =
                    serde_json::to_value(order).expect("a delivery order serializes");
            }
            // An ordering item clears pacing: the manager's current tier
            // is for the send that asked for it, and a notice spaced 45
            // seconds behind the orientation it follows would hold the
            // whole queue for the spacing.
            if let Some(tier) = stamps
                .delivery_order
                .is_none()
                .then_some(stamps.pacing_tier.as_deref())
                .flatten()
                .filter(|tier| matches!(*tier, "status" | "update" | "blocker"))
            {
                item["pacing_tier"] = json!(tier);
                if let Some(reason) = &stamps.pacing_reason {
                    item["pacing_reason"] = json!(reason);
                }
                if let Some(since) = stamps.pacing_owed_since {
                    item["pacing_owed_since"] = json!(since);
                }
                if let Some(entries) = stamps.pacing_entry_count {
                    item["pacing_entry_count"] = json!(entries);
                }
            }
            if let Some(provenance) = &stamps.raw_slash {
                item["raw_slash"] = raw_slash_value(provenance);
            }
            item
        },
    )?)
}

/// The document `enqueue` writes for `text`. A raw prompt's document is the plain item
/// marked `raw`, its text exactly as given: no deferred-time opening is made of words that
/// must reach the composer verbatim (#1136 raw-message-bridge).
pub(crate) fn enqueued_item(identifier: &str, text: &str, raw: bool) -> Value {
    let mut item = if raw {
        let mut item = agent_queue::queue::plain_item(identifier, text);
        item["raw"] = json!(true);
        item
    } else {
        // A chat request prompt names its message's create time, so the drain can open its
        // first line with the delay as of typing; the stored text stays printable. See
        // `prompt_time`.
        match crate::prompt_time::queue_deferred(text, crate::prompt_time::now_millis()) {
            Some(queued) => json!({
                "id": identifier,
                "text": queued.text,
                "sent_at": queued.sent_at,
                "opening": queued.opening,
                "queued_at": unix_seconds(),
                "delivery_attempts": 0,
            }),
            None => agent_queue::queue::plain_item(identifier, text),
        }
    };
    // Stored under the text rule, after the send-time field was resolved: its placeholder
    // characters are replaced by then, and what remains is shown (#2804).
    store_shown(&mut item, identifier);
    item
}

/// Count prompts a settlement proved delivered without this drain
/// typing them, once each however many passes saw the proof.
fn count_reclassified(
    delivered: &mut Vec<String>,
    reclassified: &mut Vec<String>,
    identifiers: Vec<String>,
) {
    for identifier in identifiers {
        if !reclassified.contains(&identifier) {
            reclassified.push(identifier.clone());
        }
        if !delivered.contains(&identifier) {
            delivered.push(identifier);
        }
    }
}

/// What the attempt bound did with a pending prompt.
enum AttemptBound {
    /// The count is under the bound, so the prompt may type.
    Clear,
    /// The queue's own bound filed it possibly submitted.
    Filed,
    /// A retirement won over the bound, under this identifier.
    Cancelled(String),
    /// A caller's smaller budget kept it pending, in these words.
    Blocked(String),
}

/// Judge `attempts` against `max_attempts` for the pending prompt at
/// `path`, with the delivery lock held. A drain asks twice — at the
/// item's turn, and again on the document the reload judgment merged
/// after the readiness wait, when a copy that arrived while the lock
/// was dropped can have spent the count — and both asks have to give
/// the same answer, so they share this one reading.
fn attempt_bound(
    root: &Path,
    directories: &QueueDirectories,
    path: &Path,
    identifier: &str,
    document: &Map<String, Value>,
    attempts: u64,
    max_attempts: u64,
) -> AgentResult<AttemptBound> {
    if attempts < max_attempts {
        return Ok(AttemptBound::Clear);
    }
    // A retirement that landed while this item was read (a hand move
    // writes no tombstone) wins over the bound: filing it, or writing
    // pending here, would resurrect it (#2022). A merged copy whose own
    // deadline passed goes aside the same way.
    if let Some((reason, detail)) = set_aside_reason(
        directories,
        &message_id_from_path(path)?,
        document,
        now_millis(),
    ) {
        return Ok(AttemptBound::Cancelled(if path.exists() {
            set_aside(root, directories, path, document.clone(), reason, &detail)?
        } else {
            identifier.to_owned()
        }));
    }
    // At the queue's own attempt bound the prompt is filed, its earlier
    // attempts possibly submitted, and the prompts behind an ordinary
    // one go on (#2804). Behind a barrier they don't: the gate ranks the
    // filing in `failed/` beside the pending barriers, in both
    // editions, so the queue stays held until an operator requeues or
    // cancels the teaching. Under a caller's smaller per-call budget (a
    // single-prompt drain's re-probe limit) it stays pending and the
    // drain stops, as before: the next ordinary drain owns it.
    if max_attempts >= DEFAULT_MAX_ATTEMPTS {
        let detail = format!(
            "{}: message {identifier} reached the maximum delivery-attempt count \
             ({attempts} >= {max_attempts}); it will not be retried",
            agent_queue::text::OUT_OF_ATTEMPTS_KIND,
        );
        file_undelivered(
            directories,
            path,
            document.clone(),
            &detail,
            "possibly_submitted",
        )?;
        return Ok(AttemptBound::Filed);
    }
    let detail = format!(
        "message {identifier} reached the maximum delivery-attempt count \
         ({attempts} >= {max_attempts}); retained pending",
    );
    let mut document = document.clone();
    document.insert("delivery_state".to_owned(), json!("pending"));
    document.insert("delivery_error".to_owned(), json!(detail));
    document.insert("delivery_blocked_at".to_owned(), json!(unix_seconds()));
    atomic_json(path, &Value::Object(document))?;
    Ok(AttemptBound::Blocked(detail))
}

/// Serialize and drain a FIFO with production timing.
pub fn drain<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    options: DrainOptions,
) -> AgentResult<QueueResult> {
    drain_with_runtime(client, target, root, options, &SystemRuntime::default())
}

/// Serialize and drain a FIFO using an injected runtime.
pub fn drain_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
) -> AgentResult<QueueResult> {
    drain_with_runtime_binding(client, target, root, options, runtime, false, None)
}

pub(crate) fn drain_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    options: DrainOptions,
) -> AgentResult<QueueResult> {
    drain_with_runtime_binding(
        client,
        target,
        root,
        options,
        &SystemRuntime::default(),
        true,
        None,
    )
}

pub(crate) fn drain_managed_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
) -> AgentResult<QueueResult> {
    drain_with_runtime_binding(client, target, root, options, runtime, true, None)
}

fn drain_with_runtime_binding<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    mut options: DrainOptions,
    runtime: &dyn AgentRuntime,
    allow_legacy_workspace_binding: bool,
    priority_only: Option<String>,
) -> AgentResult<QueueResult> {
    // Everything this drain types is recorded in this queue, which is how a draft it finds left
    // in the composer is told to be one it typed (#720 agentctl-muse-stale-draft).
    let queued = QueueRuntime {
        inner: runtime,
        queue: root.to_path_buf(),
    };
    // A prompt this drain starts typing is typed to its end: the send's deadline does not cut a
    // paste or its verification (see [`AgentRuntime::deadline_free`]).
    let typing_queued = QueueRuntime {
        inner: runtime.deadline_free().unwrap_or(runtime),
        queue: root.to_path_buf(),
    };
    let typing_runtime: &dyn AgentRuntime = &typing_queued;
    let runtime: &dyn AgentRuntime = &queued;
    let started = runtime.monotonic();
    // Lock waits end at the lock timeout, and never later than the drain's deadline.
    let lock_bound = match (options.lock_timeout, options.deadline) {
        (Some(limit), Some(deadline)) => Some(limit.min(deadline)),
        (limit, deadline) => limit.or(deadline),
    };
    let bounded = lock_bound.map(|limit| UntilRuntime {
        inner: runtime,
        until: started.saturating_add(limit),
    });
    let lock_runtime: &dyn AgentRuntime = match &bounded {
        Some(bounded) => bounded,
        None => runtime,
    };
    // Whether this drain has begun typing the prompt it is currently
    // delivering. It is reset once that prompt's outcome is safely
    // committed under the retaken queue lock. A lock wait given up
    // on before typing — its lock bound passed, or its runtime was
    // cancelled — has typed nothing, and every prompt it might have
    // typed is durable in this queue: that is Pending, whichever of
    // the drain's locks the wait was for. Passing such a wait
    // through as an untyped delivery error instead would make the
    // same unsubmitted state report differently depending on which
    // lock happened to be contended. Once typing may have happened,
    // that same given-up wait is possibly submitted instead: a
    // typed prompt reported pending (safe to resend) could be
    // typed again.
    let typing_started = std::cell::Cell::new(false);
    let lock_limit = |error: AgentError| {
        if typing_started.get() {
            if lock_runtime.cancelled() {
                return AgentError::PossiblySubmitted(UndeliveredMessage {
                    message: format!(
                        "a lock of queue {} could not be taken after a prompt may already \
                         have been typed; it must not be resent — it stays claimed in \
                         inflight: {error}",
                        root.display()
                    ),
                    message_id: String::new(),
                    artifact: root.to_path_buf(),
                    still_queued: false,
                    blocked_id: None,
                });
            }
            return error;
        }
        if runtime.cancelled() {
            // Name the real wait (#1775 (b)): only a genuine lock acquisition
            // is a lock wait; a Herdr failure or a composer wait that the
            // caller's cancellation cut short is named as itself, never
            // blamed on a queue lock nobody held.
            let detail = error.to_string();
            let waited = if detail.contains("cannot invoke Herdr")
                || detail.contains("Herdr control operation was cancelled")
            {
                CANCELLED_WAITING_HERDR
            } else if detail.contains("composer") {
                CANCELLED_WAITING_COMPOSER
            } else if detail.contains(TARGET_LOCK_WAIT) {
                // #2575: the pane's host-wide target lock is not a lock of this queue.
                CANCELLED_WAITING_TARGET_LOCK
            } else {
                CANCELLED_WAITING_QUEUE_LOCK
            };
            let queue = if waited.contains("lock of queue") {
                format!(" {}", root.display())
            } else {
                String::new()
            };
            return AgentError::Pending(UndeliveredMessage {
                message: format!("{waited}{queue}: {error}"),
                message_id: String::new(),
                artifact: root.to_path_buf(),
                still_queued: true,
                blocked_id: None,
            });
        }
        match lock_bound {
            Some(limit)
                if lock_runtime.cancelled() && error.to_string().contains("waiting to lock") =>
            {
                // #2575: name the lock that stayed held. LOCK_BOUND_HELD stays in the text either
                // way, so `pending_retryable` treats both alike.
                let held = if error.to_string().contains(TARGET_LOCK_WAIT) {
                    "the pane's host-wide target lock".to_owned()
                } else {
                    format!("a lock of queue {}", root.display())
                };
                AgentError::Pending(UndeliveredMessage {
                    message: format!(
                        "{held} {LOCK_BOUND_HELD} {}s lock bound; nothing was typed: {error}",
                        limit.as_secs_f64()
                    ),
                    message_id: String::new(),
                    artifact: root.to_path_buf(),
                    still_queued: true,
                    blocked_id: None,
                })
            }
            // The same bound also covers the pane lookups around the target lock. Cut there, the
            // drain learned nothing about the pane or the lock, so the send looks again (#700).
            Some(limit)
                if lock_runtime.cancelled()
                    && error
                        .to_string()
                        .contains("Herdr control operation was cancelled") =>
            {
                AgentError::Pending(UndeliveredMessage {
                    message: format!(
                        "{PROBE_CUT_SHORT} of {}s; nothing was typed: {error}",
                        limit.as_secs_f64()
                    ),
                    message_id: String::new(),
                    artifact: root.to_path_buf(),
                    still_queued: true,
                    blocked_id: None,
                })
            }
            _ => error,
        }
    };
    let directory_identity =
        bind_queue_with_runtime(root, target, lock_runtime, allow_legacy_workspace_binding)
            .map_err(lock_limit)?;
    let directories = QueueDirectories::new(root);
    let queue_lock_path = root.join(".delivery.lock");
    // The queue lock is held only to claim and commit items (#1480): it is
    // released across the target-lock wait, readiness waits and typing, so a
    // concurrent send never waits out a delivery it is not part of. Claimed
    // items sit in `inflight/` under their per-item claim lock, which
    // start-of-drain recovery leaves to their owner (see agent-queue).
    // Held locks unlock explicitly on drop: releasing by closing the
    // descriptor alone would keep the flock held while any child
    // forked under it (every Herdr call spawns one) sits between fork
    // and exec, and the next take would find it spuriously busy.
    let take_queue_lock =
        |lock_runtime: &dyn AgentRuntime| -> AgentResult<agent_queue::fsio::HeldLock> {
            let lock = open_private_lock(&queue_lock_path, "queue delivery lock")?;
            lock_exclusive_with_runtime(&lock, &queue_lock_path, "queue delivery", lock_runtime)
                .map_err(lock_limit)?;
            let lock = agent_queue::fsio::HeldLock::new(lock);
            verify_queue_lock(
                root,
                directory_identity,
                &queue_lock_path,
                &lock,
                "queue delivery lock",
            )?;
            Ok(lock)
        };
    // Hold the queue lock again after a wait or typing run without it,
    // yielding the pane first when delivery is held (#2640): whether
    // the pane was released and retaken, so nothing read under it
    // before the yield may be trusted without a recheck. Delivery is
    // tried without waiting under the pane; a holder may itself be
    // waiting for this pane in the documented order (rename, move,
    // repair, revive, a stop that locked its queue first), and with
    // no lock timeout and no deadline a wait here would be permanent.
    // A try is not a wait, so it adds no edge to the lock order, and a
    // caller that already holds delivery counts as held, never as
    // contention. Only the exact pane is retaken, never a fresh
    // resolution that could lock a different pane than the one typed
    // into; both waits keep this drain's lock bound and naming.
    let retake_queue_lock = |target_lock: &mut Option<TargetLock>,
                             locked_pane_id: Option<&str>|
     -> AgentResult<(agent_queue::fsio::HeldLock, bool)> {
        let lock = open_private_lock(&queue_lock_path, "queue delivery lock")?;
        if let Some(lock) =
            agent_queue::fsio::try_lock_exclusive(lock, &queue_lock_path, "queue delivery")?
        {
            verify_queue_lock(
                root,
                directory_identity,
                &queue_lock_path,
                &lock,
                "queue delivery lock",
            )?;
            return Ok((lock, false));
        }
        if target_lock.is_none() {
            return Ok((take_queue_lock(lock_runtime)?, false));
        }
        *target_lock = None;
        let queue_lock = take_queue_lock(lock_runtime)?;
        let pane = locked_pane_id.expect("target lock always records its pane");
        *target_lock = Some(
            lock_target_with(pane, "host-wide target lock", |file, path| {
                lock_exclusive_with_runtime(file, path, TARGET_LOCK_WAIT, lock_runtime)
            })
            .map_err(lock_limit)?,
        );
        Ok((queue_lock, true))
    };
    let mut queue_lock = take_queue_lock(lock_runtime)?;
    // The work a standing barrier holds takes its pending-bound
    // exemption before anything below can settle that barrier —
    // recovery, a tombstone, expiry, transcript proof, or this drain
    // typing the teaching and then stopping at a limit or a blocked
    // pane. Priority and limited drains come through here too, so the
    // backlog they skip is stamped exactly as the backlog a full
    // drain would have typed.
    agent_queue::queue::record_delivery_order_holds(&directories)?;
    let mut delivered = Vec::new();
    // An item a previous process may have typed goes back to pending as
    // stranded before anything is quarantined: this drain presses Enter on
    // its paste if the composer still holds it, and never types it again,
    // instead of filing it possibly submitted unseen (#884 item 4 (D)).
    let _repended_stranded = repend_stranded_inflight(&directories)?;
    let mut quarantined = recover_inflight(&directories)?;
    // A cancel that couldn't take the lock left its tombstone on a failed
    // barrier; this drain records the release on the filing itself.
    agent_queue::queue::settle_cancelled_failed_barriers(&directories)?;
    let mut reclassified = Vec::new();
    // A processed record beside a failed barrier needs no transcript
    // look, and this scan runs whether or not the target resolves
    // below: recovery alone, or a pane nobody can resolve, used to
    // leave that barrier holding for want of a proof scan.
    count_reclassified(
        &mut delivered,
        &mut reclassified,
        agent_queue::queue::settle_processed_failed_barriers(&directories)?,
    );
    quarantined.retain(|id| !reclassified.contains(id));
    let mut cancelled = Vec::new();
    // Prompts that waited past the pending bound without ever being typed end here, set aside
    // and never typed, before this drain types anything (#2874): a blocked head no longer keeps
    // the prompts behind it waiting forever.
    if let Some(bound) = options.pending_expiry {
        let (expired, settled) = expire_pending_locked(root, &directories, bound, now_millis())?;
        cancelled.extend(expired);
        count_reclassified(&mut delivered, &mut reclassified, settled);
    }
    // A digest item recovered in flight is best-effort, at most once: set
    // it aside in cancelled/, never filed to failed/ or retried (#903).
    quarantined.retain(|id| {
        // A raw slash command under a caller-chosen digest-shaped id is
        // no digest (#2838): its possibly-submitted filing stands.
        let raw_slash = load_message(&directories.failed.join(format!("{id}.json")))
            .is_ok_and(|document| document.contains_key("raw_slash"));
        if !raw_slash && id.starts_with(crate::failed_digest::DIGEST_ID_PREFIX) {
            let filename = format!("{id}.json");
            let _ = agent_queue::queue::prepare_lane(root, &directories.cancelled);
            let _ = fs::rename(
                directories.failed.join(&filename),
                directories.cancelled.join(&filename),
            );
            let _ = fs::rename(
                directories.failed.join(format!("{filename}.error")),
                directories.cancelled.join(format!("{filename}.error")),
            );
            cancelled.push(id.clone());
            false
        } else {
            true
        }
    });
    // A filing the transcript now proves delivered is reclassified before this drain
    // types anything (#2875): its sender is told it arrived, and no resend duplicates it.
    // A target that cannot be resolved proves nothing and leaves every filing standing.
    // The result names these apart from the prompts this drain types, and an item
    // recovery had just quarantined leaves that list too, because it isn't retained
    // in failed/ any more (#1434).
    // Resolving a Muse pane costs several Herdr subprocesses, and most
    // probes need neither result: pacing is off outside the watcher, and a
    // queue whose filings reclassification couldn't touch has nothing
    // for it to do. Reading the failed lane and the holding barriers
    // under the delivery lock decides that exactly, so skipping the
    // resolve cannot skip a reclassification or a duplicate's refusal.
    let needs_prelude = options.pace_messages || has_reclassification_work(&directories);
    let prelude = if needs_prelude {
        resolve_target(client, target).ok()
    } else {
        None
    };
    if let Some(info) = prelude {
        // Tier0's idle gate rests on the pane this drain resolved,
        // not the watcher's earlier observation (#3131).
        options.pacing_recipient_idle = matches!(info.status.as_str(), "idle" | "done");
        let proved = reclassify_unproven_locked(client, &info, root, runtime)?;
        quarantined.retain(|id| !proved.contains(id));
        count_reclassified(&mut delivered, &mut reclassified, proved);
    }
    // Recovery, expiry and reclassification above can each settle the
    // last copy a tombstone named, and an older revive could leave
    // one standing beside a settled copy outright. Removing the
    // spent ones here, under the delivery lock, is what stops the
    // other edition refusing this queue for a cancellation that's
    // already done its work; a live copy, a barrier filing and an
    // unknown id all keep theirs.
    agent_queue::queue::sweep_spent_tombstones(&directories)?;
    let mut typed = 0_usize;
    let mut blocked = None;
    // The prompt the drain stopped at, when one did (#2804): watch names it.
    let mut blocked_id: Option<String> = None;
    // The first slash a working pane held while ordinary prompts passed
    // it (#3180): the result names it when nothing later blocked it.
    let mut held_slash: Option<(String, String)> = None;
    // The first prompt a delivery order held, so the result can name the
    // gate even when a readiness refusal stopped the drain first.
    let mut held_order: Option<(String, String)> = None;
    // The first prompt another copy of itself held, so the result
    // never claims delivered while that copy stands pending unnamed.
    let mut held_duplicate: Option<(String, String)> = None;
    // Burst pacing (#731 agentctl-paste-tail-flush): deliveries the last
    // pace already followed, and when the last one confirmed.
    let mut burst_delivered_seen = 0usize;
    let mut burst_last_confirmed: Option<Duration> = None;
    let mut target_lock: Option<TargetLock> = None;
    let mut locked_pane_id: Option<String> = None;
    let mut initial_info: Option<AgentPaneInfo> = None;
    let deadline = options.deadline.map(|limit| started.saturating_add(limit));
    // A priority drain takes its closure (see [`priority_closure`]): the
    // teaching and any dependency its target names come with it, while the
    // backlog stays pending for the normal paced path (#697
    // send-muse-while-working). Otherwise the owner's prompts go first,
    // ahead of any agent backlog (#698 chat-requests-unbatched). Delivery
    // order is applied after pacing below, because neither pass may bury a
    // barrier, and again at claim time, because selection is only a
    // snapshot.
    let pending_paths: Vec<PathBuf> = match &priority_only {
        Some(identifier) => priority_closure(&directories, identifier)?,
        None => drain_order(pending_in_queue_order(&directories)?),
    };
    // Pacing (#3131): owner directives always pass; updates and
    // blockers wait for recipient spacing from processed receipts.
    let mut pacing_held: Vec<String> = Vec::new();
    let pending_paths: Vec<PathBuf> = if !options.pace_messages {
        delivery_ordered(pending_paths)
    } else {
        let processed: Vec<serde_json::Map<String, Value>> =
            std::fs::read_dir(&directories.processed)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| load_message(&e.path()).ok())
                .collect();
        let now = unix_seconds();
        let mut judged_owner = 0_u32;
        let due_paths: Vec<PathBuf> = pending_paths
            .into_iter()
            .filter(|path| {
                let Ok(doc) = load_message(path) else {
                    return true;
                };
                let id = message_id_from_path(path).unwrap_or_default();
                let owner = pacing_owner(&id, &doc);
                let due = pacing_due(&id, &doc, &processed, now, &options, true, judged_owner);
                if owner && due {
                    judged_owner += 1;
                }
                if !due {
                    pacing_held.push(id);
                }
                due
            })
            .collect::<Vec<_>>();
        delivery_ordered(pacing_order(due_paths, options.pacing_policy))
    };
    // Prompts a working-pane batch already typed as one combined prompt.
    let mut batched: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    'message: for path_ref in &pending_paths {
        // Selection's copy, which keeps this item's place in
        // `pending_paths`; the claim judgment may move the canonical
        // copy to the other lane under it.
        let selected_path = path_ref.clone();
        let mut path = selected_path.clone();
        if batched.contains(&path) {
            continue 'message;
        }
        // Burst pacing (#731 agentctl-paste-tail-flush): after a
        // confirmed delivery, do not type the next message of the burst
        // until the harness has taken the previous one (editor empty)
        // and a minimum gap has passed. A tail of ours still sitting in
        // the editor is flushed by the pace, never typed over.
        if delivered.len() > burst_delivered_seen {
            burst_last_confirmed = Some(runtime.monotonic());
            burst_delivered_seen = delivered.len();
        }
        if let Some(last_confirmed) = burst_last_confirmed {
            match pace_burst(
                client,
                locked_pane_id.as_deref().unwrap_or_default(),
                initial_info.as_ref().and_then(|info| info.agent.as_deref()),
                runtime,
                last_confirmed,
            ) {
                Ok(Some(report)) => {
                    blocked = Some(report);
                    break 'message;
                }
                Ok(None) => burst_last_confirmed = None,
                Err(error) => {
                    blocked = Some(format!(
                        "burst pacing failed before the next delivery: {error}"
                    ));
                    break 'message;
                }
            }
        }
        if options.max_items.is_some_and(|limit| typed >= limit) {
            blocked = Some(format!(
                "the drain typed its limit of {typed} prompt(s); the rest stay pending"
            ));
            break 'message;
        }
        if deadline.is_some_and(|deadline| runtime.monotonic() >= deadline) {
            blocked = Some(format!(
                "the drain's {}s {DRAIN_DEADLINE_PASSED}",
                options.deadline.unwrap_or_default().as_secs_f64()
            ));
            break 'message;
        }
        // One prompt counts once against --max-items, however many times it is retried.
        let mut counted = false;
        let mut first_try = true;
        // Composer-unreadable re-probes already waited out for this prompt.
        let mut unreadable_retries: usize = 0;
        'retry: loop {
            // A retry starts no new attempt once the deadline has passed.
            if !std::mem::take(&mut first_try)
                && deadline.is_some_and(|deadline| runtime.monotonic() >= deadline)
            {
                blocked = Some(format!(
                    "the drain's {}s {DRAIN_DEADLINE_PASSED}",
                    options.deadline.unwrap_or_default().as_secs_f64()
                ));
                break 'message;
            }
            let mut document = match load_message(&path) {
                Ok(loaded) => loaded,
                Err(error) => {
                    let identifier = quarantine_raw(
                        &path,
                        &directories.failed,
                        "invalid_message",
                        &error.to_string(),
                    )?;
                    quarantined.push(identifier);
                    continue 'message;
                }
            };
            let filename_id = message_id_from_path(&path)?;
            // Every copy of this identifier, before the raw-slash
            // filing, the set-aside, the gate and the attempt bound:
            // a pending duplicate of work that's already typed must
            // settle or hold here, never type again, and two lanes
            // merge into the one copy this turn claims. A retirement
            // falls through to the checks below at its canonical
            // copy, so a cancel stays the escape beside a filing and
            // a typed raw slash still files possibly submitted.
            match agent_queue::queue::judge_pending_claim(&directories, &path)? {
                agent_queue::queue::PendingClaim::Alone => {}
                agent_queue::queue::PendingClaim::Clear {
                    path: canonical,
                    document: merged,
                }
                | agent_queue::queue::PendingClaim::Retired {
                    path: canonical,
                    document: merged,
                } => {
                    path = canonical;
                    document = merged;
                }
                agent_queue::queue::PendingClaim::Settled => {
                    count_reclassified(
                        &mut delivered,
                        &mut reclassified,
                        vec![filename_id.clone()],
                    );
                    continue 'message;
                }
                agent_queue::queue::PendingClaim::Held(detail) => {
                    held_duplicate.get_or_insert((filename_id.clone(), detail));
                    continue 'message;
                }
            }
            let mut attempts = match delivery_attempts(&document, &path) {
                Ok(attempts) => attempts,
                Err(error) => {
                    let identifier = quarantine_raw(
                        &path,
                        &directories.failed,
                        "invalid_message",
                        &error.to_string(),
                    )?;
                    quarantined.push(identifier);
                    continue 'message;
                }
            };
            let identifier = document
                .get("id")
                .and_then(Value::as_str)
                .map_or(filename_id.clone(), str::to_owned);
            // A raw slash item no drain may type — malformed, or already
            // carrying typing evidence — is filed before expiry or any readiness wait, so a typed
            // command is never set aside as untyped (#2838), and the prompts behind it proceed.
            if file_untypable_raw_slash(&directories, &path, &document)? {
                quarantined.push(identifier.clone());
                continue 'message;
            }
            // A cancelled or expired prompt is set aside before any wait for readiness.
            if let Some((reason, detail)) =
                set_aside_reason(&directories, &filename_id, &document, now_millis())
            {
                cancelled.push(set_aside(
                    root,
                    &directories,
                    &path,
                    document,
                    reason,
                    &detail,
                )?);
                continue 'message;
            }
            // The delivery orders, judged before any readiness wait but
            // after cancellation, as the other edition judges them: an
            // operator's word about a held orientation settles it whether
            // or not its slash has typed. The raw slash filing above keeps
            // its precedence, since a command typing may have reached must
            // file possibly-submitted rather than be relabelled untyped. A
            // held prompt isn't written back here, because its hold is a
            // fact about the queue rather than a pass it failed; the one
            // durable part, its pending-bound exemption, was stamped
            // before this drain could settle the barrier. A malformed
            // head files invalid here,
            // at its own turn, and then keeps holding the queue from
            // `failed/` until an operator requeues or cancels it.
            match delivery_order_gate(&directories, &filename_id, &document) {
                OrderGate::Eligible => {}
                OrderGate::Held(detail) => {
                    held_order
                        .get_or_insert((identifier.clone(), detail.render(ReceiptContext::Pane)));
                    continue 'message;
                }
                OrderGate::Malformed(why) => {
                    let detail = format!(
                        "invalid delivery_order: {why}; the prompt was never typed, and \
                         nothing behind it typed first"
                    );
                    file_undelivered(&directories, &path, document, &detail, "invalid_message")?;
                    quarantined.push(identifier.clone());
                    continue 'message;
                }
            }
            // A prompt whose stored text can never be typed (blank, or too large once its
            // control characters are shown) is filed in failed/ untyped, and the prompts behind
            // it are delivered in their order (#2804 agentctl-queue-undeliverable-head-blocks):
            // whether it can be typed depends on its stored text alone, so asking again could
            // never change the answer. A stranded prompt is only ever flushed, never typed.
            if !document.contains_key("stranded_at") {
                if let Some(reason) = message_text(&document).ok().and_then(|text| {
                    stored_undeliverable(
                        &text,
                        Some(identifier.as_str()),
                        Some(MAX_TYPED_PROMPT_BYTES),
                    )
                }) {
                    let detail = agent_queue::text::undeliverable(&reason.to_string());
                    file_undelivered(&directories, &path, document, &detail, "invalid_message")?;
                    quarantined.push(identifier.clone());
                    continue 'message;
                }
            }
            match attempt_bound(
                root,
                &directories,
                &path,
                &identifier,
                &document,
                attempts,
                options.max_attempts,
            )? {
                AttemptBound::Clear => {}
                AttemptBound::Filed => {
                    quarantined.push(identifier.clone());
                    continue 'message;
                }
                AttemptBound::Cancelled(cancelled_id) => {
                    cancelled.push(cancelled_id);
                    continue 'message;
                }
                AttemptBound::Blocked(detail) => {
                    blocked = Some(detail);
                    blocked_id = Some(identifier.clone());
                    // Not passed over: the prompts behind it keep their order behind it.
                    break 'message;
                }
            }
            // A pane that has not drawn a paste agentctl typed is not taking terminal input, and
            // that paste is still on its way: a new prompt pasted now would land behind or on top
            // of it. Every prompt but the stranded one waits in the queue, untyped, until the
            // pane draws input again or that paste is reported lost (#1085
            // muse-send-staged-unsubmitted). An urgent or owner prompt waits too.
            // A barrier is exempt: the only stalled paste beside one came
            // from a dead harness in another generation, and honouring it
            // here would deadlock the queue, since the barrier holds the
            // stalled item while the stalled item held the barrier.
            if !document.contains_key("stranded_at")
                && !matches!(
                    agent_queue::queue::delivery_order_for(&document, &filename_id),
                    Some(Ok(agent_queue::queue::DeliveryOrder::Barrier { .. }))
                )
            {
                if let Some((other, why)) = input_stalled_by(&directories, &identifier) {
                    // As at the attempt bound: a retirement that landed
                    // while this item was read wins over the write-back (#2022).
                    if let Some((reason, detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        if path.exists() {
                            cancelled.push(set_aside(
                                root,
                                &directories,
                                &path,
                                document,
                                reason,
                                &detail,
                            )?);
                        } else {
                            cancelled.push(identifier.clone());
                        }
                        continue 'message;
                    }
                    let detail = format!(
                        "{}: pane input stalled: queued behind message {other}, whose paste the \
                         pane has not drawn; this prompt was not typed and waits until the pane \
                         takes input again: {why}",
                        crate::submission::INPUT_STALLED_KIND
                    );
                    document.insert("delivery_state".to_owned(), json!("pending"));
                    document.insert("delivery_error".to_owned(), json!(detail.clone()));
                    document.insert("delivery_blocked_at".to_owned(), json!(unix_seconds()));
                    note_blocked(&mut document, &detail, None);
                    atomic_json(&path, &Value::Object(document))?;
                    blocked = Some(detail);
                    blocked_id = Some(other.clone());
                    // On to the next prompt, which may be the stranded one, retried in its turn.
                    continue 'message;
                }
            }

            // A slash command opens a harness menu rather than reaching the composer, so it is
            // never typed into a working pane.
            // The target-lock and readiness waits run without the queue lock
            // (#1480); the item is still pending here, so nothing is claimed
            // yet and a crash or a concurrent drain loses nothing.
            // A slash with ordinary prompts behind it gets a probe, not
            // the drain's whole wait (#3180): those prompts don't need an
            // idle pane, so they mustn't wait out its budget either. A
            // slash with nothing ordinary behind it still waits as
            // before, an `idle_only` drain passes nothing, and an owner's
            // raw prompt keeps its place among the owner's requests.
            let slash = slash_command(&document);
            let ordinary_behind = slash.is_some()
                && !options.idle_only
                && priority_only.is_none()
                && !(raw_prompt(&document) && owner_prompt(&identifier, &document))
                && pending_paths
                    .iter()
                    .position(|later| later == &selected_path)
                    .is_some_and(|at| {
                        pending_paths[at + 1..].iter().any(|later| {
                            !batched.contains(later)
                                && load_message(later).is_ok_and(|queued| ordinary_queued(&queued))
                        })
                    });
            drop(queue_lock);
            // The readiness budget the waits below have not spent yet.
            // Lock waits are not readiness, so they never eat it; the
            // drain's own deadline still ends every wait (#2640).
            let mut ready_remaining = if ordinary_behind {
                Duration::ZERO
            } else {
                options.ready_timeout
            };
            let readiness_wait = |target_lock: &mut Option<TargetLock>,
                                  locked_pane_id: &mut Option<String>,
                                  initial_info: &mut Option<AgentPaneInfo>,
                                  remaining: Duration,
                                  occupied_ending: bool|
             -> (AgentResult<AgentPaneInfo>, Duration) {
                if target_lock.is_none() {
                    match lock_resolved_target_with_runtime(client, target, lock_runtime)
                        .map_err(lock_limit)
                    {
                        Ok((lock, info)) => {
                            *target_lock = Some(lock);
                            *locked_pane_id = Some(info.pane_id.clone());
                            *initial_info = Some(info);
                        }
                        Err(error) => return (Err(error), Duration::ZERO),
                    }
                }
                let ready_timeout = deadline.map_or(remaining, |deadline| {
                    remaining.min(deadline.saturating_sub(runtime.monotonic()))
                });
                let started = runtime.monotonic();
                let outcome = wait_ready(
                    client,
                    target,
                    ready_timeout,
                    runtime,
                    locked_pane_id
                        .as_deref()
                        .expect("target lock always records its pane"),
                    initial_info.take(),
                    (
                        // #2838: a raw slash item waits for idle by its key,
                        // not only by its text's shape.
                        !document.contains_key("raw_slash")
                            && message_text(&document)
                                .is_ok_and(|text| !text.trim_start().starts_with('/'))
                            && !options.idle_only,
                        options.deliver_while_working && !options.idle_only,
                        // A stranded prompt has its own flush; any other is matched as typed.
                        // A staged slash line is never taken for this delivery's
                        // unrecorded paste and submitted (#2838).
                        (!document.contains_key("stranded_at")
                            && !document.contains_key("raw_slash"))
                        .then(|| typed_text(&document).ok())
                        .flatten()
                        .as_deref(),
                        occupied_ending,
                    ),
                );
                (outcome, runtime.monotonic().saturating_sub(started))
            };
            let readiness = loop {
                let (outcome, spent) = readiness_wait(
                    &mut target_lock,
                    &mut locked_pane_id,
                    &mut initial_info,
                    ready_remaining,
                    // A probe serving a real budget names a foreign
                    // draft occupied wherever it looks (#3412). The
                    // slash rule cutting this wait to a probe is no
                    // exception: the ending fires only on a staged
                    // pane, only a working pane holds a slash, and the
                    // loop outside would treat probe wording as a wait
                    // for its whole budget.
                    options.probe_occupied_ending,
                );
                ready_remaining = ready_remaining.saturating_sub(spent);
                let (lock, released) =
                    retake_queue_lock(&mut target_lock, locked_pane_id.as_deref())?;
                queue_lock = lock;
                if !released {
                    break outcome;
                }
                // The pane was yielded to a delivery holder and retaken
                // after delivery, so the look above is stale (#2640):
                // probe it again under both locks. A pane that is ready
                // now proceeds whatever the first look said; one that
                // is not keeps a terminal or spent first look, and
                // otherwise returns to the wait with its budget left.
                // The same ending as the primary look: a draft that
                // arrived during the yield is a draft, not busyness for
                // the loop to wait on (#3412).
                let (rechecked, spent) = readiness_wait(
                    &mut target_lock,
                    &mut locked_pane_id,
                    &mut initial_info,
                    Duration::ZERO,
                    options.probe_occupied_ending,
                );
                ready_remaining = ready_remaining.saturating_sub(spent);
                match rechecked {
                    Ok(info) => break Ok(info),
                    Err(error) => {
                        if outcome.is_err() {
                            break outcome;
                        }
                        if ready_remaining.is_zero()
                            || deadline.is_some_and(|deadline| runtime.monotonic() >= deadline)
                        {
                            break Err(error);
                        }
                        drop(queue_lock);
                    }
                }
            };
            let info = match readiness {
                Ok(info) => info,
                Err(error) => {
                    // The queue lock is already retaken above (#2640).
                    let _commit_lock = &queue_lock;
                    // Re-read the record's phase under the queue lock before
                    // writing it back (#1775 (c)): a prompt cancelled,
                    // processed or moved while this drain waited only in
                    // memory must never be recreated in inbox/ as pending.
                    if !path.exists() {
                        if let Ok(Some(agent_queue::queue::MessageState::Cancelled)) =
                            agent_queue::queue::message_state(root, &identifier)
                        {
                            cancelled.push(identifier.clone());
                        }
                        continue 'message;
                    }
                    if let Some((reason, detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        cancelled.push(set_aside(
                            root,
                            &directories,
                            &path,
                            document,
                            reason,
                            &detail,
                        )?);
                        continue 'message;
                    }
                    // A readiness wait the hard deadline cut short says so (#702
                    // send-hard-timeout): the prompt stays pending and is safe to send again.
                    let detail = if deadline.is_some_and(|deadline| runtime.monotonic() >= deadline)
                    {
                        format!(
                            "{DEADLINE_PASSED_WAITING_READY}; the prompt stays pending, safe to \
                             send again (agentctl send --deadline, or send_deadline_seconds in \
                             the registry's settings.json; default 600 s): {error}"
                        )
                    } else {
                        error.to_string()
                    };
                    document.insert("delivery_state".to_owned(), json!("pending"));
                    document.insert("delivery_error".to_owned(), json!(detail.clone()));
                    document.insert("delivery_blocked_at".to_owned(), json!(unix_seconds()));
                    // A permanent block counted over settled passes files the prompt, so
                    // the prompts behind it proceed in this drain (#2874); a busy lane
                    // never files for busyness.
                    let screen_hash = locked_pane_id
                        .as_deref()
                        .and_then(|pane| settled_screen_hash(client, pane, &detail));
                    if note_blocked(&mut document, &detail, screen_hash.as_deref()) {
                        let pane = locked_pane_id.clone().unwrap_or_default();
                        file_blocked(&directories, &path, document, &detail, &pane, attempts)?;
                        quarantined.push(identifier.clone());
                        continue 'message;
                    }
                    let detail = if slash.is_some()
                        && classify_blocked(&detail) == BlockedReason::Busy
                        && detail.contains("last status=working")
                    {
                        // Only a working pane holds this slash (#3180).
                        // The marker stands whether or not ordinary work
                        // waits behind it now, because a slash that goes
                        // stale after that work passed it is still the
                        // block the watcher has to name. A dialog, a draft
                        // or any other refusal keeps its own reason and
                        // stops the drain below, exactly as before.
                        format!(
                            "{HEAD_OF_LINE_SLASH_HELD}: slash command {identifier} ({}) \
                             waits for an idle pane; ordinary prompts behind it pass \
                             it: {detail}",
                            slash.as_deref().unwrap_or("/")
                        )
                    } else {
                        detail
                    };
                    document.insert("delivery_error".to_owned(), json!(detail.clone()));
                    note_blocked(&mut document, &detail, screen_hash.as_deref());
                    if ordinary_behind && detail.contains(HEAD_OF_LINE_SLASH_HELD) {
                        atomic_json(&path, &Value::Object(document))?;
                        held_slash.get_or_insert((identifier.clone(), detail));
                        continue 'message;
                    }
                    atomic_json(&path, &Value::Object(document))?;
                    blocked = Some(detail);
                    blocked_id = Some(identifier.clone());
                    break 'message;
                }
            };
            // While the queue lock was released, a concurrent drain may have
            // claimed or delivered this item; never claim it twice (#1480).
            // A tombstone written during the wait is now set aside by its
            // writer at once (the lock was free); report it as this drain's
            // cancellation, as a drain that held the lock would have.
            if !path.exists() {
                if let Ok(Some(agent_queue::queue::MessageState::Cancelled)) =
                    agent_queue::queue::message_state(root, &identifier)
                {
                    cancelled.push(identifier.clone());
                }
                continue 'message;
            }
            match load_message(&path) {
                Ok(reloaded) => document = reloaded,
                Err(_) => continue 'message,
            }
            // The copies again, under the retaken lock: a filing, a
            // claim or a second lane may have arrived while the lock
            // was dropped, and the decisive gate below can't see an
            // ordinary duplicate of this very prompt.
            let mut retired = false;
            match agent_queue::queue::judge_pending_claim(&directories, &path)? {
                agent_queue::queue::PendingClaim::Alone => {}
                agent_queue::queue::PendingClaim::Clear {
                    path: canonical,
                    document: merged,
                } => {
                    path = canonical;
                    document = merged;
                }
                agent_queue::queue::PendingClaim::Retired {
                    path: canonical,
                    document: merged,
                } => {
                    path = canonical;
                    document = merged;
                    retired = true;
                }
                agent_queue::queue::PendingClaim::Settled => {
                    count_reclassified(
                        &mut delivered,
                        &mut reclassified,
                        vec![filename_id.clone()],
                    );
                    continue 'message;
                }
                agent_queue::queue::PendingClaim::Held(detail) => {
                    held_duplicate.get_or_insert((filename_id.clone(), detail));
                    continue 'message;
                }
            }
            // The count comes from that same document, as at the
            // turn: the judgment above may have merged a second lane
            // whose attempts are already spent, and the bound below
            // can't judge a number this drain read before the wait.
            // A count that isn't a count quarantines the raw bytes.
            attempts = match delivery_attempts(&document, &path) {
                Ok(attempts) => attempts,
                Err(error) => {
                    let identifier = quarantine_raw(
                        &path,
                        &directories.failed,
                        "invalid_message",
                        &error.to_string(),
                    )?;
                    quarantined.push(identifier);
                    continue 'message;
                }
            };
            // The reloaded document is what would be claimed, so the raw
            // slash gate runs on it too (#2838): an edit made during the
            // readiness wait is filed, never typed on the earlier look.
            if file_untypable_raw_slash(&directories, &path, &document)? {
                quarantined.push(identifier.clone());
                continue 'message;
            }
            if retired {
                if let Some((reason, detail)) =
                    set_aside_reason(&directories, &filename_id, &document, now_millis())
                {
                    cancelled.push(set_aside(
                        root,
                        &directories,
                        &path,
                        document,
                        reason,
                        &detail,
                    )?);
                    continue 'message;
                }
            }
            // The decisive delivery-order check, under the retaken lock
            // and on the reloaded document. The lock dropped during the
            // readiness wait, so a barrier may have arrived or settled
            // meanwhile, and a concurrent drain may hold one in flight.
            match delivery_order_gate(&directories, &filename_id, &document) {
                OrderGate::Eligible => {}
                OrderGate::Held(detail) => {
                    held_order
                        .get_or_insert((identifier.clone(), detail.render(ReceiptContext::Pane)));
                    continue 'message;
                }
                OrderGate::Malformed(why) => {
                    let detail = format!(
                        "invalid delivery_order: {why}; the prompt was never typed, and \
                         nothing behind it typed first"
                    );
                    file_undelivered(&directories, &path, document, &detail, "invalid_message")?;
                    quarantined.push(identifier.clone());
                    continue 'message;
                }
            }

            // The attempt bound again, on the merged count: a copy
            // that arrived during the wait gets the answer the same
            // document standing at its turn would have got, and a
            // spent prompt never starts a batch either.
            match attempt_bound(
                root,
                &directories,
                &path,
                &identifier,
                &document,
                attempts,
                options.max_attempts,
            )? {
                AttemptBound::Clear => {}
                AttemptBound::Filed => {
                    quarantined.push(identifier.clone());
                    continue 'message;
                }
                AttemptBound::Cancelled(cancelled_id) => {
                    cancelled.push(cancelled_id);
                    continue 'message;
                }
                AttemptBound::Blocked(detail) => {
                    blocked = Some(detail);
                    blocked_id = Some(identifier.clone());
                    // Not passed over: the prompts behind it keep their order behind it.
                    break 'message;
                }
            }

            // With the internal batch_working_backlog option (off by default, #698
            // chat-requests-unbatched), backlog into a working pane is typed as one combined
            // prompt, not a burst of separate steers (#697 send-muse-while-working): every
            // prompt a drain would type into this working pane, oldest first, up to
            // BATCH_MAX, with each stored text (and its sender header) intact. Owner
            // prompts, slash commands, set-aside prompts and prompts out of attempts end the
            // batch and keep their own path; an owner prompt never starts one either. A
            // drain with an explicit --max-items, and an urgent priority drain, never batch.
            if options.batch_working_backlog
                && info.status == "working"
                && !document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                && !document.contains_key("stranded_at")
                && !document.contains_key("raw_slash")
                && !raw_prompt(&document)
                && !owner_prompt(&identifier, &document)
                && priority_only.is_none()
                && options.max_items.is_none()
                && message_text(&document).is_ok_and(|text| !text.trim_start().starts_with('/'))
            {
                type BatchMember = (PathBuf, Map<String, Value>, u64, String, String);
                let mut members: Vec<BatchMember> = vec![(
                    path.clone(),
                    document.clone(),
                    attempts,
                    identifier.clone(),
                    filename_id.clone(),
                )];
                if let Some(position) = pending_paths.iter().position(|p| p == &selected_path) {
                    for candidate in &pending_paths[position + 1..] {
                        if members.len() >= BATCH_MAX || batched.contains(candidate) {
                            break;
                        }
                        let Ok(candidate_document) = load_message(candidate) else {
                            break;
                        };
                        let Ok(candidate_attempts) =
                            delivery_attempts(&candidate_document, candidate)
                        else {
                            break;
                        };
                        let Ok(candidate_filename) = message_id_from_path(candidate) else {
                            break;
                        };
                        let candidate_id = candidate_document
                            .get("id")
                            .and_then(Value::as_str)
                            .map_or(candidate_filename.clone(), str::to_owned);
                        // A candidate with any other copy or a tombstone
                        // ends the batch too: its own turn judges the
                        // set, where a combined claim would type past a
                        // filing or a second lane. A prompt the drain
                        // would file as undeliverable does the same, so
                        // it never refuses the combined prompt (#2804).
                        if agent_queue::queue::other_copy_or_tombstone(
                            &directories,
                            &candidate_filename,
                            candidate,
                        ) || candidate_attempts >= options.max_attempts
                            || message_text(&candidate_document).is_ok_and(|text| {
                                stored_undeliverable(
                                    &text,
                                    Some(candidate_id.as_str()),
                                    Some(MAX_TYPED_PROMPT_BYTES),
                                )
                                .is_some()
                            })
                            || candidate_document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                            || matches!(
                                delivery_order_gate(
                                    &directories,
                                    &candidate_filename,
                                    &candidate_document,
                                ),
                                OrderGate::Held(_) | OrderGate::Malformed(_)
                            )
                            || candidate_document.contains_key("stranded_at")
                            || candidate_document.contains_key("raw_slash")
                            || raw_prompt(&candidate_document)
                            || owner_prompt(&candidate_id, &candidate_document)
                            || set_aside_reason(
                                &directories,
                                &candidate_filename,
                                &candidate_document,
                                now_millis(),
                            )
                            .is_some()
                            || !message_text(&candidate_document)
                                .is_ok_and(|text| !text.trim_start().starts_with('/'))
                        {
                            break;
                        }
                        members.push((
                            candidate.clone(),
                            candidate_document,
                            candidate_attempts,
                            candidate_id,
                            candidate_filename,
                        ));
                    }
                }
                if members.len() >= 2 {
                    // Move every member behind the inflight barrier before typing.
                    let mut staged: Vec<(BatchMember, PathBuf)> = Vec::new();
                    let mut setup_error: Option<AgentError> = None;
                    for member in members {
                        let inflight = directories
                            .inflight
                            .join(member.0.file_name().expect("validated queued filename"));
                        if let Err(error) = transition(&member.0, &inflight) {
                            setup_error = Some(error.into());
                            break;
                        }
                        staged.push((member, inflight));
                    }
                    if let Some(error) = setup_error {
                        for (member, inflight) in staged {
                            let _ = transition(&inflight, &member.0);
                        }
                        return Err(error);
                    }
                    // Hold every member's claim lock while the queue lock is
                    // released for typing (#1480).
                    let mut _claim_guards = Vec::new();
                    for (_, inflight) in &staged {
                        let filename = inflight
                            .file_name()
                            .expect("inflight path has a file name")
                            .to_owned();
                        if let Some(guard) =
                            agent_queue::queue::take_claim_lock(&directories, &filename)?
                        {
                            _claim_guards.push(guard);
                        }
                    }
                    let mut active: Vec<(BatchMember, PathBuf)> = Vec::new();
                    for (member, inflight) in staged {
                        if let Some((reason, detail)) =
                            set_aside_reason(&directories, &member.4, &member.1, now_millis())
                        {
                            let mut document = member.1.clone();
                            cancelled.push(set_aside(
                                root,
                                &directories,
                                &inflight,
                                std::mem::take(&mut document),
                                reason,
                                &detail,
                            )?);
                            // Its inbox path is gone; never revisit it as a prompt.
                            batched.insert(member.0.clone());
                            continue;
                        }
                        active.push((member, inflight));
                    }
                    if active.len() >= 2 || (active.len() == 1 && info.status == "working") {
                        if !std::mem::replace(&mut counted, true) {
                            typed += 1;
                        }
                        let mut texts: Vec<String> = Vec::new();
                        let mut documents: Vec<Map<String, Value>> = Vec::new();
                        // One time for every member: they are typed as one prompt, and a draft
                        // left unsent is told for theirs by the time they share (#720
                        // agentctl-muse-stale-draft).
                        let batch_at = unix_seconds();
                        for (member, inflight) in &active {
                            let mut document = member.1.clone();
                            document.insert("possibly_submitted".to_owned(), Value::Bool(true));
                            // A past filing's recipient change never poisons this
                            // attempt, including one an older requeue left on the
                            // item (#1596).
                            document.remove("recipient_changed");
                            document.insert("delivery_state".to_owned(), json!("inflight"));
                            document.insert("inflight_at".to_owned(), json!(batch_at));
                            document.insert("paste_tracking".to_owned(), Value::Bool(true));
                            let lane = if member.0.starts_with(&directories.inbox_v2) {
                                "inbox.v2"
                            } else {
                                "inbox"
                            };
                            document.insert("inflight_from".to_owned(), json!(lane));
                            document.remove("paste_started_at");
                            atomic_json(inflight, &Value::Object(document.clone()))?;
                            texts.push(typed_text(&document)?);
                            documents.push(document);
                        }
                        let combined = if texts.len() == 1 {
                            texts.remove(0)
                        } else {
                            format!("{} queued messages:\n\n{}", texts.len(), texts.join("\n\n"))
                        };
                        // What is typed, on every member, so a draft Muse leaves unsent can be
                        // told for agentctl's own (#720 agentctl-muse-stale-draft).
                        for (index, (_, inflight)) in active.iter().enumerate() {
                            let document = &mut documents[index];
                            if document.get("text").and_then(Value::as_str)
                                != Some(combined.as_str())
                            {
                                document.insert("typed_as".to_owned(), json!(combined));
                                atomic_json(inflight, &Value::Object(document.clone()))?;
                            }
                        }
                        // The pre-typing transcript evidence for the combined
                        // prompt, on every member (#2874/#2875).
                        let batch_baseline = capture_transcript_baseline(client, &info, &combined);
                        for (index, (_, inflight)) in active.iter().enumerate() {
                            let document = &mut documents[index];
                            document.insert(
                                "transcript_baseline".to_owned(),
                                batch_baseline.to_value(),
                            );
                            atomic_json(inflight, &Value::Object(document.clone()))?;
                        }
                        let followup_key = crate::harness_tui::followup_tui(info.agent.as_deref())
                            .map(|adapter| adapter.working_submit_key());
                        let withdrawing = WithdrawingRuntime {
                            inner: typing_runtime,
                            followup_key,
                        };
                        let batch_tracking = BatchTrackingRuntime {
                            inner: &withdrawing,
                            inflight_paths: active.iter().map(|(_, p)| p.clone()).collect(),
                            paste_label: std::cell::RefCell::new(None),
                            written: std::cell::RefCell::new(Map::new()),
                            typed: std::cell::Cell::new(false),
                        };
                        let batch_runtime: &dyn AgentRuntime = &batch_tracking;
                        // Returns the members filed at the blocked-pass bound (#2874), as
                        // (id, pending path) pairs for the caller's bookkeeping.
                        let revert =
                            |active: &[(BatchMember, PathBuf)],
                             documents: &mut [Map<String, Value>],
                             detail: &str,
                             delivered: &mut Vec<String>|
                             -> AgentResult<Vec<(String, PathBuf)>> {
                                let _ = delivered;
                                let mut filed = Vec::new();
                                let screen_hash =
                                    settled_screen_hash(client, &info.pane_id, detail);
                                for (index, (member, inflight)) in active.iter().enumerate() {
                                    let document = &mut documents[index];
                                    // A member retired while the batch typed is
                                    // set aside from inflight, never returned to
                                    // its inbox lane as pending (#2022).
                                    if let Some((reason, aside_detail)) = set_aside_reason(
                                        &directories,
                                        &member.4,
                                        document,
                                        now_millis(),
                                    ) {
                                        let document = document.clone();
                                        set_aside(
                                            root,
                                            &directories,
                                            inflight,
                                            document,
                                            reason,
                                            &aside_detail,
                                        )?;
                                        continue;
                                    }
                                    // A permanent refusal counted over settled passes files
                                    // the member, as a single prompt is filed (#2874).
                                    if !document.contains_key("stranded_at")
                                        && note_blocked(document, detail, screen_hash.as_deref())
                                    {
                                        let document = document.clone();
                                        file_blocked(
                                            &directories,
                                            inflight,
                                            document,
                                            detail,
                                            &info.pane_id,
                                            member.2,
                                        )?;
                                        filed.push((member.3.clone(), member.0.clone()));
                                        continue;
                                    }
                                    document.remove("possibly_submitted");
                                    if !document.contains_key("stranded_at") {
                                        document.remove("typed_as");
                                    }
                                    document.remove("inflight_at");
                                    document.remove("paste_tracking");
                                    document.remove("inflight_from");
                                    document.remove("paste_started_at");
                                    document.remove("delivery_claimed_at");
                                    document.insert("delivery_state".to_owned(), json!("pending"));
                                    document.insert("delivery_error".to_owned(), json!(detail));
                                    document.insert(
                                        "delivery_blocked_at".to_owned(),
                                        json!(unix_seconds()),
                                    );
                                    atomic_json(inflight, &Value::Object(document.clone()))?;
                                    transition(inflight, &member.0)?;
                                }
                                Ok(filed)
                            };
                        // Typing runs without the queue lock (#1480); the
                        // members are claimed in `inflight/` under fresh claims.
                        drop(queue_lock);
                        typing_started.set(true);
                        let outcome = deliver_one(
                            client,
                            &info,
                            &combined,
                            options.working_timeout,
                            batch_runtime,
                        );
                        // Never waited for under the pane (#2640): a holder
                        // waiting for this pane gets it first, the claims
                        // keep the typed members this drain's, and the
                        // exact pane is retaken for the verdict reads.
                        queue_lock =
                            retake_queue_lock(&mut target_lock, locked_pane_id.as_deref())?.0;
                        typing_started.set(false);
                        // A paste that may have been typed keeps the placeholder it was drawn as.
                        if !matches!(
                            outcome,
                            Ok(Delivered::NotStaged(_) | Delivered::Misrouted(_))
                        ) {
                            if let Some(label) = batch_tracking.paste_label.borrow_mut().take() {
                                for document in &mut documents {
                                    document.insert("paste_label".to_owned(), json!(label));
                                }
                            }
                        }
                        // As for a single prompt: the harness transcript has
                        // the last word before the batch is filed failed
                        // (#1882 agentctl-false-failed-deliveries), a probable
                        // misroute included (#2875): a busy target that took
                        // the prompt proves it here, whatever the screens
                        // suggested.
                        let outcome = match outcome {
                            Err(failed) => {
                                let proof = documents.first().and_then(|first| {
                                    delivery_proof(
                                        client,
                                        &info,
                                        &combined,
                                        first,
                                        runtime,
                                        failed.probable_misroute || failed.recipient_changed,
                                    )
                                });
                                match proof {
                                    Some(proof) => {
                                        for document in &mut documents {
                                            document.insert(
                                                "transcript_proof".to_owned(),
                                                json!(proof),
                                            );
                                            document.remove("possibly_submitted");
                                        }
                                        Ok(Delivered::Confirmed {
                                            verified: true,
                                            evidence: Some(proof),
                                            queued: true,
                                        })
                                    }
                                    None => Err(failed),
                                }
                            }
                            other => other,
                        };
                        match outcome {
                            Ok(Delivered::Confirmed {
                                verified,
                                evidence,
                                queued,
                            }) => {
                                // One positive transcript look for the
                                // combined prompt, as for a single one
                                // (#3160 delivered-transcript-proof): a hit
                                // proves every member it carried, and a miss
                                // leaves the screen verdict standing.
                                if !documents
                                    .iter()
                                    .any(|document| document.contains_key("transcript_proof"))
                                {
                                    if let Some(proof) = documents.first().and_then(|first| {
                                        transcript_delivery_proof(
                                            client, &info, &combined, first, runtime,
                                        )
                                    }) {
                                        for document in &mut documents {
                                            document.insert(
                                                "transcript_proof".to_owned(),
                                                json!(proof),
                                            );
                                        }
                                    }
                                }
                                for (index, (member, inflight)) in active.iter().enumerate() {
                                    if verified {
                                        runtime.prompt_printed(&member.3);
                                    }
                                    let document = &mut documents[index];
                                    strip_paste_stamps(document);
                                    record_verified_submission(document, verified);
                                    record_delivery_proof(document, verified, evidence.as_deref());
                                    document.insert(
                                        "delivery_state".to_owned(),
                                        json!(if queued { "queued" } else { "processed" }),
                                    );
                                    document
                                        .insert("confirmed_at".to_owned(), json!(unix_seconds()));
                                    document
                                        .insert("delivery_pane".to_owned(), json!(info.pane_id));
                                    atomic_json(inflight, &Value::Object(document.clone()))?;
                                    agent_queue::queue::transition_into_processed(
                                        &directories,
                                        inflight,
                                    )?;
                                    delivered.push(member.3.clone());
                                    batched.insert(member.0.clone());
                                }
                            }
                            Ok(Delivered::NotStaged(detail)) => {
                                // A stranded combined prompt: every member keeps it as the text
                                // the next passes flush, one member at a time.
                                if crate::unknown_harness::is_stranded_prompt(&detail) {
                                    for (index, (member, _)) in active.iter().enumerate() {
                                        note_stranded(
                                            &mut documents[index],
                                            &member.3,
                                            &combined,
                                            &detail,
                                        );
                                    }
                                }
                                let filed =
                                    revert(&active, &mut documents, &detail, &mut delivered)?;
                                let all_filed = filed.len() == active.len();
                                for (filed_id, filed_path) in filed {
                                    quarantined.push(filed_id);
                                    batched.insert(filed_path);
                                }
                                if all_filed {
                                    // Every member was filed at the blocked-pass bound:
                                    // the prompts behind the batch proceed (#2874).
                                    break 'retry;
                                }
                                blocked = Some(detail);
                                blocked_id = Some(identifier.clone());
                                // As a single prompt that never reached the composer:
                                // stop this drain instead of retrying every later
                                // prompt against the same unready pane.
                                break 'message;
                            }
                            Ok(Delivered::Misrouted(detail)) => {
                                // Mirror the single-prompt path: count the misroute
                                // on every member, return unexhausted members to
                                // pending, and quarantine any member that has now
                                // misrouted MAX_MISROUTES times, so a pane that
                                // keeps taking the combined paste into the wrong
                                // program does not receive it on every drain. The
                                // transcript has the last word before a member is
                                // filed (#2875): one proof for the combined prompt
                                // delivers every member it carried.
                                let batch_proof = documents.first().and_then(|first| {
                                    delivery_proof(client, &info, &combined, first, runtime, true)
                                });
                                for (index, (member, inflight)) in active.iter().enumerate() {
                                    let document = &mut documents[index];
                                    let mut misroutes = document
                                        .get("misroutes")
                                        .and_then(Value::as_array)
                                        .cloned()
                                        .unwrap_or_default();
                                    misroutes.push(json!({"at": unix_seconds(), "error": detail}));
                                    let exhausted = misroutes.len() >= MAX_MISROUTES;
                                    document
                                        .insert("misroutes".to_owned(), Value::Array(misroutes));
                                    if exhausted && batch_proof.is_some() {
                                        let proof = batch_proof.clone().expect("checked");
                                        document
                                            .insert("transcript_proof".to_owned(), json!(proof));
                                        document.remove("possibly_submitted");
                                        strip_paste_stamps(document);
                                        record_verified_submission(document, true);
                                        record_delivery_proof(document, true, None);
                                        document
                                            .insert("delivery_state".to_owned(), json!("queued"));
                                        document.insert(
                                            "confirmed_at".to_owned(),
                                            json!(unix_seconds()),
                                        );
                                        document.insert(
                                            "delivery_pane".to_owned(),
                                            json!(info.pane_id),
                                        );
                                        atomic_json(inflight, &Value::Object(document.clone()))?;
                                        agent_queue::queue::transition_into_processed(
                                            &directories,
                                            inflight,
                                        )?;
                                        runtime.prompt_printed(&member.3);
                                        delivered.push(member.3.clone());
                                        batched.insert(member.0.clone());
                                    } else if exhausted {
                                        let attempts = member.2.saturating_add(1);
                                        document.insert(
                                            "delivery_attempts".to_owned(),
                                            json!(attempts),
                                        );
                                        document.insert(
                                            "tui_delivery_attempts".to_owned(),
                                            json!(attempts),
                                        );
                                        document.insert("delivery_error".to_owned(), json!(detail));
                                        document.insert(
                                            "probable_misroute".to_owned(),
                                            Value::Bool(true),
                                        );
                                        document.insert(
                                            "delivery_failed_at".to_owned(),
                                            json!(unix_seconds()),
                                        );
                                        misrouted_reach(&info.pane_id, &detail)
                                            .record(document, &info.pane_id);
                                        strip_paste_stamps(document);
                                        atomic_json(inflight, &Value::Object(document.clone()))?;
                                        let failed_path =
                                            agent_queue::queue::transition_into_failed(
                                                &directories,
                                                inflight,
                                            )?;
                                        failed_metadata(
                                            &failed_path,
                                            "possibly_submitted",
                                            &detail,
                                        )?;
                                        quarantined.push(member.3.clone());
                                        batched.insert(member.0.clone());
                                    } else if let Some((reason, aside_detail)) =
                                        // A member retired while the batch typed
                                        // is set aside, never returned pending (#2022).
                                        set_aside_reason(
                                                &directories,
                                                &member.4,
                                                document,
                                                now_millis(),
                                            )
                                    {
                                        set_aside(
                                            root,
                                            &directories,
                                            inflight,
                                            document.clone(),
                                            reason,
                                            &aside_detail,
                                        )?;
                                        cancelled.push(member.3.clone());
                                    } else {
                                        document.remove("possibly_submitted");
                                        document.remove("typed_as");
                                        document.remove("inflight_at");
                                        document.remove("paste_tracking");
                                        document.remove("inflight_from");
                                        document.remove("paste_started_at");
                                        document.remove("delivery_claimed_at");
                                        document
                                            .insert("delivery_state".to_owned(), json!("pending"));
                                        document.insert("delivery_error".to_owned(), json!(detail));
                                        atomic_json(inflight, &Value::Object(document.clone()))?;
                                        transition(inflight, &member.0)?;
                                    }
                                }
                                blocked = Some(detail);
                                blocked_id = Some(identifier.clone());
                                break 'message;
                            }
                            Err(Undelivered {
                                error,
                                probable_misroute,
                                recipient_changed,
                            }) => {
                                let detail = error.to_string();
                                // One answer for the combined prompt, as every member was
                                // typed in it (#2875).
                                let typing_began = batch_tracking.typed_anything() == Some(true)
                                    || active.iter().any(|(_, inflight)| {
                                        load_message(inflight)
                                            .is_ok_and(|item| item.contains_key("paste_started_at"))
                                    });
                                let reach = reached_pane(
                                    client,
                                    &info,
                                    &combined,
                                    &DeliveryEvidence {
                                        written: &batch_tracking.written.borrow(),
                                        typing_began,
                                        baseline: Some(&batch_baseline),
                                    },
                                    &detail,
                                    probable_misroute,
                                    recipient_changed,
                                );
                                for (index, (member, inflight)) in active.iter().enumerate() {
                                    let document = &mut documents[index];
                                    reach.record(document, &info.pane_id);
                                    let attempts = member.2.saturating_add(1);
                                    document
                                        .insert("delivery_attempts".to_owned(), json!(attempts));
                                    document.insert(
                                        "tui_delivery_attempts".to_owned(),
                                        json!(attempts),
                                    );
                                    document.insert("delivery_error".to_owned(), json!(detail));
                                    document
                                        .insert("possibly_submitted".to_owned(), Value::Bool(true));
                                    if probable_misroute {
                                        document.insert(
                                            "probable_misroute".to_owned(),
                                            Value::Bool(true),
                                        );
                                    }
                                    if recipient_changed {
                                        document.insert(
                                            "recipient_changed".to_owned(),
                                            Value::Bool(true),
                                        );
                                    }
                                    document.insert(
                                        "delivery_failed_at".to_owned(),
                                        json!(unix_seconds()),
                                    );
                                    strip_paste_stamps(document);
                                    atomic_json(inflight, &Value::Object(document.clone()))?;
                                    let failed_path = agent_queue::queue::transition_into_failed(
                                        &directories,
                                        inflight,
                                    )?;
                                    failed_metadata(&failed_path, "possibly_submitted", &detail)?;
                                    quarantined.push(member.3.clone());
                                    batched.insert(member.0.clone());
                                }
                            }
                        }
                        for (_, inflight) in &active {
                            agent_queue::queue::remove_claim_lock(
                                &directories,
                                inflight.file_name().expect("inflight path has a file name"),
                            );
                        }
                        break 'retry;
                    }
                    // Every batch member was set aside untyped: move to the next prompt.
                    break 'retry;
                }
            }

            let inflight_path = directories.inflight.join(path.file_name().ok_or_else(|| {
                AgentError::delivery(format!(
                    "queued message has no filename: {}",
                    path.display()
                ))
            })?);
            transition(&path, &inflight_path)?;
            // Hold this item's claim lock while the queue lock is released
            // (#1480): recovery by a concurrent drain leaves a live claim
            // alone, and the flock dies with this drain if it dies.
            let claim_filename = inflight_path
                .file_name()
                .expect("inflight path has a file name")
                .to_owned();
            let _claim_guard =
                match agent_queue::queue::take_claim_lock(&directories, &claim_filename)? {
                    Some(guard) => guard,
                    None => {
                        let _ = transition(&inflight_path, &path);
                        continue 'message;
                    }
                };
            // The last look before typing comes after the move, so a tombstone written while
            // the prompt was still pending is always seen.
            if let Some((reason, detail)) =
                set_aside_reason(&directories, &filename_id, &document, now_millis())
            {
                cancelled.push(set_aside(
                    root,
                    &directories,
                    &inflight_path,
                    document,
                    reason,
                    &detail,
                )?);
                continue 'message;
            }
            if !std::mem::replace(&mut counted, true) {
                typed += 1;
            }
            document.insert("possibly_submitted".to_owned(), Value::Bool(true));
            // A past filing's recipient change never poisons this attempt,
            // including one an older requeue left on the item (#1596).
            document.remove("recipient_changed");
            document.insert("delivery_state".to_owned(), json!("inflight"));
            document.insert("inflight_at".to_owned(), json!(unix_seconds()));
            // Paste tracking: `paste_started_at` is stamped just before the
            // first terminal input, so recovery can tell an item this drain
            // provably never typed (return it to its origin lane) from one
            // it may have typed (quarantine). See `queue::recover_inflight`.
            document.insert("paste_tracking".to_owned(), Value::Bool(true));
            let origin_lane = if path.starts_with(&directories.inbox_v2) {
                "inbox.v2"
            } else {
                "inbox"
            };
            document.insert("inflight_from".to_owned(), json!(origin_lane));
            document.remove("paste_started_at");
            // What is typed, when that is not the queued text (a chat prompt's opening is
            // retimed as it is typed), so a draft Muse leaves unsent can be told for agentctl's
            // own (#720 agentctl-muse-stale-draft).
            // A prompt an earlier pass left stranded at the bottom of a TUI's screen is flushed
            // with Enter, never typed again; what it was typed as stays its text (#850
            // unknown-harness-mode).
            let stranded = document.contains_key("stranded_at");
            let typed = match document
                .get("typed_as")
                .and_then(Value::as_str)
                .filter(|_| stranded)
            {
                Some(text) => text.to_owned(),
                None => typed_text(&document)?,
            };
            if !stranded {
                if document.get("text").and_then(Value::as_str) == Some(typed.as_str()) {
                    document.remove("typed_as");
                } else {
                    document.insert("typed_as".to_owned(), json!(typed));
                }
            }
            // The pre-typing transcript evidence, recorded with the barrier:
            // only a copy above the composer beyond this baseline proves this
            // delivery was taken (#2874/#2875).
            document.insert(
                "transcript_baseline".to_owned(),
                capture_transcript_baseline(client, &info, &typed).to_value(),
            );
            atomic_json(&inflight_path, &Value::Object(document.clone()))?;

            // Typing into a working pane relies on the agent to queue the prompt; one it never
            // accepts is taken back out of the composer so that it stays safely pending. So is a
            // prompt whose sender asked for that, wherever it is typed. A caller that opted in
            // to deliver-while-working keeps that opt-in even when the pane did not yet read
            // `working` at this moment: submitting a recovered draft starts a turn during
            // typing itself, and the new prompt must queue behind it rather than wait for a
            // later pass that may never see the pane idle (#804).
            let followup_key = if info.status == "working" || options.deliver_while_working {
                crate::harness_tui::followup_tui(info.agent.as_deref())
                    .map(|adapter| adapter.working_submit_key())
            } else {
                None
            };
            let withdrawing = WithdrawingRuntime {
                inner: typing_runtime,
                followup_key,
            };
            let chosen_runtime: &dyn AgentRuntime =
                if followup_key.is_some() || typing_runtime.withdraws_unaccepted(&identifier) {
                    &withdrawing
                } else {
                    typing_runtime
                };
            let tracking = PasteTrackingRuntime {
                inner: chosen_runtime,
                inflight_path: inflight_path.clone(),
                document: std::cell::RefCell::new(document.clone()),
                paste_label: std::cell::RefCell::new(None),
                stranded,
                working_timeout: Some(options.working_timeout),
            };
            let delivery_runtime: &dyn AgentRuntime = &tracking;
            // Typing runs without the queue lock (#1480); the item is claimed
            // in `inflight/` under its claim lock.
            drop(queue_lock);
            typing_started.set(true);
            let outcome = deliver_one(
                client,
                &info,
                &typed,
                options.working_timeout,
                delivery_runtime,
            );
            // Never waited for under the pane (#2640), as the batch
            // commit above: typing_started still holds across both
            // waits, so a lock bound spent here is possibly submitted,
            // never pending.
            queue_lock = retake_queue_lock(&mut target_lock, locked_pane_id.as_deref())?.0;
            typing_started.set(false);
            // A paste that may have been typed keeps the placeholder it was drawn as.
            if !matches!(
                outcome,
                Ok(Delivered::NotStaged(_) | Delivered::Misrouted(_))
            ) {
                if let Some(label) = tracking.paste_label.borrow_mut().take() {
                    document.insert("paste_label".to_owned(), json!(label));
                }
            }
            // Screen verification gave up after typing may have begun: before
            // the prompt is filed failed, the harness's own transcript has the
            // last word (#1882 agentctl-false-failed-deliveries), for a
            // probable misroute too (#2875 agentctl-misroute-quarantine-busy-target):
            // a busy target that took the prompt proves it here, whatever a
            // peer pane suggested. A prompt it records as an accepted user
            // turn was delivered; it is never typed again.
            let outcome = match outcome {
                Err(failed) => match delivery_proof(
                    client,
                    &info,
                    &typed,
                    &document,
                    runtime,
                    failed.probable_misroute || failed.recipient_changed,
                ) {
                    Some(proof) => {
                        document.insert("transcript_proof".to_owned(), json!(proof));
                        document.remove("possibly_submitted");
                        Ok(Delivered::Confirmed {
                            verified: true,
                            evidence: Some(proof),
                            queued: true,
                        })
                    }
                    None => Err(failed),
                },
                other => other,
            };
            match outcome {
                // A transport refused the text itself before typing anything (#2804): the same
                // text is refused every time, so it is filed in failed/ and the prompts behind it
                // go on, unless a retirement landed meanwhile.
                Ok(Delivered::NotStaged(detail))
                    if agent_queue::text::is_undeliverable(&detail) =>
                {
                    if let Some((reason, aside_detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        cancelled.push(set_aside(
                            root,
                            &directories,
                            &inflight_path,
                            document,
                            reason,
                            &aside_detail,
                        )?);
                        break 'retry;
                    }
                    file_undelivered(
                        &directories,
                        &inflight_path,
                        document,
                        &detail,
                        "invalid_message",
                    )?;
                    quarantined.push(identifier.clone());
                }
                Ok(Delivered::NotStaged(detail)) => {
                    // #2838: a slash command typing may have reached is
                    // filed possibly submitted at once, whatever this pass
                    // called it — stranded, a lost paste, taken back out of
                    // the composer, or only stamped. It keeps no pending
                    // pass that could flush or type it again, and an
                    // refusal with no confirmed write (the pre-input
                    // `paste_started_at` stamp alone, say, when the guarded
                    // first effect was refused) stays pending.
                    if document.contains_key("raw_slash")
                        && (confirmed_typing_evidence(&tracking.document.borrow())
                            || crate::unknown_harness::is_stranded_prompt(&detail)
                            || crate::submission::is_input_stalled(&detail)
                            || crate::submission::is_late_paste_lost(&detail))
                    {
                        for key in TYPING_EVIDENCE_KEYS {
                            if let Some(stamp) = tracking.document.borrow().get(key).cloned() {
                                document.entry(key.to_owned()).or_insert(stamp);
                            }
                        }
                        document.insert("typing_began".to_owned(), Value::Bool(true));
                        let detail = format!(
                            "{detail}; a raw slash command typing may have reached is never \
                             typed or flushed again (#2838)"
                        );
                        file_undelivered(
                            &directories,
                            &inflight_path,
                            document,
                            &detail,
                            "possibly_submitted",
                        )?;
                        quarantined.push(identifier.clone());
                        break 'retry;
                    }
                    // A cancel that landed while typing wins over the
                    // write-back (#1775 (c)): nothing was typed, so the record
                    // is set aside from inflight, never returned to inbox/.
                    if let Some((reason, aside_detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        cancelled.push(set_aside(
                            root,
                            &directories,
                            &inflight_path,
                            document,
                            reason,
                            &aside_detail,
                        )?);
                        break 'retry;
                    }
                    // Nothing reached the composer: undo the at-most-once barrier so the
                    // prompt stays pending. A crash before the rename still quarantines it.
                    // A stranded prompt also stays pending, keeping the text it was typed as
                    // for the next pass to flush.
                    document.remove("possibly_submitted");
                    let paste_lost = crate::submission::is_late_paste_lost(&detail);
                    if crate::unknown_harness::is_stranded_prompt(&detail) || paste_lost {
                        // A lost paste is never typed again either (#884 item 4): it
                        // stays stranded, flushed with Enter only if it ever shows.
                        note_stranded(&mut document, &identifier, &typed, &detail);
                    } else if !stranded {
                        document.remove("typed_as");
                    }
                    if paste_lost
                        && document
                            .get("stranded_passes")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                            >= MAX_LOST_PASTE_PASSES
                    {
                        // The bound is reached — but the transcript proof
                        // has the last word before the paste is filed failed
                        // (#1882 agentctl-false-failed-deliveries): a prompt
                        // it records as taken was delivered, never lost.
                        if let Some(proof) =
                            delivery_proof(client, &info, &typed, &document, runtime, false)
                        {
                            document.insert("transcript_proof".to_owned(), json!(proof));
                            document.remove("possibly_submitted");
                            strip_paste_stamps(&mut document);
                            record_verified_submission(&mut document, true);
                            record_delivery_proof(&mut document, true, None);
                            document.insert("delivery_state".to_owned(), json!("queued"));
                            document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
                            document.insert("delivery_pane".to_owned(), json!(info.pane_id));
                            atomic_json(&inflight_path, &Value::Object(document))?;
                            agent_queue::queue::transition_into_processed(
                                &directories,
                                &inflight_path,
                            )?;
                            runtime.prompt_printed(&identifier);
                            delivered.push(identifier.clone());
                            break 'retry;
                        }
                        // The paste is reported possibly
                        // submitted, never retyped, and later inbox items are
                        // not held behind it.
                        document.insert("possibly_submitted".to_owned(), Value::Bool(true));
                        document.insert("delivery_error".to_owned(), json!(detail.clone()));
                        document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
                        lost_paste_reach(
                            client,
                            &info,
                            &typed,
                            TranscriptBaseline::from_document(&document).as_ref(),
                        )
                        .record(&mut document, &info.pane_id);
                        strip_paste_stamps(&mut document);
                        atomic_json(&inflight_path, &Value::Object(document))?;
                        let failed_path = agent_queue::queue::transition_into_failed(
                            &directories,
                            &inflight_path,
                        )?;
                        failed_metadata(&failed_path, "possibly_submitted", &detail)?;
                        quarantined.push(identifier.clone());
                        break 'retry;
                    }
                    // A retirement that landed while this prompt typed is
                    // set aside from inflight, never returned pending (#2022).
                    if let Some((reason, aside_detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        cancelled.push(set_aside(
                            root,
                            &directories,
                            &inflight_path,
                            document,
                            reason,
                            &aside_detail,
                        )?);
                        break 'retry;
                    }
                    // A permanent refusal counted over settled passes files the prompt
                    // failed, so its followers proceed in this drain (#2874); a stranded
                    // or lost paste keeps its own accounting and is never counted here.
                    if !stranded && !paste_lost {
                        let screen_hash = settled_screen_hash(client, &info.pane_id, &detail);
                        if note_blocked(&mut document, &detail, screen_hash.as_deref()) {
                            file_blocked(
                                &directories,
                                &inflight_path,
                                document,
                                &detail,
                                &info.pane_id,
                                attempts,
                            )?;
                            quarantined.push(identifier.clone());
                            break 'retry;
                        }
                    }
                    document.remove("inflight_at");
                    document.remove("paste_tracking");
                    document.remove("inflight_from");
                    document.remove("paste_started_at");
                    document.remove("delivery_claimed_at");
                    document.insert("delivery_state".to_owned(), json!("pending"));
                    document.insert("delivery_error".to_owned(), json!(detail.clone()));
                    document.insert("delivery_blocked_at".to_owned(), json!(unix_seconds()));
                    atomic_json(&inflight_path, &Value::Object(document))?;
                    transition(&inflight_path, &path)?;
                    if paste_lost {
                        // The composer is empty (the paste is lost, not staged),
                        // so later inbox items can still be delivered in this
                        // pass; this item stays pending, never retyped.
                        blocked = Some(detail);
                        blocked_id = Some(identifier.clone());
                        break 'retry;
                    }
                    // An unreadable composer typed nothing, so probe it again
                    // after a bounded backoff within this drain (see
                    // COMPOSER_RETRY_DELAYS) instead of waiting for a later
                    // drain. The prompt is back in its inbox lane, so the
                    // retry re-runs the whole readiness + inflight flow and
                    // still delivers exactly once. Anything else, a cancelled
                    // runtime, an elapsed deadline, or the attempt budget
                    // keeps the prompt pending as before.
                    if !options.defer_composer_backoff
                        && crate::submission::is_composer_unreadable(&detail)
                        && unreadable_retries < COMPOSER_RETRY_DELAYS.len()
                        && u64::try_from(unreadable_retries + 1).unwrap_or(u64::MAX)
                            < options.max_attempts
                        && !runtime.cancelled()
                    {
                        let delay = COMPOSER_RETRY_DELAYS[unreadable_retries];
                        let fits_deadline = deadline.is_none_or(|deadline| {
                            runtime.monotonic().saturating_add(delay) < deadline
                        });
                        if fits_deadline {
                            unreadable_retries += 1;
                            runtime.sleep(delay);
                            continue 'retry;
                        }
                    }
                    blocked = Some(detail);
                    blocked_id = Some(identifier.clone());
                    break 'message;
                }
                Ok(Delivered::Misrouted(detail)) => {
                    // The wrong program was interrupted and told to ignore the prompt. Retry
                    // from readiness, which re-resolves and re-verifies the recipient;
                    // quarantine once the same message misroutes again. A raw slash
                    // command is quarantined on the first one (#2838): it was typed,
                    // and no countermand proves a harness did not act on it.
                    let mut misroutes = document
                        .get("misroutes")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    misroutes.push(json!({"at": unix_seconds(), "error": detail}));
                    let exhausted =
                        document.contains_key("raw_slash") || misroutes.len() >= MAX_MISROUTES;
                    document.insert("misroutes".to_owned(), Value::Array(misroutes));
                    if exhausted {
                        // The transcript proof has the last word before this misroute filing
                        // too (#2875), as program-level evidence only: a target that took
                        // the prompt was delivered, whatever the countermanded copies
                        // suggested.
                        if let Some(proof) =
                            delivery_proof(client, &info, &typed, &document, runtime, true)
                        {
                            document.insert("transcript_proof".to_owned(), json!(proof));
                            document.remove("possibly_submitted");
                            strip_paste_stamps(&mut document);
                            record_verified_submission(&mut document, true);
                            record_delivery_proof(&mut document, true, None);
                            document.insert("delivery_state".to_owned(), json!("queued"));
                            document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
                            document.insert("delivery_pane".to_owned(), json!(info.pane_id));
                            atomic_json(&inflight_path, &Value::Object(document))?;
                            agent_queue::queue::transition_into_processed(
                                &directories,
                                &inflight_path,
                            )?;
                            runtime.prompt_printed(&identifier);
                            delivered.push(identifier);
                            break 'retry;
                        }
                        let attempts = attempts.saturating_add(1);
                        document.insert("delivery_attempts".to_owned(), json!(attempts));
                        document.insert("tui_delivery_attempts".to_owned(), json!(attempts));
                        document.insert("delivery_error".to_owned(), json!(detail));
                        document.insert("probable_misroute".to_owned(), Value::Bool(true));
                        document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
                        if document.contains_key("raw_slash") {
                            Reach::unproven(format!(
                                "the raw slash command was typed and misrouted in pane {}; \
                                 whether a harness acted on it is unproven, so it is never \
                                 typed again (#2838)",
                                info.pane_id
                            ))
                        } else {
                            misrouted_reach(&info.pane_id, &detail)
                        }
                        .record(&mut document, &info.pane_id);
                        strip_paste_stamps(&mut document);
                        atomic_json(&inflight_path, &Value::Object(document))?;
                        let failed_path = agent_queue::queue::transition_into_failed(
                            &directories,
                            &inflight_path,
                        )?;
                        failed_metadata(&failed_path, "possibly_submitted", &detail)?;
                        quarantined.push(identifier);
                        break 'retry;
                    }
                    // A retirement that landed while this prompt typed is
                    // set aside from inflight, never returned pending (#2022).
                    if let Some((reason, aside_detail)) =
                        set_aside_reason(&directories, &filename_id, &document, now_millis())
                    {
                        cancelled.push(set_aside(
                            root,
                            &directories,
                            &inflight_path,
                            document,
                            reason,
                            &aside_detail,
                        )?);
                        break 'retry;
                    }
                    document.remove("possibly_submitted");
                    document.remove("typed_as");
                    document.remove("inflight_at");
                    document.remove("paste_tracking");
                    document.remove("inflight_from");
                    document.remove("paste_started_at");
                    document.remove("delivery_claimed_at");
                    document.insert("delivery_state".to_owned(), json!("pending"));
                    document.insert("delivery_error".to_owned(), json!(detail));
                    atomic_json(&inflight_path, &Value::Object(document))?;
                    transition(&inflight_path, &path)?;
                    continue 'retry;
                }
                Ok(Delivered::Confirmed {
                    verified,
                    evidence,
                    queued,
                }) => {
                    if verified {
                        runtime.prompt_printed(&identifier);
                    }
                    // One positive look at the harness's own transcript
                    // before the record closes (#3160
                    // delivered-transcript-proof). The screen path used to
                    // short-circuit past it, so `delivered` never said
                    // whether the harness recorded the prompt, even when
                    // its transcript had named the prompt seconds earlier.
                    // A miss changes no verdict and types nothing again:
                    // queued behind a turn, no adapter, and not flushed
                    // yet are indistinguishable from lost, and a raw slash
                    // command is proved only by the harness's answer
                    // (#2838), so it is never looked up here either.
                    if !document.contains_key("transcript_proof")
                        && !document.contains_key("raw_slash")
                    {
                        if let Some(proof) =
                            transcript_delivery_proof(client, &info, &typed, &document, runtime)
                        {
                            document.insert("transcript_proof".to_owned(), json!(proof));
                        }
                    }
                    strip_paste_stamps(&mut document);
                    record_verified_submission(&mut document, verified);
                    record_delivery_proof(&mut document, verified, evidence.as_deref());
                    // A `/goal` command typed raw is proved by the harness's answer, which the
                    // chat bridge quotes in its reply: see `crate::goal_command`. A raw slash
                    // command that is not goal-shaped keeps its answer as `slash_answer`
                    // (#2838); the transcript proof never supplies one, since it is
                    // suppressed for a raw slash item.
                    if let Some(evidence) = evidence {
                        if message_text(&document)
                            .is_ok_and(|text| crate::goal_command::argument(&text).is_some())
                        {
                            document.insert("goal_answer".to_owned(), json!(evidence));
                        } else if matches!(valid_raw_slash(&document), Ok(Some(_))) {
                            document.insert("slash_answer".to_owned(), json!(evidence));
                        }
                    }
                    // A prompt the agent queued behind its running turn was
                    // delivered all the same; it is recorded `queued`, never
                    // left to be filed possibly submitted (#884 item 4 (B)).
                    document.insert(
                        "delivery_state".to_owned(),
                        json!(if queued { "queued" } else { "processed" }),
                    );
                    document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
                    // The recipient, recorded with the delivery (#2874).
                    document.insert("delivery_pane".to_owned(), json!(info.pane_id));
                    atomic_json(&inflight_path, &Value::Object(document))?;
                    agent_queue::queue::transition_into_processed(&directories, &inflight_path)?;
                    delivered.push(identifier);
                }
                Err(Undelivered {
                    error,
                    probable_misroute,
                    recipient_changed,
                }) => {
                    let attempts = attempts.saturating_add(1);
                    let detail = error.to_string();
                    document.insert("delivery_attempts".to_owned(), json!(attempts));
                    document.insert("tui_delivery_attempts".to_owned(), json!(attempts));
                    document.insert("delivery_error".to_owned(), json!(detail));
                    document.insert("possibly_submitted".to_owned(), Value::Bool(true));
                    if probable_misroute {
                        document.insert("probable_misroute".to_owned(), Value::Bool(true));
                    }
                    if recipient_changed {
                        document.insert("recipient_changed".to_owned(), Value::Bool(true));
                    }
                    document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
                    // Whether it reached the target pane, from this delivery's own record and
                    // one look at the target now (#2875).
                    let written = tracking.document.borrow().clone();
                    if document.contains_key("raw_slash") {
                        // #2838: no look after the fact decides a slash
                        // command — its echo is not arrival and a settled
                        // absence is not non-arrival — so the filing (and
                        // its receipt's resend advice) stays unproven, as
                        // the arrival recheck already holds. A recipient
                        // change is filed above all the same (#1596), so
                        // the pane's screen never vouches for it either.
                        Reach::unproven(format!(
                            "the raw slash command in pane {} ended without a harness \
                             answer, so whether the harness acted on it is unproven and \
                             it is never typed again (#2838)",
                            info.pane_id
                        ))
                    } else {
                        reached_pane(
                            client,
                            &info,
                            &typed,
                            &DeliveryEvidence {
                                written: &written,
                                typing_began: written.contains_key("paste_started_at"),
                                baseline: TranscriptBaseline::from_document(&document).as_ref(),
                            },
                            &detail,
                            probable_misroute,
                            recipient_changed,
                        )
                    }
                    .record(&mut document, &info.pane_id);
                    strip_paste_stamps(&mut document);
                    atomic_json(&inflight_path, &Value::Object(document))?;
                    let failed_path =
                        agent_queue::queue::transition_into_failed(&directories, &inflight_path)?;
                    failed_metadata(&failed_path, "possibly_submitted", &detail)?;
                    quarantined.push(identifier);
                }
            }
            agent_queue::queue::remove_claim_lock(&directories, &claim_filename);
            break 'retry;
        }
    }

    let mut pending = identifiers(&directories.inbox)?;
    for identifier in identifiers_if_directory(&directories.inbox_v2)? {
        if !pending.contains(&identifier) {
            pending.push(identifier);
        }
    }
    if blocked.is_none() {
        if let Some((identifier, detail)) =
            held_slash.filter(|(identifier, _)| pending.contains(identifier))
        {
            blocked = Some(detail);
            blocked_id = Some(identifier);
        }
    }
    // Name the first duplicate hold, whatever else blocked: a drain
    // that typed the work around it hasn't delivered the queue, and
    // claiming delivered with that copy pending would hide the one
    // prompt an operator has to answer.
    let held_duplicate = held_duplicate
        .filter(|(identifier, _)| pending.contains(identifier))
        .or_else(|| {
            // A limit, a deadline or a refusing pane can stop this
            // drain before the held prompt's turn, as the gate rescan
            // below already allows for.
            pending_paths.iter().find_map(|path| {
                let id = message_id_from_path(path).ok()?;
                if !pending.contains(&id) {
                    return None;
                }
                let filename = format!("{id}.json");
                let current = [
                    path.clone(),
                    directories.inbox.join(&filename),
                    directories.inbox_v2.join(&filename),
                ]
                .into_iter()
                .find(|candidate| candidate.exists())?;
                agent_queue::queue::pending_duplicate_hold(&directories, &current)
                    .map(|detail| (id, detail))
            })
        });
    if let Some((identifier, detail)) = held_duplicate {
        match &mut blocked {
            None => {
                blocked = Some(detail);
                blocked_id = Some(identifier);
            }
            Some(standing) if !standing.contains("held by duplicate queue copies") => {
                standing.push_str(&format!("; {detail}"));
            }
            Some(_) => {}
        }
    }
    // Name the gate too. A drain the pane refused at the barrier never
    // visited the prompts behind it, so the standing queue is asked once
    // more about the prompts this drain meant to take; a slash block
    // already named keeps its place and gains the gate behind it.
    {
        let gate = held_order
            .filter(|(identifier, _)| pending.contains(identifier))
            .or_else(|| {
                pending_paths.iter().find_map(|path| {
                    let id = message_id_from_path(path).ok()?;
                    if !pending.contains(&id) {
                        return None;
                    }
                    // The canonical copy may have moved lanes under
                    // selection's path at its claim.
                    let filename = format!("{id}.json");
                    let document = load_message(path)
                        .or_else(|_| load_message(&directories.inbox.join(&filename)))
                        .or_else(|_| load_message(&directories.inbox_v2.join(&filename)))
                        .ok()?;
                    match delivery_order_gate(&directories, &id, &document) {
                        OrderGate::Held(detail) => Some((id, detail.render(ReceiptContext::Pane))),
                        _ => None,
                    }
                })
            });
        if let Some((identifier, detail)) = gate {
            match &mut blocked {
                None => {
                    blocked = Some(detail);
                    blocked_id = Some(identifier);
                }
                Some(standing) if !standing.contains("held by delivery order") => {
                    standing.push_str(&format!("; {detail}"));
                }
                Some(_) => {}
            }
        }
    }
    let outcome = if blocked.is_some() {
        QueueOutcome::Pending
    } else if quarantined.is_empty() {
        QueueOutcome::Delivered
    } else {
        QueueOutcome::PossiblySubmitted
    };
    let mut result = QueueResult {
        message_id: String::new(),
        delivered,
        quarantined,
        pending,
        cancelled,
        unknown: Vec::new(),
        superseded: Vec::new(),
        blocked,
        blocked_id,
        reclassified,
        outcome,
    };
    restore_pacing_block(&mut result, &pacing_held);
    Ok(result)
}

/// Durably enqueue one prompt, drain its bound FIFO, and require confirmed delivery.
pub fn send<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
) -> AgentResult<QueueResult> {
    send_with_runtime(
        client,
        target,
        root,
        text,
        options,
        &SystemRuntime::default(),
    )
}

/// Send one prompt using an injected readiness runtime.
pub fn send_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime(client, target, root, text, options, runtime, None)
}

/// Persist a caller-identified prompt without replacing an existing queue artifact.
pub fn send_identified<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    message_id: &str,
    options: DrainOptions,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime(
        client,
        target,
        root,
        text,
        options,
        &SystemRuntime::default(),
        Some(message_id),
    )
}

pub(crate) fn send_identified_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
    message_id: Option<&str>,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime_binding(
        client,
        target,
        root,
        text,
        options,
        message_id,
        None,
        (runtime, false),
        false,
        &EnqueueStamps::default(),
    )
}

pub(crate) fn send_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    supersede_key: Option<&str>,
    stamps: &EnqueueStamps,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime_binding(
        client,
        target,
        root,
        text,
        options,
        None,
        supersede_key,
        (&SystemRuntime::default(), true),
        false,
        stamps,
    )
}

/// Send one prompt ahead of everything already queued (#697 send-muse-while-working): the
/// drain types only this prompt and leaves the backlog pending for the normal paced path.
pub(crate) fn send_priority_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    message_id: Option<&str>,
    stamps: &EnqueueStamps,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime_binding(
        client,
        target,
        root,
        text,
        options,
        message_id,
        None,
        (&SystemRuntime::default(), true),
        true,
        stamps,
    )
}

/// Drain only the one already-queued prompt `identifier`, with the full internal
/// readiness wait an urgent send gets (#804): the watcher's lock-free probes can
/// miss a working Muse or Claude Code pane's typeable frame between passes, so a
/// prompt they left pending is retried here, where the wait polls the screen
/// until the boundary arrives or the timeout ends.
pub(crate) fn drain_priority_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    identifier: &str,
    options: DrainOptions,
) -> AgentResult<QueueResult> {
    drain_with_runtime_binding(
        client,
        target,
        root,
        options,
        &SystemRuntime::default(),
        true,
        Some(identifier.to_owned()),
    )
}

/// Whether a prompt with `message_id` is still queued for a later drain (pending or
/// inflight), read from the queue's actual state (#2874): the `still_queued` every send
/// ending reports for an explicit id, never assumed from the path that produced it.
pub(crate) fn id_still_queued(root: &Path, message_id: &str) -> bool {
    if message_id.is_empty() {
        return false;
    }
    agent_queue::queue::validate_message_id(message_id).is_ok()
        && agent_queue::queue::queue_copy_paths(&QueueDirectories::new(root), message_id)
            .iter()
            .any(|(_, state)| {
                matches!(
                    state,
                    agent_queue::queue::MessageState::Pending
                        | agent_queue::queue::MessageState::Inflight
                )
            })
}

/// Where an explicit id already stands in its queue, for a same-id resend (#2874): the
/// resend answers this state and types nothing new.
#[derive(Clone, Debug)]
pub(crate) enum ExistingId {
    /// Confirmed delivered.
    Delivered,
    /// Queued, not typed yet.
    Pending,
    /// A drain is typing it now.
    Inflight,
    /// Filed failed, with the canonical filing and the record every
    /// filing copy merges into. The path travels with the document
    /// because an acknowledged barrier sits in a dated archive, and
    /// the merge travels too because an older queue can hold several
    /// copies whose stamps have to decide the recheck together.
    Failed {
        /// `failed/<id>.json`, or the first dated archive copy.
        path: PathBuf,
        /// Every filing copy, merged by `merge_queue_copies`.
        document: Map<String, Value>,
    },
    /// Set aside untyped, with its record.
    Cancelled(Map<String, Value>),
}

/// The copies of one state, in copies order.
fn copies_in_state(
    copies: &[agent_queue::queue::QueueCopy],
    state: agent_queue::queue::MessageState,
) -> Vec<agent_queue::queue::QueueCopy> {
    copies
        .iter()
        .filter(|copy| copy.state == state)
        .cloned()
        .collect()
}

/// Whether `copy` is a dated archive filing rather than `failed/` itself.
fn archived_copy(directories: &QueueDirectories, copy: &agent_queue::queue::QueueCopy) -> bool {
    copy.state == agent_queue::queue::MessageState::Failed
        && copy.path.parent() != Some(directories.failed.as_path())
}

/// Every copy of `message_id`, or `None` for a lone unreadable dated
/// archive, which stays acknowledged forensic material. An unreadable
/// duplicate beside anything else refuses by name, because a resend
/// or a journal rerun mustn't outrun it.
fn copies_or_lone_archive(
    directories: &QueueDirectories,
    message_id: &str,
) -> AgentResult<Option<Vec<agent_queue::queue::QueueCopy>>> {
    match agent_queue::queue::queue_copies_for(directories, message_id) {
        Ok(copies) => Ok(Some(copies)),
        Err(error) => {
            let standing = agent_queue::queue::queue_copy_paths(directories, message_id);
            if let [(path, agent_queue::queue::MessageState::Failed)] = standing.as_slice() {
                // Only a copy nobody can read stays forensic. One that
                // reads whole and names another prompt refuses by
                // name, here and in the other edition.
                if path.parent() != Some(directories.failed.as_path())
                    && agent_queue::queue::load_message(path).is_err()
                {
                    return Ok(None);
                }
            }
            Err(error.into())
        }
    }
}

/// A failed answer's document: the filings merge first, then the
/// other copies in copies order, so a pending duplicate's stamps can
/// only make the record more careful and the filing stays the base.
fn failed_copies_document(
    message_id: &str,
    copies: &[agent_queue::queue::QueueCopy],
) -> AgentResult<Map<String, Value>> {
    let mut ordered = copies_in_state(copies, agent_queue::queue::MessageState::Failed);
    ordered.extend(
        copies
            .iter()
            .filter(|copy| copy.state != agent_queue::queue::MessageState::Failed)
            .cloned(),
    );
    Ok(agent_queue::queue::merge_queue_copies(
        message_id, &ordered,
    )?)
}

/// The existing state of `message_id` in the queue at `root`, or `None` when the queue
/// never held it.
///
/// Copies decide together, in one precedence: a claim in flight, a
/// processed record, a decisive filing, a cancelled copy, then
/// pending. An identifier in several phases used to refuse with no
/// paths and no remedy in this edition alone, although the drain and
/// the other edition already settled some of those shapes. Ordinary
/// dated archives alone stay acknowledged, whatever their stamps,
/// because `failed ack` is tidying and a fresh send under that id is
/// the established flow; a pending copy beside an unsafe archive
/// answers failed instead, since the archive may already have typed.
pub(crate) fn existing_id(root: &Path, message_id: &str) -> AgentResult<Option<ExistingId>> {
    use agent_queue::queue::MessageState;
    agent_queue::queue::validate_message_id(message_id)?;
    if fs::symlink_metadata(root).is_err() {
        return Ok(None);
    }
    validate_existing_queue(root)?;
    let directories = QueueDirectories::new(root);
    let Some(copies) = copies_or_lone_archive(&directories, message_id)? else {
        return Ok(None);
    };
    if copies.is_empty() {
        return Ok(None);
    }
    // Acknowledged ordinary archives answer before the merge, as
    // in the other edition: copies that disagree there shouldn't
    // turn the established fresh send under that id into a refusal.
    if copies.iter().all(|copy| archived_copy(&directories, copy))
        && !copies
            .iter()
            .any(|copy| barrier_rank(&copy.document, message_id).is_some())
    {
        return Ok(None);
    }
    agent_queue::queue::merge_queue_copies(message_id, &copies)?;
    if !copies_in_state(&copies, MessageState::Inflight).is_empty() {
        return Ok(Some(ExistingId::Inflight));
    }
    if !copies_in_state(&copies, MessageState::Processed).is_empty() {
        return Ok(Some(ExistingId::Delivered));
    }
    let filings = copies_in_state(&copies, MessageState::Failed);
    if agent_queue::queue::failed_filings_decisive(&directories, message_id, &filings)? {
        return Ok(Some(ExistingId::Failed {
            path: filings[0].path.clone(),
            document: failed_copies_document(message_id, &copies)?,
        }));
    }
    if let Some(cancelled) = copies_in_state(&copies, MessageState::Cancelled)
        .into_iter()
        .next()
    {
        return Ok(Some(ExistingId::Cancelled(cancelled.document)));
    }
    if !copies_in_state(&copies, MessageState::Pending).is_empty() {
        // The queue-only answer needs only the state; the drain a
        // draining resend starts judges and merges the pending copies
        // under its lock, where they can't move meanwhile.
        return Ok(Some(ExistingId::Pending));
    }
    Ok(None)
}

/// Remove the stale copies beside a processed record, with the
/// delivery lock held, and say whether any stood there. A processed
/// copy already proves the delivery, so a filing beside it mustn't
/// keep holding the queue for want of a transcript look, and a
/// pending duplicate mustn't type the prompt again. An in-flight
/// copy is left to its drain instead.
fn settle_processed_copies_locked(
    directories: &QueueDirectories,
    message_id: &str,
) -> AgentResult<bool> {
    let copies = agent_queue::queue::queue_copies_for(directories, message_id)?;
    let Some(processed) = copies
        .iter()
        .find(|copy| copy.state == agent_queue::queue::MessageState::Processed)
    else {
        return Ok(false);
    };
    if copies
        .iter()
        .any(|copy| copy.state == agent_queue::queue::MessageState::Inflight)
    {
        return Ok(false);
    }
    let stale = copies.len() > 1
        || directories
            .cancel
            .join(format!("{message_id}.json"))
            .is_file();
    if stale {
        agent_queue::queue::record_delivery_order_holds(directories)?;
        agent_queue::queue::transition_into_processed(directories, &processed.path.clone())?;
    }
    Ok(stale)
}

/// [`settle_processed_copies_locked`] under the delivery lock, for a
/// resend that found the prompt already delivered.
fn settle_processed_copies(
    root: &Path,
    message_id: &str,
    runtime: &dyn AgentRuntime,
) -> AgentResult<()> {
    let directories = QueueDirectories::new(root);
    // The common delivered resend takes no lock at all.
    let copies = agent_queue::queue::queue_copies_for(&directories, message_id)?;
    if copies.len() <= 1
        && !directories
            .cancel
            .join(format!("{message_id}.json"))
            .is_file()
    {
        return Ok(());
    }
    let waiter = RuntimeWaiter(runtime);
    let _lock = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &waiter,
    )?;
    settle_processed_copies_locked(&directories, message_id)?;
    Ok(())
}

/// Refuse a raw slash send naming an id another item already holds (#2838):
/// a same-id resend answers the existing item, so answering a different
/// text or provenance as this command's outcome would be false, and typing
/// over it could type a second command. The identical text and provenance
/// is the resend the existing-id paths answer as before.
pub(crate) fn refuse_raw_slash_id_mismatch(
    root: &Path,
    message_id: &str,
    text: &str,
    stamps: &EnqueueStamps,
) -> AgentResult<()> {
    let Some(provenance) = &stamps.raw_slash else {
        return Ok(());
    };
    let text = check_raw_slash_provenance(provenance)
        .and_then(|()| crate::sender_header::validate_raw_slash(text))
        .map_err(AgentError::delivery)?;
    let filename = format!("{message_id}.json");
    let document = QueueDirectories::new(root)
        .states()
        .iter()
        .find_map(|(directory, _)| load_message(&directory.join(&filename)).ok());
    let Some(document) = document else {
        return Ok(());
    };
    if document.get("text").and_then(Value::as_str) == Some(text.as_str())
        && valid_raw_slash(&document).is_ok_and(|held| held.as_ref() == Some(provenance))
    {
        return Ok(());
    }
    Err(AgentError::delivery(format!(
        "message {message_id} already holds a different item, not this raw slash command \
         with this provenance; nothing new was queued or typed (#2838)"
    )))
}

/// Whether the prompt standing under `message_id` is the one a caller
/// asked to queue, judged by its document rather than by the id alone
/// (#3437 replace-custody). A replace's brief queues only after the old
/// harness exits, so anything that took its id meanwhile — a caller's
/// `--message-id` and a derived id alike — would otherwise answer as a
/// same-id resend, with somebody else's prompt standing where the brief
/// should be and the brief text nowhere. The answer is `true` only for
/// this prompt still pending under no tombstone, which is a rerun's own
/// brief, and `false` only when the queue doesn't know the id at all.
/// A different document, this document in another phase, or a tombstone
/// refuses by name, because none of those is a brief a drain will type.
///
/// The comparison covers what an enqueue decides and nothing a drain
/// stamps afterwards: the stored text and its exact original, the
/// deferred send time, and the absence of the raw, expiry and supersede
/// semantics this prompt was never queued with. A deferred opening is
/// judged at the time it was written, so that opening doesn't make a
/// rerun's own brief look foreign an hour later.
// Test-only since the barrier replay: production judges a standing
// brief through revive's `judge_standing_brief`, which carries these
// document fields beside main's text and delivery order, while the
// test-only `queue_first` door still asks here.
#[cfg(test)]
pub(crate) fn refuse_foreign_queued_prompt(
    root: &Path,
    message_id: &str,
    text: &str,
) -> AgentResult<bool> {
    Ok(judge_queued_prompt(root, message_id, text, false, false)? == QueuedPrompt::Pending)
}

/// What [`judge_queued_prompt`] found standing under an id, once
/// everything that isn't this prompt in a usable phase has refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueuedPrompt {
    /// The queue doesn't know the id, and no tombstone names it
    /// either, so the prompt can queue under it.
    Absent,
    /// This prompt, still pending under no tombstone.
    Pending,
    /// This prompt, already processed. Only a caller that asked for
    /// it gets this answer; the rest refuse it by name.
    Delivered,
    /// This prompt in a phase no drain will type — in flight,
    /// failed, cancelled or tombstoned — which the caller says it
    /// inspected. It isn't delivered and it mustn't queue again,
    /// since the pane may already hold it; the operation may
    /// simply go on and close over it.
    Inspected,
}

/// The same document judgement for a rerun whose brief may
/// already have gone in (#3437 replace-custody). The marker a
/// replace saves after queueing its brief means a drain may have
/// typed that brief before the rerun arrived, so this prompt
/// processed is success here rather than the refusal the exit's
/// polls owe — a tombstone that raced the typing doesn't un-deliver
/// it. An absent id with no tombstone can queue again. This
/// brief cancelled, failed or in flight, or a tombstone over
/// anything that hasn't been delivered, refuses by name unless
/// `inspected` says the operator already looked at the pane
/// (#3437 replace-custody, class 4): `--brief-inspected` used to
/// reach only the tail, and a rerun whose candidate had died
/// never got that far, because this judge stopped it at entry
/// with a bare revive fenced beside it. A foreign document and a
/// document that won't read refuse either way, since inspecting
/// a pane can't turn somebody else's prompt, or damage, into
/// this brief.
pub(crate) fn judge_queued_brief(
    root: &Path,
    message_id: &str,
    text: &str,
    inspected: bool,
) -> AgentResult<QueuedPrompt> {
    judge_queued_prompt(root, message_id, text, true, inspected)
}

fn judge_queued_prompt(
    root: &Path,
    message_id: &str,
    text: &str,
    delivered_is_success: bool,
    inspected: bool,
) -> AgentResult<QueuedPrompt> {
    use agent_queue::queue::MessageState;
    let tombstone = QueueDirectories::new(root)
        .cancel
        .join(format!("{message_id}.json"));
    let tombstoned = fs::symlink_metadata(&tombstone).is_ok();
    let standing = agent_queue::queue::settled_message(root, message_id).map_err(|error| {
        AgentError::delivery(format!(
            "message {message_id} in queue {} couldn't be judged against the prompt \
                 this replace was asked to queue ({error}), so nothing was queued or \
                 adopted under that id",
            root.display()
        ))
    })?;
    let Some((state, document)) = standing else {
        if tombstoned {
            if inspected {
                return Ok(QueuedPrompt::Inspected);
            }
            return Err(AgentError::delivery(format!(
                "a cancellation tombstone already stands for message {message_id} in queue \
                 {}, so a brief queued under that id would be set aside untyped; nothing \
                 was queued under it{}",
                root.display(),
                if delivered_is_success {
                    "; inspect the pane and rerun with --brief-inspected if the brief \
                     doesn't still have to go in"
                } else {
                    ""
                }
            )));
        }
        return Ok(QueuedPrompt::Absent);
    };
    let expected = enqueued_item(message_id, text, false);
    let ours = document.get("id").and_then(Value::as_str) == Some(message_id)
        && [
            "raw",
            "raw_slash",
            agent_queue::queue::NOT_AFTER,
            agent_queue::queue::SUPERSEDE_KEY,
        ]
        .iter()
        .all(|key| !document.contains_key(*key))
        && document.get("sent_at") == expected.get("sent_at")
        && ["text", agent_queue::text::RAW_TEXT].iter().all(|key| {
            let retime = |value: Option<&Value>| {
                value.and_then(Value::as_str).map(|value| {
                    match (
                        document.get("opening").and_then(Value::as_str),
                        expected.get("opening").and_then(Value::as_str),
                    ) {
                        (Some(then), Some(now)) if then != now => value.replacen(then, now, 1),
                        _ => value.to_owned(),
                    }
                })
            };
            retime(document.get(*key)) == retime(expected.get(*key))
        });
    let phase = match state {
        MessageState::Pending => "pending",
        MessageState::Inflight => "in flight",
        MessageState::Processed => "already delivered",
        MessageState::Failed => "filed failed",
        MessageState::Cancelled => "set aside untyped",
    };
    if !ours {
        return Err(AgentError::delivery(format!(
            "message {message_id} already stands in queue {} as a different prompt \
             ({phase}), not the brief this replace was asked to queue, so the replace \
             won't adopt it; nothing was queued under that id",
            root.display()
        )));
    }
    if state == MessageState::Processed && delivered_is_success {
        return Ok(QueuedPrompt::Delivered);
    }
    if state != MessageState::Pending || tombstoned {
        if inspected {
            return Ok(QueuedPrompt::Inspected);
        }
        return Err(AgentError::delivery(format!(
            "the brief this replace was asked to queue already stands in queue {} as \
             message {message_id}, but it's {phase}{}, so no drain will type it as the \
             new task's first prompt; inspect that item before rerunning the replace{}",
            root.display(),
            if tombstoned && state == MessageState::Pending {
                " under a cancellation tombstone"
            } else {
                ""
            },
            if delivered_is_success {
                ", and rerun with --brief-inspected once you've seen whether it \
                 crossed the submission boundary"
            } else {
                ""
            }
        )));
    }
    Ok(QueuedPrompt::Pending)
}

/// A delivered [`QueueResult`] for an id a same-id resend found already delivered.
pub(crate) fn delivered_result(message_id: &str) -> QueueResult {
    QueueResult {
        message_id: message_id.to_owned(),
        delivered: vec![message_id.to_owned()],
        quarantined: Vec::new(),
        pending: Vec::new(),
        cancelled: Vec::new(),
        unknown: Vec::new(),
        superseded: Vec::new(),
        blocked: None,
        blocked_id: None,
        reclassified: Vec::new(),
        outcome: QueueOutcome::Delivered,
    }
}

/// Whether this filing reached the queue's delivery-attempt bound:
/// an `out_of_attempts:` filing, or a possibly-submitted one whose
/// recorded attempts reached the default bound. A never-typed filing
/// at the same count — blocked passes, a malformed order — isn't one,
/// because nothing of it was typed and a resend stays safe.
fn attempt_bound_filing(document: &Map<String, Value>) -> bool {
    document
        .get("delivery_error")
        .and_then(Value::as_str)
        .is_some_and(agent_queue::text::is_out_of_attempts)
        || (document.get("possibly_submitted") == Some(&Value::Bool(true))
            && document
                .get("delivery_attempts")
                .or_else(|| document.get("tui_delivery_attempts"))
                .and_then(Value::as_u64)
                .is_some_and(|attempts| attempts >= DEFAULT_MAX_ATTEMPTS))
}

/// Recheck a failed filing's arrival evidence (#2874/#2875): the harness transcript first,
/// then the filing's own input stamps and one look at the target's composer now. Returns
/// the transcript proof when it proves delivery, else the three-state verdict: only
/// proven-not lets a same-id resend requeue. A two-state filing — one whose reach record
/// carries only the two-state field, a `reached_pane: "no"` included — can prove
/// arrival (a transcript entry, the prompt in the composer, its stamps) but never
/// non-arrival from absence: its stamps were not recorded to the standard a proven-not
/// verdict needs, so a computed proven-not stands down to unproven — positive
/// wrong-pane evidence (a peer newly showing the prompt) is arrival evidence and
/// still decides — and a two-state proven verdict is never talked down by a later
/// unreadable composer. An attempt-bound filing never qualifies for a
/// requeue either: transcript proof can still reclassify it delivered
/// and a composer holding the prompt still proves arrival, but no
/// later look proves non-arrival, because earlier attempts may have
/// typed what the latest look can't see.
pub(crate) fn arrival_recheck<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    document: &Map<String, Value>,
    runtime: &dyn AgentRuntime,
) -> (Option<String>, Reach) {
    // #2838: no later look proves a slash command either way. Its echo or
    // an identical earlier command on screen is not arrival, and absence
    // is not non-arrival, so a typed or possibly submitted filing stays
    // unproven and is never requeued; only a filing recording that nothing
    // was typed may go back to pending.
    if document.contains_key("raw_slash") {
        return (
            None,
            if typing_may_have_reached(document) {
                Reach::unproven(
                    "a raw slash command typing may have reached can be proved neither \
                     delivered nor undelivered afterwards, so it is never typed again (#2838)"
                        .to_owned(),
                )
            } else {
                Reach::no("nothing was typed into the target pane".to_owned())
            },
        );
    }
    let typed = document
        .get("typed_as")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| message_text(document).ok())
        .unwrap_or_default();
    if let Some(proof) = delivery_proof(
        client,
        info,
        &typed,
        document,
        runtime,
        pane_evidence_blocked(document),
    ) {
        return (Some(proof.clone()), Reach::yes(proof));
    }
    let written: Map<String, Value> = document
        .iter()
        .filter(|(field, _)| input_written_field_from(field).is_some())
        .map(|(field, stamp)| (field.clone(), stamp.clone()))
        .collect();
    let explicit_typing = document.contains_key("typing_began")
        || document.contains_key("paste_started_at")
        || !written.is_empty();
    let detail = document
        .get("delivery_error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let probable_misroute = document.get("probable_misroute") == Some(&Value::Bool(true));
    let recipient_changed = document.get("recipient_changed") == Some(&Value::Bool(true));
    let reach = reached_pane(
        client,
        info,
        &typed,
        &DeliveryEvidence {
            written: &written,
            typing_began: explicit_typing,
            baseline: TranscriptBaseline::from_document(document).as_ref(),
        },
        detail,
        probable_misroute,
        recipient_changed,
    );
    // An attempt-bound filing's proven-not would be the same kind of
    // assumption, wrong-pane evidence included: the look above judges
    // the latest attempt, and an earlier one may have typed what has
    // since scrolled away or what the baseline already counted. A
    // recorded legacy proven verdict still wins below, and transcript
    // proof above still reclassifies, so only the requeue is barred.
    if attempt_bound_filing(document)
        && reach.verdict == agent_queue::queue::ReachedTarget::ProvenNot
        && !(agent_queue::queue::ReachedTarget::is_legacy(document)
            && agent_queue::queue::ReachedTarget::from_document(document)
                == Some(agent_queue::queue::ReachedTarget::Proven))
    {
        let mut barred = Reach::unproven(format!(
            "this filing reached the delivery-attempt bound, so a later look cannot \
             prove non-arrival: earlier attempts may have typed; {}",
            reach.evidence
        ));
        barred.reached_other = reach.reached_other;
        barred.written = reach.written;
        barred.typing_began = reach.typing_began;
        barred.legacy = agent_queue::queue::ReachedTarget::is_legacy(document);
        return (None, barred);
    }
    // A legacy filing's proven-not would be an assumption, not a proof: its drain
    // stamped what it typed to the binary standard whose `no` also covered unproven
    // cases (or stamped nothing at all). Arrival can still be proved above and by the
    // stamps; non-arrival cannot, so the verdict stands down to unproven however the
    // composer reads now. A legacy proven verdict (a legacy `yes`) is likewise sticky:
    // it was proof when recorded, and a composer nobody can read now does not unprove
    // it. The standing-down keeps the reach's stamps and typing record as weighed, and
    // marks the verdict legacy so recording it cannot launder the filing into a
    // three-state record a later recheck would trust for non-arrival.
    if agent_queue::queue::ReachedTarget::is_legacy(document) {
        let recorded = agent_queue::queue::ReachedTarget::from_document(document);
        if recorded == Some(agent_queue::queue::ReachedTarget::Proven)
            && reach.verdict != agent_queue::queue::ReachedTarget::Proven
        {
            let evidence = document
                .get("reached_pane_evidence")
                .and_then(Value::as_str)
                .filter(|evidence| !evidence.is_empty())
                .map_or_else(|| reach.evidence.clone(), str::to_owned);
            let mut sticky = Reach::yes(evidence);
            sticky.written = reach.written;
            sticky.typing_began = reach.typing_began;
            sticky.legacy = true;
            return (None, sticky);
        }
        // Positive wrong-pane evidence is the one proven-not a legacy recheck may
        // keep: a peer pane newly showing the prompt proves it went elsewhere, which
        // is arrival evidence, not an absence read as proof. A legacy misroute
        // verdict with no fresh peer (the old uncertain-peer quarantine) proves
        // nothing and stands down like any other legacy proven-not.
        if reach.verdict == agent_queue::queue::ReachedTarget::ProvenNot
            && reach.reached_other.is_none()
        {
            let mut downgraded = Reach::unproven(format!(
                "this filing's reach record predates the three-state verdict and cannot \
                 prove non-arrival; {}",
                reach.evidence
            ));
            downgraded.reached_other = reach.reached_other;
            downgraded.written = reach.written;
            downgraded.typing_began = reach.typing_began;
            downgraded.legacy = true;
            return (None, downgraded);
        }
        let mut reach = reach;
        reach.legacy = true;
        return (None, reach);
    }
    (None, reach)
}

/// Move a failed filing back to a pending lane under its same id (#2874), cleared of its
/// failure record so the next drain types it as a fresh prompt: only a same-id resend
/// whose recheck proved non-arrival calls this. The requeue is stamped (`requeued_at`,
/// `requeues`) so the record keeps its history.
pub(crate) fn requeue_failed_id(
    root: &Path,
    message_id: &str,
    filing: &Path,
    runtime: &dyn AgentRuntime,
) -> AgentResult<()> {
    let directories = QueueDirectories::new(root);
    let waiter = RuntimeWaiter(runtime);
    let _lock = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &waiter,
    )?;
    let filename = format!("{message_id}.json");
    // The caller names the filing it rechecked, archive included,
    // and the filings settle with any pending copy: proven
    // non-arrival is exactly what lets this heal the held duplicate
    // into the one pending prompt, rather than leaving a pending
    // copy the drain holds and a filing no resend can move. A claim
    // in flight, a processed record or a cancelled copy still
    // refuses by name, because each contradicts that proof in its
    // own way.
    agent_queue::queue::record_delivery_order_holds(&directories)?;
    let copies = agent_queue::queue::queue_copies_for(&directories, message_id)?;
    if !copies.is_empty() {
        agent_queue::queue::merge_queue_copies(message_id, &copies)?;
    }
    let filings = copies_in_state(&copies, agent_queue::queue::MessageState::Failed);
    let pending = copies_in_state(&copies, agent_queue::queue::MessageState::Pending);
    let other: Vec<_> = copies
        .iter()
        .filter(|copy| {
            !matches!(
                copy.state,
                agent_queue::queue::MessageState::Failed
                    | agent_queue::queue::MessageState::Pending
            )
        })
        .collect();
    if !other.is_empty() {
        return Err(AgentError::delivery(format!(
            "message {message_id} also stands outside its failed filings ({}), so it will \
             not be requeued until those copies are settled; nothing was moved, so inspect \
             the copies and remove the stale one before resending under the same id",
            other
                .iter()
                .map(|copy| copy.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if !filings.iter().any(|copy| copy.path == filing) {
        return Err(AgentError::delivery(format!(
            "message {message_id} has no failed filing at {}, so nothing was requeued",
            filing.display()
        )));
    }
    let failed_path = filings[0].path.clone();
    let healed: Vec<_> = filings.iter().chain(&pending).cloned().collect();
    let mut document = agent_queue::queue::merge_queue_copies(message_id, &healed)?;
    // #2838, weighed before the stamps below are cleared: a slash command
    // typing may have reached is never requeued, whatever verdict a caller
    // brought. One never typed goes back to `inbox.v2/` with its provenance.
    if agent_queue::queue::raw_slash_typing_may_have_reached(&document) {
        return Err(AgentError::delivery(format!(
            "message {message_id} is a raw slash command typing may already have reached; \
             it will not be requeued or typed again (#2838)"
        )));
    }
    // Defence in depth beside the recheck: an attempt-bound filing
    // never qualifies, whatever verdict a caller brought.
    if attempt_bound_filing(&document) {
        return Err(AgentError::delivery(format!(
            "message {message_id} reached the delivery-attempt bound, so it will not be \
             requeued: earlier attempts may have typed, and its failed filing stands"
        )));
    }
    for field in [
        "possibly_submitted",
        "delivery_error",
        "delivery_failed_at",
        "probable_misroute",
        "recipient_changed",
        "reached_target",
        "reached_pane",
        "reached_pane_evidence",
        "reached_other",
        "reached_legacy",
        "misroutes",
        "typing_began",
        "paste_written_at",
        "key_sent_at",
        "prompt_written_at",
        "blocked_reason",
        "blocked_passes",
        "blocked_screen",
        "delivery_blocked_at",
        "stranded_at",
        "stranded_passes",
        "paste_label",
        "verified_submission",
        "transcript_proof",
        "delivery_proof",
        "delivery_evidence",
        "typed_as",
        "inflight_at",
        "transcript_baseline",
        agent_queue::queue::DELIVERY_ORDER_RELEASED_AT,
        agent_queue::queue::DELIVERY_ORDER_RELEASE_REASON,
    ] {
        document.remove(field);
    }
    // A requeue is the operator's later word, so a tombstone a contended
    // cancel left standing must not set the item aside at the next drain.
    let _ = fs::remove_file(directories.cancel.join(&filename));
    document.insert("delivery_attempts".to_owned(), json!(0));
    document.insert("tui_delivery_attempts".to_owned(), json!(0));
    document.insert("delivery_state".to_owned(), json!("pending"));
    document.insert("requeued_at".to_owned(), json!(unix_seconds()));
    let requeues = document
        .get("requeues")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1);
    document.insert("requeues".to_owned(), json!(requeues));
    atomic_json(&failed_path, &Value::Object(document.clone()))?;
    // The document travels whole, so a delivery_order requeued on proven
    // non-arrival gates again exactly as it did; it returns to inbox/
    // unless another key puts it in the v2 lane.
    let lane = if document.contains_key(agent_queue::queue::NOT_AFTER)
        || document.contains_key(agent_queue::queue::SUPERSEDE_KEY)
        || document.contains_key("raw_slash")
    {
        agent_queue::queue::prepare_lane(root, &directories.inbox_v2)?;
        &directories.inbox_v2
    } else {
        &directories.inbox
    };
    // The cleaned record is durable on the canonical filing before
    // the other filings and the pending copies go, so a crash here
    // leaves a set a rerun can still merge and finish.
    for copy in filings[1..].iter().chain(&pending) {
        agent_queue::queue::remove_queue_copy(&copy.path)?;
    }
    transition(&failed_path, &lane.join(&filename))?;
    let _ = fs::remove_file(failed_path.with_extension("json.error"));
    Ok(())
}

/// Reclassify a failed filing as delivered on transcript proof (#2875): it moves to
/// `processed/` with the proof recorded and `reclassified_at` stamped, so the watcher
/// tells its sender once that it did arrive. Returns whether the filing was there to move.
pub(crate) fn reclassify_failed_delivered(
    root: &Path,
    message_id: &str,
    filing: &Path,
    proof: &str,
    pane: &str,
    runtime: &dyn AgentRuntime,
) -> AgentResult<bool> {
    let waiter = RuntimeWaiter(runtime);
    let _lock = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &waiter,
    )?;
    reclassify_failed_delivered_locked(root, message_id, filing, proof, pane)
}

/// [`reclassify_failed_delivered`] with the queue's delivery lock already held.
fn reclassify_failed_delivered_locked(
    root: &Path,
    message_id: &str,
    filing: &Path,
    proof: &str,
    pane: &str,
) -> AgentResult<bool> {
    let directories = QueueDirectories::new(root);
    if !filing.is_file() {
        return Ok(false);
    }
    // The work the filing held takes its exemption first, since
    // proof can release a queue without any drain running. Every
    // copy is then judged before anything is rewritten: the old
    // scan rewrote an archive as queued, dropped its
    // possibly-submitted flag, and swallowed the duplicate
    // transition's failure, so no later scan would even try it.
    agent_queue::queue::record_delivery_order_holds(&directories)?;
    let copies = agent_queue::queue::queue_copies_for(&directories, message_id)?;
    let filings: Vec<_> = copies
        .iter()
        .filter(|copy| copy.state == agent_queue::queue::MessageState::Failed)
        .cloned()
        .collect();
    if !filings.iter().any(|copy| copy.path == filing) {
        return Ok(false);
    }
    agent_queue::queue::merge_queue_copies(message_id, &copies)?;
    if copies
        .iter()
        .any(|copy| copy.state == agent_queue::queue::MessageState::Processed)
    {
        // The processed record is the proof, whatever look brought
        // the caller here, and the filings beside it are stale.
        return settle_processed_copies_locked(&directories, message_id);
    }
    if let Some(inflight) = copies
        .iter()
        .find(|copy| copy.state == agent_queue::queue::MessageState::Inflight)
    {
        return Err(AgentError::delivery(format!(
            "message {message_id} also stands in flight at {}, so transcript proof can't \
             settle its filings yet; nothing was moved",
            inflight.path.display()
        )));
    }
    let failed_path = filings[0].path.clone();
    let mut document = agent_queue::queue::merge_queue_copies(message_id, &filings)?;
    if document.contains_key("raw_slash") {
        // #2838: a transcript never reclassifies a slash command.
        return Ok(false);
    }
    document.insert("transcript_proof".to_owned(), json!(proof));
    record_verified_submission(&mut document, true);
    record_delivery_proof(&mut document, true, None);
    document.insert("delivery_state".to_owned(), json!("queued"));
    document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
    document.insert("delivery_pane".to_owned(), json!(pane));
    document.insert("reclassified_at".to_owned(), json!(unix_seconds()));
    document.remove("possibly_submitted");
    document.remove("probable_misroute");
    document.remove("recipient_changed");
    agent_queue::queue::ReachedTarget::Proven.record(&mut document, proof);
    strip_paste_stamps(&mut document);
    atomic_json(&failed_path, &Value::Object(document))?;
    // The other filings, a pending duplicate and a cancelled copy
    // go with the move, so proof can't leave a barrier holding
    // beside the processed record it just made.
    agent_queue::queue::transition_into_processed(&directories, &failed_path)?;
    Ok(true)
}

/// Reclassify every failed filing in `root` whose prompt the harness transcript now proves
/// delivered (#2875): unproven filings above all, whose proof may only appear once the
/// busy target's turn reaches the prompt. Returns the identifiers reclassified. A filing
/// that cannot be read or proved stays filed, and one beside a live claim waits for its
/// drain; a settlement that starts and then fails is an error, never a silent skip,
/// because the copies were judged whole before anything moved.
pub(crate) fn reclassify_unproven<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    root: &Path,
    runtime: &dyn AgentRuntime,
) -> AgentResult<Vec<String>> {
    reclassify_unproven_with(
        client,
        info,
        root,
        runtime,
        |root, identifier, filing, proof, pane| {
            reclassify_failed_delivered(root, identifier, filing, proof, pane, runtime)
        },
    )
}

/// [`reclassify_unproven`] for a caller already holding the queue's delivery lock (a
/// drain): the moves take no second lock.
fn reclassify_unproven_locked<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    root: &Path,
    runtime: &dyn AgentRuntime,
) -> AgentResult<Vec<String>> {
    reclassify_unproven_with(
        client,
        info,
        root,
        runtime,
        |root, identifier, filing, proof, pane| {
            reclassify_failed_delivered_locked(root, identifier, filing, proof, pane)
        },
    )
}

fn reclassify_unproven_with<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    root: &Path,
    runtime: &dyn AgentRuntime,
    reclassify: impl Fn(&Path, &str, &Path, &str, &str) -> AgentResult<bool>,
) -> AgentResult<Vec<String>> {
    let directories = QueueDirectories::new(root);
    let mut paths = agent_queue::queue::json_paths(&directories.failed).unwrap_or_default();
    // An acknowledged barrier keeps holding, so proof it arrived must
    // still be able to release it; ordinary archives stay acknowledged.
    for barrier in agent_queue::queue::holding_failed_barriers(&directories) {
        if !paths.contains(&barrier.path) {
            paths.push(barrier.path);
        }
    }
    // One look per identifier, however many filing copies it holds:
    // the merged record decides the proof, and the settlement moves
    // the whole set or refuses it by name.
    let mut identifiers: Vec<String> = Vec::new();
    for path in &paths {
        if let Ok(identifier) = message_id_from_path(path) {
            if !identifiers.contains(&identifier) {
                identifiers.push(identifier);
            }
        }
    }
    let mut reclassified = Vec::new();
    for identifier in identifiers {
        let copies = match agent_queue::queue::queue_copies_for(&directories, &identifier) {
            Ok(copies) => copies,
            Err(error) => {
                // A lone torn filing stays filed, as it always has. An
                // unreadable duplicate beside a readable one refuses
                // by name instead, because proof mustn't outrun it.
                let filename = format!("{identifier}.json");
                let standing = directories
                    .states()
                    .iter()
                    .map(|(directory, _)| directory.join(&filename))
                    .chain(
                        agent_queue::queue::failed_directories(&directories)
                            .into_iter()
                            .skip(1)
                            .map(|directory| directory.join(&filename)),
                    )
                    .filter(|path| fs::symlink_metadata(path).is_ok())
                    .count();
                if standing > 1 {
                    return Err(error.into());
                }
                continue;
            }
        };
        if copies
            .iter()
            .any(|copy| copy.state == agent_queue::queue::MessageState::Inflight)
        {
            continue;
        }
        let filings: Vec<_> = copies
            .iter()
            .filter(|copy| copy.state == agent_queue::queue::MessageState::Failed)
            .cloned()
            .collect();
        let Some(filing) = filings.first() else {
            continue;
        };
        if copies
            .iter()
            .any(|copy| copy.state == agent_queue::queue::MessageState::Processed)
        {
            // No transcript look is owed: the processed record proves
            // the delivery, and the filing beside it is what's stale.
            if reclassify(
                root,
                &identifier,
                &filing.path,
                "the processed record already proves delivery",
                &info.pane_id,
            )? {
                reclassified.push(identifier);
            }
            continue;
        }
        let document = agent_queue::queue::merge_queue_copies(&identifier, &filings)?;
        if document.get("possibly_submitted") != Some(&Value::Bool(true)) {
            continue;
        }
        let (proof, _) = arrival_recheck(client, info, &document, runtime);
        if let Some(proof) = proof {
            if reclassify(root, &identifier, &filing.path, &proof, &info.pane_id)? {
                reclassified.push(identifier);
            }
        }
    }
    Ok(reclassified)
}

/// Queue one prompt and return at once, without draining it (#746 restore-im-back).
///
/// A coordinator message must never sit inside a send for minutes while its target is
/// mid-turn: the prompt is durable in the queue the moment this returns, and the next
/// drain (the target's own service, a later send, `agentctl drain`) types it. The
/// outcome is always `pending` with the prompt's identifier in `pending`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn queue_identified_managed(
    target: &Target,
    root: &Path,
    text: &str,
    not_after: Option<u64>,
    supersede_key: Option<&str>,
    message_id: Option<&str>,
    stamps: &EnqueueStamps,
    kind: SendKind,
) -> AgentResult<QueueResult> {
    let system = SystemRuntime::default();
    // Even a queue-only enqueue waits no longer than the default send
    // deadline for the queue lock (#2036).
    let runtime = UntilRuntime::after(&system, crate::profiles::DEFAULT_SEND_DEADLINE);
    bind_queue_with_runtime(root, target, &runtime, true)?;
    // A same-id resend answers the existing prompt's definite state and queues nothing new
    // (#2874). A failed filing is answered as filed here; the managed queue path rechecks
    // its arrival first, where a client can read the target.
    if let Some(identifier) = message_id {
        refuse_raw_slash_id_mismatch(root, identifier, text, stamps)?;
        if let Some(existing) = existing_id(root, identifier)? {
            return answer_existing_queue_only(root, identifier, existing, &runtime);
        }
    }
    let enqueued = enqueue_internal(
        root,
        text,
        message_id,
        message_id.is_some(),
        not_after,
        false,
        supersede_key,
        &runtime,
        stamps,
        kind,
    )?;
    Ok(QueueResult {
        message_id: enqueued.id.clone(),
        delivered: Vec::new(),
        quarantined: Vec::new(),
        pending: vec![enqueued.id],
        cancelled: Vec::new(),
        unknown: Vec::new(),
        superseded: enqueued.superseded,
        blocked: None,
        blocked_id: None,
        reclassified: Vec::new(),
        outcome: QueueOutcome::Pending,
    })
}

/// One item of agentctl's own internal queue work, under an identifier its
/// caller chose deterministically.
///
/// Every item names its own kind, because a pair isn't one prompt:
/// the teaching behind a slash brief is an orientation and the brief
/// beside it is the work, so no single kind for the whole call could
/// say both. There's no default to inherit one by silence either.
pub(crate) struct InternalQueueItem<'a> {
    pub(crate) id: &'a str,
    pub(crate) text: &'a str,
    pub(crate) stamps: &'a EnqueueStamps,
    pub(crate) kind: SendKind,
}

/// Whether `item` already stands in this queue as itself, for a rerun of
/// [`queue_internal_items`]. The caller holds the delivery lock, so the
/// look needs no retries; the copies readers error on a torn or
/// misnamed duplicate, and the merge errors on copies that aren't one
/// prompt.
fn internal_item_standing(
    directories: &QueueDirectories,
    item: &InternalQueueItem<'_>,
) -> AgentResult<bool> {
    use agent_queue::queue::MessageState;
    // Every copy decides, with any filing counting here however safe
    // an archive reads: an acknowledged failure isn't absent, and
    // queueing the item again beside it would leave two teachings,
    // one of them holding. A claim in flight comes first, then a
    // processed record — which the caller settles against a stale
    // filing — then a filing, a cancelled copy, and pending last.
    let found = match copies_or_lone_archive(directories, item.id)? {
        None => None,
        Some(copies) if copies.is_empty() => None,
        Some(copies) => {
            agent_queue::queue::merge_queue_copies(item.id, &copies)?;
            let filings = copies_in_state(&copies, MessageState::Failed);
            if let Some(copy) = copies_in_state(&copies, MessageState::Inflight)
                .into_iter()
                .next()
            {
                Some((MessageState::Inflight, copy.document))
            } else if let Some(copy) = copies_in_state(&copies, MessageState::Processed)
                .into_iter()
                .next()
            {
                Some((MessageState::Processed, copy.document))
            } else if !filings.is_empty() {
                Some((
                    MessageState::Failed,
                    agent_queue::queue::merge_queue_copies(item.id, &filings)?,
                ))
            } else if let Some(copy) = copies_in_state(&copies, MessageState::Cancelled)
                .into_iter()
                .next()
            {
                Some((MessageState::Cancelled, copy.document))
            } else {
                let pending = copies_in_state(&copies, MessageState::Pending);
                Some((
                    MessageState::Pending,
                    agent_queue::queue::merge_queue_copies(item.id, &pending)?,
                ))
            }
        }
    };
    let Some((state, document)) = found else {
        return Ok(false);
    };
    // An operator's cancel counts as done, whether it set a pending
    // copy aside or released a failed barrier. It never replaces a
    // copy, which is why the mismatch error below doesn't offer it.
    if (state == MessageState::Cancelled
        && document.get("cancel_reason").and_then(Value::as_str) == Some("cancelled"))
        || (state == MessageState::Failed
            && barrier_rank(&document, item.id).is_some()
            && agent_queue::queue::failed_barrier_released(directories, item.id, &document))
    {
        return Ok(true);
    }
    let phase = match state {
        MessageState::Pending => "pending",
        MessageState::Inflight => "inflight",
        MessageState::Processed => "processed",
        MessageState::Failed => "failed",
        MessageState::Cancelled => "cancelled",
    };
    let expected_text = item
        .stamps
        .raw_slash
        .as_ref()
        .and_then(|_| crate::sender_header::validate_raw_slash(item.text).ok());
    let text_matches = agent_queue::text::original(&document)
        == Some(expected_text.as_deref().unwrap_or(item.text));
    let order_matches = match (
        agent_queue::queue::delivery_order_for(&document, item.id),
        &item.stamps.delivery_order,
    ) {
        (None, None) => true,
        (Some(Ok(found)), Some(expected)) => &found == expected,
        _ => false,
    };
    let wrong_lane = item.stamps.delivery_order.is_some()
        && directories
            .inbox_v2
            .join(format!("{}.json", item.id))
            .is_file();
    if !text_matches || !order_matches || wrong_lane {
        return Err(AgentError::delivery(format!(
            "internal queue item {} already stands {phase} with {}, so nothing of this \
             internal work was queued; restore the standing copy, or remove it if \
             this build's copy should win, since cancelling it would do without it \
             rather than replace it",
            item.id,
            if wrong_lane {
                "its delivery order in inbox.v2/, where only one edition can drain it"
            } else if !text_matches {
                "different text"
            } else {
                "a different delivery order"
            }
        )));
    }
    match state {
        MessageState::Pending | MessageState::Inflight | MessageState::Processed => Ok(true),
        MessageState::Failed => Err(AgentError::delivery(format!(
            "internal queue item {} is filed failed ({}), so nothing of this internal \
             work was queued and no queue was carried in behind it; there's no \
             requeue verb, and a same-id resend requeues only on proven \
             non-arrival, which an attempt-bound filing never has{}",
            item.id,
            document
                .get("delivery_error")
                .and_then(Value::as_str)
                .unwrap_or("no error recorded"),
            // Only a barrier can be cancelled out of `failed/`; an
            // ordinary filing answers too late, so don't offer it.
            if barrier_rank(&document, item.id).is_some() {
                "; otherwise cancel it with the Rust edition's cancel verb to \
                 release the queue and do without it"
            } else {
                "; otherwise clear the filing by hand"
            }
        ))),
        MessageState::Cancelled => Err(AgentError::delivery(format!(
            "internal queue item {} was set aside as {}, which wasn't an operator's \
             cancel, so nothing of this internal work was queued; restore the \
             standing copy or remove it, since a cancel answers already cancelled",
            item.id,
            document
                .get("cancel_reason")
                .and_then(Value::as_str)
                .unwrap_or("cancelled")
        ))),
    }
}

/// Queue agentctl's own items in order, under one delivery-lock
/// acquisition, and say for each whether this call wrote it.
///
/// This bypasses every managed-send gate on purpose, because the caller
/// owns the lifecycle lock and the work must land whatever the record
/// says: a paused lane still gets its teaching queued, and simply
/// doesn't drain until someone resumes it. A rerun after a crash must
/// finish the journal it found, but an identifier standing in some phase
/// isn't automatically this item done: every standing copy is checked
/// before anything is written, and only an exact pending, inflight or
/// processed copy — or one an operator cancelled — counts. A failed copy
/// errors, because carrying the old queue in behind a teaching that
/// didn't land is exactly what the order prevents, and the journal
/// standing with a clear error beats a queue held with no record of why
/// the revive didn't finish. A write that fails stops the rest and names
/// what already stands, so a pair never reads as wholly queued or wholly
/// absent when it's neither.
pub(crate) fn queue_internal_items(
    target: &Target,
    root: &Path,
    items: &[InternalQueueItem<'_>],
) -> AgentResult<Vec<bool>> {
    let system = SystemRuntime::default();
    let runtime = UntilRuntime::after(&system, crate::profiles::DEFAULT_SEND_DEADLINE);
    bind_queue_with_runtime(root, target, &runtime, true)?;
    let _lock = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &RuntimeWaiter(&runtime),
    )?;
    let directories = QueueDirectories::new(root);
    // Every standing copy first, so a bad rerun never leaves half a pair.
    let already: Vec<bool> = items
        .iter()
        .map(|item| internal_item_standing(&directories, item))
        .collect::<AgentResult<_>>()?;
    // A processed item beside a stale filing is done, and the
    // filing mustn't hold the queue this work is about to join.
    for item in items {
        settle_processed_copies_locked(&directories, item.id)?;
    }
    let mut written = Vec::new();
    let mut standing: Vec<&str> = Vec::new();
    for (item, already) in items.iter().zip(already) {
        if already {
            written.push(false);
            standing.push(item.id);
            continue;
        }
        // The lock above is the serialization, so the enqueue takes no
        // second one: the delivery lock isn't re-entrant, and a nested
        // take would wait on this very call until its deadline.
        match enqueue_internal(
            root,
            item.text,
            Some(item.id),
            false,
            None,
            false,
            None,
            &runtime,
            item.stamps,
            item.kind,
        ) {
            Ok(_) => {
                written.push(true);
                standing.push(item.id);
            }
            Err(error) => {
                return Err(AgentError::delivery(format!(
                    "queueing {} failed: {error}; {}",
                    item.id,
                    if standing.is_empty() {
                        "nothing of this internal work was queued".to_owned()
                    } else {
                        format!(
                            "{} already stand(s) in the queue, so a rerun finishes the rest \
                             rather than queueing anything twice",
                            standing.join(", ")
                        )
                    }
                )));
            }
        }
    }
    Ok(written)
}

/// The delivery lock of a managed queue, for a caller that must move
/// several items in without a drain reading a half-copied one (a revive's
/// carry). The caller owns the lifecycle lock; this only serializes the
/// queue itself.
pub(crate) fn lock_managed_queue(root: &Path) -> AgentResult<agent_queue::fsio::HeldLock> {
    let system = SystemRuntime::default();
    let runtime = UntilRuntime::after(&system, crate::profiles::DEFAULT_SEND_DEADLINE);
    prepare(root)?;
    Ok(agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &RuntimeWaiter(&runtime),
    )?)
}

/// The queue-only answer for a same-id resend: the existing prompt's state, nothing queued
/// or typed by this call.
fn answer_existing_queue_only(
    root: &Path,
    message_id: &str,
    existing: ExistingId,
    runtime: &dyn AgentRuntime,
) -> AgentResult<QueueResult> {
    match existing {
        ExistingId::Delivered => {
            settle_processed_copies(root, message_id, runtime)?;
            Ok(delivered_result(message_id))
        }
        ExistingId::Pending => Ok(QueueResult {
            message_id: message_id.to_owned(),
            delivered: Vec::new(),
            quarantined: Vec::new(),
            pending: vec![message_id.to_owned()],
            cancelled: Vec::new(),
            unknown: Vec::new(),
            superseded: Vec::new(),
            blocked: None,
            blocked_id: None,
            reclassified: Vec::new(),
            outcome: QueueOutcome::Pending,
        }),
        ExistingId::Inflight => Err(AgentError::Pending(UndeliveredMessage {
            message: format!(
                "message {message_id} is already in flight: a drain is typing it now; nothing \
                 new was queued"
            ),
            message_id: message_id.to_owned(),
            artifact: root.join("inflight").join(format!("{message_id}.json")),
            still_queued: true,
            blocked_id: None,
        })),
        ExistingId::Failed { path, document } => {
            Err(failed_existing_error(&path, message_id, &document, None))
        }
        ExistingId::Cancelled(document) => {
            Err(cancelled_existing_error(root, message_id, &document))
        }
    }
}

/// The error answering a same-id resend of a set-aside prompt: its definite state, with
/// nothing typed.
fn cancelled_existing_error(
    root: &Path,
    message_id: &str,
    document: &Map<String, Value>,
) -> AgentError {
    let reason = format!(
        "{}: {}",
        document
            .get("cancel_reason")
            .and_then(Value::as_str)
            .unwrap_or("cancelled"),
        document
            .get("cancel_detail")
            .and_then(Value::as_str)
            .unwrap_or_default()
    );
    AgentError::delivery(format!(
        "message {message_id} was set aside untyped ({reason}); it is retained under \
         {}/cancelled and nothing new was queued",
        root.display()
    ))
}

/// The error answering a same-id resend of a failed filing that stays filed: the filing's
/// verdict and resend decision, with the recheck's evidence when one ran. Types nothing.
pub(crate) fn failed_existing_error(
    filing: &Path,
    message_id: &str,
    document: &Map<String, Value>,
    recheck: Option<&Reach>,
) -> AgentError {
    let detail = document
        .get("delivery_error")
        .and_then(Value::as_str)
        .unwrap_or("unknown delivery failure");
    let (verdict, evidence) = match recheck {
        Some(reach) => (Some(reach.verdict), reach.evidence.clone()),
        None => (
            agent_queue::queue::ReachedTarget::from_document(document),
            document
                .get("reached_pane_evidence")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ),
    };
    let decision = match verdict {
        Some(agent_queue::queue::ReachedTarget::Proven) => {
            "it reached the target pane, so it was not requeued: sending it again would \
             duplicate it"
        }
        Some(agent_queue::queue::ReachedTarget::ProvenNot) => "it never reached the target pane",
        Some(agent_queue::queue::ReachedTarget::Unproven) => {
            "whether it reached the target pane is unproven, so it was not requeued: resend \
             under this same id to recheck, never under a new id"
        }
        None => {
            "this filing records no reach verdict, so it was not requeued: resend under this \
             same id to recheck, never under a new id"
        }
    };
    AgentError::PossiblySubmitted(UndeliveredMessage {
        message: format!(
            "message {message_id} was already filed failed: {detail}; {decision}{}; it is \
             retained under {} and nothing new was typed",
            if evidence.is_empty() {
                String::new()
            } else {
                format!(" ({evidence})")
            },
            filing.parent().unwrap_or(filing).display()
        ),
        message_id: message_id.to_owned(),
        artifact: filing.to_owned(),
        still_queued: false,
        blocked_id: None,
    })
}

/// Answer a send naming an existing explicit id (#2874): the id's current definite state,
/// typing nothing new. A pending prompt is drained (its one queued copy is typed, once); a
/// failed filing is rechecked and requeued under the same id only on proven non-arrival,
/// then drained; a filing the transcript now proves delivered is reclassified and answered
/// delivered.
#[allow(clippy::too_many_arguments)]
fn answer_existing_id<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    message_id: &str,
    existing: ExistingId,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
    allow_legacy_workspace_binding: bool,
    priority: bool,
) -> AgentResult<QueueResult> {
    match existing {
        ExistingId::Delivered => {
            settle_processed_copies(root, message_id, runtime)?;
            Ok(delivered_result(message_id))
        }
        ExistingId::Pending => {
            let result = drain_with_runtime_binding(
                client,
                target,
                root,
                options,
                runtime,
                allow_legacy_workspace_binding,
                priority.then(|| message_id.to_owned()),
            )?;
            send_outcome(root, message_id.to_owned(), result)
        }
        ExistingId::Inflight => Err(AgentError::Pending(UndeliveredMessage {
            message: format!(
                "message {message_id} is already in flight: a drain is typing it now; nothing \
                 new was queued"
            ),
            message_id: message_id.to_owned(),
            artifact: root.join("inflight").join(format!("{message_id}.json")),
            still_queued: true,
            blocked_id: None,
        })),
        ExistingId::Cancelled(document) => {
            Err(cancelled_existing_error(root, message_id, &document))
        }
        ExistingId::Failed { path, document } => {
            // The recheck needs the target as it is now; a target that cannot be resolved
            // cannot prove non-arrival, so the filing stands and is answered as filed.
            let Ok(info) = resolve_target_with_runtime(client, target, runtime) else {
                return Err(failed_existing_error(
                    &path,
                    message_id,
                    &document,
                    Some(&Reach::unproven(
                        "the target could not be resolved to recheck arrival, so the                          filing stands unrequeued"
                            .to_owned(),
                    )),
                ));
            };
            let (proof, reach) = arrival_recheck(client, &info, &document, runtime);
            if let Some(proof) = proof {
                reclassify_failed_delivered(
                    root,
                    message_id,
                    &path,
                    &proof,
                    &info.pane_id,
                    runtime,
                )?;
                return Ok(delivered_result(message_id));
            }
            if reach.verdict == agent_queue::queue::ReachedTarget::ProvenNot {
                // Proven non-arrival: the same id goes back to pending and this send drains
                // it, so the prompt is typed once, under the id its sender already holds.
                requeue_failed_id(root, message_id, &path, runtime)?;
                let result = drain_with_runtime_binding(
                    client,
                    target,
                    root,
                    options,
                    runtime,
                    allow_legacy_workspace_binding,
                    priority.then(|| message_id.to_owned()),
                )?;
                return send_outcome(root, message_id.to_owned(), result);
            }
            // Record the recheck's verdict on the filing it read when it
            // decides more than the filing recorded, so the receipt and
            // the sender's notice quote it. The archive copy is that
            // filing for an acknowledged barrier; writing `failed/`
            // instead would duplicate it and leave the archive holding.
            if agent_queue::queue::ReachedTarget::from_document(&document) != Some(reach.verdict) {
                let mut updated = document.clone();
                reach.record(&mut updated, &info.pane_id);
                // The merged record lands on the canonical copy and
                // the duplicates it absorbed go, so a later look
                // can't read an archive's older verdict back in.
                let locked = agent_queue::queue::directory_identity(root).and_then(|identity| {
                    agent_queue::queue::lock_delivery(root, identity, &RuntimeWaiter(runtime))
                });
                if let Ok(_lock) = locked {
                    if atomic_json(&path, &Value::Object(updated)).is_ok() {
                        if let Ok(copies) = agent_queue::queue::failed_filings_for(
                            &QueueDirectories::new(root),
                            message_id,
                        ) {
                            for copy in copies.iter().filter(|copy| copy.path != path) {
                                let _ = agent_queue::queue::remove_queue_copy(&copy.path);
                            }
                        }
                    }
                }
            }
            Err(failed_existing_error(
                &path,
                message_id,
                &document,
                Some(&reach),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn send_identified_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    message_id: &str,
    supersede_key: Option<&str>,
    stamps: &EnqueueStamps,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime_binding(
        client,
        target,
        root,
        text,
        options,
        Some(message_id),
        supersede_key,
        (&SystemRuntime::default(), true),
        false,
        stamps,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn send_identified_managed_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    runtime: &dyn AgentRuntime,
    message_id: Option<&str>,
    supersede_key: Option<&str>,
    stamps: &EnqueueStamps,
) -> AgentResult<QueueResult> {
    send_identified_with_runtime_binding(
        client,
        target,
        root,
        text,
        options,
        message_id,
        supersede_key,
        (runtime, true),
        false,
        stamps,
    )
}

#[allow(clippy::too_many_arguments)]
fn send_identified_with_runtime_binding<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    text: &str,
    options: DrainOptions,
    message_id: Option<&str>,
    supersede_key: Option<&str>,
    runtime_and_binding_mode: (&dyn AgentRuntime, bool),
    priority: bool,
    stamps: &EnqueueStamps,
) -> AgentResult<QueueResult> {
    let (runtime, allow_legacy_workspace_binding) = runtime_and_binding_mode;
    // Every wait in a send ends at its deadline, the enqueue's queue-lock
    // wait included (#2036 agentctl-send-timeout-inotify-wait): a plain
    // system runtime never reports cancelled, so a contended enqueue
    // could wait for hours past --deadline behind a long drain.
    let deadline_runtime;
    let runtime = match options.deadline {
        Some(limit) => {
            deadline_runtime = UntilRuntime::after(runtime, limit);
            &deadline_runtime as &dyn AgentRuntime
        }
        None => runtime,
    };
    bind_queue_with_runtime(root, target, runtime, allow_legacy_workspace_binding)?;
    // A send naming an existing explicit id answers that id's definite state and types
    // nothing new (#2874): a duplicate-id refusal told the sender nothing, and a resend
    // under a new id could type the prompt twice.
    if let Some(identifier) = message_id {
        refuse_raw_slash_id_mismatch(root, identifier, text, stamps)?;
        if let Some(existing) = existing_id(root, identifier)? {
            return answer_existing_id(
                client,
                target,
                root,
                identifier,
                existing,
                options,
                runtime,
                allow_legacy_workspace_binding,
                priority,
            );
        }
    }
    // Explicit IDs serialize their cross-directory check against delivery transitions. Generated
    // identifiers plus no-replace creation need not wait behind a long-running drain. The drain and terminal-artifact inspection below resolve any message
    // consumed by another sender between these phases.
    let enqueued = match enqueue_internal(
        root,
        text,
        message_id,
        message_id.is_some(),
        options.not_after,
        options.raw_prompt,
        supersede_key,
        runtime,
        stamps,
        options.send_kind,
    ) {
        Ok(enqueued) => enqueued,
        Err(error) if runtime.cancelled() => {
            // The deadline ended the enqueue's lock wait (#2036): the
            // prompt was not queued by this call, and any copy already
            // queued under this id is intact — name how to check or
            // cancel it instead of waiting past the deadline. Whether a
            // copy is queued is read from the queue itself (#2874): with
            // one queued, a resend under a new id would deliver it twice,
            // so this ending is never safe to retry.
            let identifier = message_id.unwrap_or_default();
            return Err(AgentError::Pending(UndeliveredMessage {
                message: format!(
                    "send gave up at its deadline waiting to queue the prompt: {error}; \
                     the queued item (if any) is intact and was not duplicated: check it \
                     with `agentctl status` for this agent, or retire it with \
                     `agentctl queue retire` / `agentctl cancel` naming id {identifier:?}"
                ),
                message_id: identifier.to_owned(),
                artifact: root.to_path_buf(),
                still_queued: id_still_queued(root, identifier),
                blocked_id: None,
            }));
        }
        Err(error) => {
            // A concurrent sender queued this explicit id between the look above and the
            // enqueue: answer its state, as the look would have.
            if let Some(identifier) = message_id {
                refuse_raw_slash_id_mismatch(root, identifier, text, stamps)?;
                if let Ok(Some(existing)) = existing_id(root, identifier) {
                    return answer_existing_id(
                        client,
                        target,
                        root,
                        identifier,
                        existing,
                        options,
                        runtime,
                        allow_legacy_workspace_binding,
                        priority,
                    );
                }
            }
            return Err(error);
        }
    };
    let identifier = enqueued.id;
    let mut result = match drain_with_runtime_binding(
        client,
        target,
        root,
        options,
        runtime,
        allow_legacy_workspace_binding,
        priority.then(|| identifier.clone()),
    ) {
        Ok(result) => result,
        Err(error)
            if !matches!(
                error,
                AgentError::Pending(_) | AgentError::PossiblySubmitted(_)
            ) =>
        {
            // The drain failed before judging this prompt (a binding or lock failure): the
            // prompt's own state decides the answer, so a prompt still queued is reported
            // queued, never as safely retryable (#2874). A drain error that already
            // judged the prompt (possibly submitted after typing, say) stands as it is.
            let unjudged = QueueResult {
                message_id: identifier.clone(),
                delivered: Vec::new(),
                quarantined: Vec::new(),
                pending: Vec::new(),
                cancelled: Vec::new(),
                unknown: Vec::new(),
                superseded: Vec::new(),
                blocked: None,
                blocked_id: None,
                reclassified: Vec::new(),
                outcome: QueueOutcome::Pending,
            };
            return match send_outcome(root, identifier.clone(), unjudged) {
                Err(outcome @ (AgentError::Pending(_) | AgentError::PossiblySubmitted(_))) => {
                    Err(outcome)
                }
                _ => Err(error),
            };
        }
        Err(error) => return Err(error),
    };
    result.superseded = enqueued.superseded;
    send_outcome(root, identifier, result)
}

/// Drain again for a send whose prompt `identifier` is already queued, and judge that prompt as
/// the send that queued it does (#703 send-lock-free-wait): a manager that waited for readiness
/// holding no lock takes its locks again and calls this. `priority` drains only that prompt, as
/// an urgent send does.
pub(crate) fn redrain_for_send_managed<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    options: DrainOptions,
    identifier: &str,
    priority: bool,
) -> AgentResult<QueueResult> {
    let result = drain_with_runtime_binding(
        client,
        target,
        root,
        options,
        &SystemRuntime::default(),
        true,
        priority.then(|| identifier.to_owned()),
    )?;
    send_outcome(root, identifier.to_owned(), result)
}

/// The words a drain's readiness timeout uses: the pane was not ready yet.
const NOT_READY: &str = "did not become idle/done within";
/// The words a drain wraps a readiness wait in when the send's hard deadline
/// cut it short: the pane was not ready yet, exactly as [`NOT_READY`] says.
const DEADLINE_PASSED_WAITING_READY: &str =
    "the send deadline passed while waiting for the pane to become ready";
/// The words a drain uses when its deadline passes before it starts the
/// next prompt: nothing was typed, and no readiness verdict was reached.
const DRAIN_DEADLINE_PASSED: &str = "deadline passed; the rest stay pending";
/// The words a drain uses when the caller's cancellation cuts a wait short
/// before anything was typed: each names the real wait (#1775), and
/// [`classify_pending`] reads the same constants, so writer and reader
/// cannot drift apart.
const CANCELLED_WAITING_HERDR: &str =
    "cancelled while waiting for Herdr (pane resolution or readiness); nothing was typed";
const CANCELLED_WAITING_COMPOSER: &str =
    "cancelled while waiting for the composer to clear; nothing was typed";
const CANCELLED_WAITING_TARGET_LOCK: &str =
    "cancelled while waiting for the pane's host-wide target lock; nothing was typed";
const CANCELLED_WAITING_QUEUE_LOCK: &str =
    "cancelled while waiting for a lock of queue; nothing was typed";
/// The words a drain uses when another holder kept the queue or pane lock past its bound.
const LOCK_BOUND_HELD: &str = "stayed held for the drain's";
/// The words a drain uses when a slow Herdr, not another holder, used up its lock bound.
const PROBE_CUT_SHORT: &str = "looking up the pane took longer than the drain's lock bound";

/// What a wait for a pane's host-wide target lock calls itself in its error
/// ("cancelled while waiting to lock interactive-agent target: ..."), so a drain names that lock
/// rather than blaming a lock of its queue (#2575 agentctl-lib-tests-parallel-flake).
const TARGET_LOCK_WAIT: &str = "interactive-agent target";

/// Whether a pending outcome (a drain's `blocked`, or a send's pending message) only says the
/// pane was not ready yet, or that another drain held a lock, so that probing again later can
/// type the prompt (#703 send-lock-free-wait). A blocked pane, a refused paste or an open
/// dialog is not retried: it needs someone's attention.
pub(crate) fn pending_retryable(detail: &str) -> bool {
    detail.contains(NOT_READY)
        || detail.contains(LOCK_BOUND_HELD)
        || detail.contains(PROBE_CUT_SHORT)
}

/// Whether `next`, the outcome of a later probe, only says that it was cut short, while `known`
/// already names a lock another sender held: then `known` stays the reason (#700).
pub(crate) fn known_reason_stands(known: &str, next: &str) -> bool {
    known.contains(LOCK_BOUND_HELD)
        && next.contains(PROBE_CUT_SHORT)
        && !next.contains(LOCK_BOUND_HELD)
}

/// Why a prompt is pending, as a structured decision for callers that would
/// act on it (#2683): classified here, beside the wordings that produce the
/// reasons, so no caller pattern-matches raw sentences of its own. Only
/// `NotReady` is a busy pane an interrupt can help.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingReason {
    /// The pane was not ready yet: a busy pane, the one reason to interrupt.
    NotReady,
    /// Another holder kept a lock past its bound, a drain yielded to a
    /// priority waiter, or the bound ran out in a slow Herdr call, which says
    /// nothing about the pane: interrupting the turn cannot help and must not fire.
    LockWait,
    /// Anything else (a blocked pane, a refused paste, an open dialog): a
    /// person's attention, not an interrupt.
    Other,
}

/// The wording a lock wait uses when another operation holds the lock (written
/// by the sender that reports it, classified by [`classify_pending`]): shared,
/// never copied, so the two cannot drift apart (#2683 delta review 3).
pub(crate) const LOCKED_BY_ANOTHER_OPERATION: &str = "stayed locked by another operation until the";
/// The wording a drain uses when it yields its agent's lock to a ranked
/// waiter at or above its own rank (written by the drain, classified by
/// [`classify_pending`]). The wording itself keeps its old name for readers
/// that already know it (#2834).
pub(crate) const YIELDING_TO_A_PRIORITY_WAITER: &str =
    "yielding the agent lock to a priority waiter";

pub(crate) fn classify_pending(detail: &str) -> PendingReason {
    // A lock held past its bound, a lock another operation kept until the
    // send deadline, and a drain yielding to a priority waiter are lock
    // waits however the drain wrapped them: the readiness-deadline wrapper
    // (`DEADLINE_PASSED_WAITING_READY`) wraps the inner error verbatim, so
    // a held lock the deadline also cut short arrives as wrapper-plus-lock
    // text, and interrupting that pane helps nothing (#2683 d8 MUST 1).
    if detail.contains(LOCK_BOUND_HELD)
        || detail.contains(LOCKED_BY_ANOTHER_OPERATION)
        || detail.contains(YIELDING_TO_A_PRIORITY_WAITER)
        || detail.contains(PROBE_CUT_SHORT)
    {
        return PendingReason::LockWait;
    }
    // The deadline wrapper outranks the cancelled-lock wordings its
    // inner error may name, but not because it is a readiness verdict:
    // the wrapper is written only when the drain's deadline has passed,
    // and its inner error may be exactly the cancelled target- or
    // queue-lock wait that deadline produced, which proves nothing
    // about the pane. Classifying it `NotReady` is safe only because
    // the urgent caller checks its remaining deadline after classifying
    // and presses nothing once that total is spent — deadline expiry,
    // not a proven busy pane, is the safety argument (#2683 d10).
    if detail.contains(DEADLINE_PASSED_WAITING_READY)
        || detail.contains(DRAIN_DEADLINE_PASSED)
        || detail.contains(NOT_READY)
        || detail.contains(CANCELLED_WAITING_HERDR)
        || detail.contains(CANCELLED_WAITING_COMPOSER)
    {
        PendingReason::NotReady
    } else if detail.contains(CANCELLED_WAITING_TARGET_LOCK)
        || detail.contains(CANCELLED_WAITING_QUEUE_LOCK)
    {
        PendingReason::LockWait
    } else {
        PendingReason::Other
    }
}

/// Whether the pending prompt `identifier` has used up `max_attempts`, so that probing again
/// cannot type it (#703 send-lock-free-wait).
pub(crate) fn pending_out_of_attempts(root: &Path, identifier: &str, max_attempts: u64) -> bool {
    let filename = format!("{identifier}.json");
    [root.join("inbox"), root.join(agent_queue::queue::INBOX_V2)]
        .into_iter()
        .map(|inbox| inbox.join(&filename))
        .find_map(|path| {
            load_message(&path)
                .ok()
                .and_then(|document| delivery_attempts(&document, &path).ok())
        })
        .is_some_and(|attempts| attempts >= max_attempts)
}

/// How a send's own prompt `identifier` came out of the drain that produced `result`.
fn send_outcome(root: &Path, identifier: String, result: QueueResult) -> AgentResult<QueueResult> {
    let filename = format!("{identifier}.json");
    let cancelled_path = root.join(agent_queue::queue::CANCELLED).join(&filename);
    if result.cancelled.contains(&identifier) || fs::symlink_metadata(&cancelled_path).is_ok() {
        let reason = load_message(&cancelled_path)
            .ok()
            .map(|document| {
                format!(
                    "{}: {}",
                    document
                        .get("cancel_reason")
                        .and_then(Value::as_str)
                        .unwrap_or("cancelled"),
                    document
                        .get("cancel_detail")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                )
            })
            .unwrap_or_else(|| "cancelled".to_owned());
        return Err(AgentError::delivery(format!(
            "message {identifier} was set aside untyped ({reason}); it is retained under {}/cancelled",
            root.display()
        )));
    }
    let failed_path = root.join("failed").join(&filename);
    if result.quarantined.contains(&identifier) || fs::symlink_metadata(&failed_path).is_ok() {
        let detail = load_message(&failed_path)
            .ok()
            .and_then(|document| {
                document
                    .get("delivery_error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "unknown delivery failure".to_owned());
        // Filed because its text can never be typed: nothing was, and sending the same text
        // again would be refused the same way (#2804).
        if agent_queue::text::is_undeliverable(&detail) {
            return Err(AgentError::delivery(format!(
                "message {identifier} is undeliverable and was filed under {}/failed: {detail}",
                root.display()
            )));
        }
        return Err(AgentError::PossiblySubmitted(UndeliveredMessage {
            message: format!(
                "message {identifier} has an ambiguous outcome after one injection: {detail}; it is retained under {}/failed",
                root.display()
            ),
            message_id: identifier,
            artifact: failed_path,
            still_queued: false,
            blocked_id: result.blocked_id.clone(),
        }));
    }
    let inflight_path = root.join("inflight").join(&filename);
    if fs::symlink_metadata(&inflight_path).is_ok() {
        return Err(AgentError::PossiblySubmitted(UndeliveredMessage {
            message: format!(
                "message {identifier} remains behind the durable inflight barrier; automatic resubmission is unsafe"
            ),
            message_id: identifier,
            artifact: inflight_path,
            still_queued: false,
            blocked_id: result.blocked_id.clone(),
        }));
    }
    let inbox_path = [root.join("inbox"), root.join(agent_queue::queue::INBOX_V2)]
        .into_iter()
        .map(|inbox| inbox.join(&filename))
        .find(|path| fs::symlink_metadata(path).is_ok())
        .unwrap_or_else(|| root.join("inbox").join(&filename));
    if result.pending.contains(&identifier) || fs::symlink_metadata(&inbox_path).is_ok() {
        return Err(AgentError::Pending(UndeliveredMessage {
            message: format!(
                "message {identifier} remains pending without consuming a retry attempt: {}",
                result
                    .blocked
                    .as_deref()
                    .unwrap_or("unknown readiness failure")
            ),
            message_id: identifier.clone(),
            artifact: inbox_path,
            still_queued: true,
            blocked_id: result.blocked_id.clone(),
        }));
    }
    let processed_path = root.join("processed").join(&filename);
    if !result.delivered.contains(&identifier) && fs::symlink_metadata(&processed_path).is_err() {
        return Err(AgentError::delivery(format!(
            "message {identifier} disappeared without a durable terminal artifact"
        )));
    }
    let mut delivered = result.delivered;
    if !delivered.contains(&identifier) {
        delivered.push(identifier.clone());
    }
    Ok(QueueResult {
        message_id: identifier,
        delivered,
        quarantined: result.quarantined,
        pending: result.pending,
        cancelled: result.cancelled,
        unknown: Vec::new(),
        superseded: result.superseded,
        blocked: result.blocked,
        blocked_id: result.blocked_id,
        reclassified: result.reclassified,
        outcome: QueueOutcome::Delivered,
    })
}

/// Read validated live-agent and queue state without creating or changing queue files.
pub fn status<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
) -> AgentResult<QueueStatus> {
    status_with_binding_mode(client, target, root, false)
}

/// Repair phase/lane subdirectories a careless creator left group- or
/// other-readable (0755) — the one safe repair (owned by the caller, not
/// writable by others) — so a queue with such a subdirectory stays
/// reachable instead of refusing every operation. The queue root, a
/// symlink, a foreign-owned or group-writable directory still refuses in
/// [`validate_existing_queue`], and this creates nothing.
fn repair_queue_subdirs(root: &Path) {
    let directories = QueueDirectories::new(root);
    for directory in directories.all().into_iter().chain(directories.lanes()) {
        if fs::symlink_metadata(directory).is_ok() {
            let _ = agent_queue::fsio::repair_private_directory(directory, "queue state directory");
        }
    }
}

fn status_with_binding_mode<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    allow_legacy_workspace_binding: bool,
) -> AgentResult<QueueStatus> {
    status_with_binding_mode_resolved(client, target, root, allow_legacy_workspace_binding, None)
}

/// The managed-binding status read with the caller's own resolve of `target`, for a
/// probe that already resolved it (#2573 agentctl-list-fast): resolving
/// twice per agent doubled the per-agent Herdr calls, and each resolve
/// scans every live pane. The binding validation still runs here, before
/// the pre-resolved pane info is used.
pub(crate) fn status_managed_resolved<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    resolved: AgentPaneInfo,
) -> AgentResult<QueueStatus> {
    status_with_binding_mode_resolved(client, target, root, true, Some(resolved))
}

fn status_with_binding_mode_resolved<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    root: &Path,
    allow_legacy_workspace_binding: bool,
    resolved: Option<AgentPaneInfo>,
) -> AgentResult<QueueStatus> {
    repair_queue_subdirs(root);
    validate_existing_queue(root)?;
    validate_existing_binding(root, target, allow_legacy_workspace_binding)?;
    let info = match resolved {
        Some(info) => info,
        None => resolve_target(client, target)?,
    };
    let directories = QueueDirectories::new(root);
    // Surface why an unreadable composer holds its prompts: the recorded
    // `delivery_error` of each pending prompt that carries the kind.
    let mut composer_unreadable = Vec::new();
    // And a pane that has not drawn a paste agentctl typed (#1085).
    let mut input_stalled = Vec::new();
    if let Ok(paths) = pending_in_queue_order(&directories) {
        for path in paths {
            let Ok(document) = load_message(&path) else {
                continue;
            };
            let Some(detail) = document.get("delivery_error").and_then(Value::as_str) else {
                continue;
            };
            let stalled = document.contains_key("stranded_at")
                && crate::submission::is_input_stalled(detail)
                && !crate::submission::is_late_paste_lost(detail);
            if !stalled && !crate::submission::is_composer_unreadable(detail) {
                continue;
            }
            let Ok(filename_id) = message_id_from_path(&path) else {
                continue;
            };
            let message_id = document
                .get("id")
                .and_then(Value::as_str)
                .map_or(filename_id, str::to_owned);
            if stalled {
                input_stalled.push(InputStalledPending {
                    message_id,
                    stranded_at: document
                        .get("stranded_at")
                        .and_then(Value::as_f64)
                        .map(|seconds| seconds.max(0.0) as u64),
                    delivery_error: detail.to_owned(),
                });
                continue;
            }
            composer_unreadable.push(ComposerUnreadablePending {
                message_id,
                delivery_error: detail.to_owned(),
            });
        }
    }
    // #1372: the oldest pending chat prompt's age, for other senders' caps.
    // #1479: the same for the oldest pending prompt of any kind.
    let mut oldest_chat_queued: Option<u64> = None;
    let mut oldest_queued: Option<u64> = None;
    if let Ok(paths) = pending_in_queue_order(&directories) {
        for path in paths {
            let Ok(document) = load_message(&path) else {
                continue;
            };
            let Ok(identifier) = message_id_from_path(&path) else {
                continue;
            };
            let Some(queued) = document
                .get("queued_at")
                .and_then(Value::as_f64)
                .map(|seconds| (seconds.max(0.0) * 1000.0) as u64)
            else {
                continue;
            };
            oldest_queued = Some(match oldest_queued {
                Some(oldest) => oldest.min(queued),
                None => queued,
            });
            if !owner_prompt(&identifier, &document) {
                continue;
            }
            oldest_chat_queued = Some(match oldest_chat_queued {
                Some(oldest) => oldest.min(queued),
                None => queued,
            });
        }
    }
    // The head-of-line block a working pane makes of an idle-gated slash
    // (#3180), in the order a drain would take the queue.
    let head_of_line_block = (info.status == "working")
        .then(|| {
            let queued: Vec<(String, String, Map<String, Value>)> =
                delivery_ordered(drain_order(pending_in_queue_order(&directories).ok()?))
                    .into_iter()
                    .filter_map(|path| {
                        let document = load_message(&path).ok()?;
                        let filename_id = message_id_from_path(&path).ok()?;
                        let identifier = document
                            .get("id")
                            .and_then(Value::as_str)
                            .map_or_else(|| filename_id.clone(), str::to_owned);
                        Some((filename_id, identifier, document))
                    })
                    .collect();
            queued
                .iter()
                .enumerate()
                .find_map(|(at, (filename_id, identifier, document))| {
                    let command = slash_command(document)?;
                    if raw_prompt(document) && owner_prompt(identifier, document) {
                        return None;
                    }
                    // A slash a barrier holds isn't the head of anything:
                    // nothing behind it may pass it, whatever the scan finds.
                    if !matches!(
                        delivery_order_gate(&directories, filename_id, document),
                        OrderGate::Eligible
                    ) {
                        return None;
                    }
                    let ordinary_behind = queued[at + 1..]
                        .iter()
                        .filter(|(_, _, later)| ordinary_queued(later))
                        .count();
                    if ordinary_behind == 0 {
                        return None;
                    }
                    let reason = document
                        .get("delivery_error")
                        .and_then(Value::as_str)
                        .filter(|recorded| recorded.contains(HEAD_OF_LINE_SLASH_HELD))
                        .map_or_else(
                            || {
                                format!(
                                    "{HEAD_OF_LINE_SLASH_HELD}: slash command {identifier} \
                                 ({command}) waits for an idle pane; ordinary prompts \
                                 behind it pass it"
                                )
                            },
                            str::to_owned,
                        );
                    Some(HeadOfLineBlock {
                        message_id: identifier.clone(),
                        command,
                        ordinary_behind,
                        reason,
                    })
                })
        })
        .flatten();
    let now_millis = agent_queue::queue::now_millis();
    Ok(QueueStatus {
        pane_id: info.pane_id,
        agent: info.agent,
        agent_status: info.status,
        herdr_agent_status: info.reported_status,
        session_agent: info.session_agent,
        session_value: info.session_value,
        workspace_id: info.workspace_id,
        cwd: info.cwd,
        // Pending is every item a drain may still type, in either inbox
        // lane (#1775 (b)): an `inbox.v2/` item is pending, not invisible.
        pending: {
            let mut pending = identifiers_if_directory(&directories.inbox)?;
            pending.extend(identifiers_if_directory(&directories.inbox_v2)?);
            pending.sort();
            pending.dedup();
            pending
        },
        oldest_pending_chat_age_seconds: oldest_chat_queued
            .map(|queued| now_millis.saturating_sub(queued) / 1000),
        oldest_pending_chat_queued_at_millis: oldest_chat_queued,
        oldest_pending_age_seconds: oldest_queued
            .map(|queued| now_millis.saturating_sub(queued) / 1000),
        oldest_pending_queued_at_millis: oldest_queued,
        composer_unreadable,
        input_stalled,
        head_of_line_block,
        inflight: identifiers_if_directory(&directories.inflight)?,
        // A digest item that itself landed in failed/ is not a failed
        // message: never list it as one (#903 follow-up).
        failed: identifiers_if_directory(&directories.failed)?
            .into_iter()
            .filter(|id| !id.starts_with(crate::failed_digest::DIGEST_ID_PREFIX))
            .collect(),
        failed_entries: crate::failed_digest::failed_entries(root),
    })
}

/// Locate one message identifier without scanning a queue directory.
///
/// This is a recovery primitive for durable callers that recorded intent before invoking
/// [`send_identified`]. `None` proves that no artifact with this identifier exists in any queue
/// phase while the caller holds the surrounding agent lifecycle lock.
pub fn message_state(root: &Path, message_id: &str) -> AgentResult<Option<QueueMessageState>> {
    Ok(agent_queue::queue::message_state(root, message_id)?)
}

/// Whether the queue at `root` holds `message_id` processed with proof its
/// submission was admitted (#2615 chat-receipt-reaction-missing), whoever
/// drained it. `Processed` alone is not that proof: an unconfirmed submission
/// confirmed only by a lifecycle working wait is filed processed too. The
/// proof is the drainer's `verified_submission` stamp
/// ([`record_verified_submission`]), or, on a record an older drainer wrote,
/// a `transcript_proof` or a `paste_label`: the label is noted only when the
/// verified path drew the paste in the checked composer, and a filing that
/// reached `processed/` carrying one was verified or transcript-proved, a
/// stranded or unsubmitted paste staying pending or filed failed instead.
/// A headless wrapper's stamps count too (#3321). It writes `started_at`
/// only when the harness started or admitted the input, batch members
/// included, and `recovered: "transcript"` only when the session's own
/// transcript proved a replayed input. A bound headless agent under a TUI
/// target reaches this check rather than the target's receipt-when-started
/// path, so leaving those stamps out cost it every delivery emoji.
/// A prompt in any other phase, an unreadable record, and a record naming
/// another message prove nothing.
pub(crate) fn verified_submission(root: &Path, message_id: &str) -> bool {
    if agent_queue::queue::validate_message_id(message_id).is_err() {
        return false;
    }
    let path = QueueDirectories::new(root)
        .processed
        .join(format!("{message_id}.json"));
    let Ok(document) = load_message(&path) else {
        return false;
    };
    if document.get("id").and_then(Value::as_str) != Some(message_id) {
        return false;
    }
    document.get("verified_submission") == Some(&Value::Bool(true))
        || ["transcript_proof", "paste_label"].iter().any(|field| {
            document
                .get(*field)
                .and_then(Value::as_str)
                .is_some_and(|proof| !proof.is_empty())
        })
        || document
            .get("started_at")
            .and_then(Value::as_f64)
            .is_some_and(|at| at.is_finite() && at > 0.0)
        || document.get("recovered").and_then(Value::as_str) == Some("transcript")
}

/// Whether typing may ever have reached the pending item `document`:
/// a paste stranded in a composer, text recorded as typed, any other
/// typing stamp, or the `possibly_submitted` flag alone (#2838). Such an
/// item is not set aside by the pending bound, whose notice
/// promises the prompt was never typed.
fn ever_typed(document: &Map<String, Value>) -> bool {
    typing_may_have_reached(document)
}

/// Set aside, as `expired`, every queued prompt in `root` that was never typed and was queued
/// at least `bound` ago, or whose own `not_after` passed, by `now_millis` (#2874
/// agentctl-send-pending-no-recipient): a pending prompt ends, never waits forever, and the
/// watcher tells its sender it was never typed, so sending it again is safe. Takes the queue's
/// delivery lock without waiting; a drain holding it sets aside the same prompts itself.
/// Returns the identifiers set aside.
pub(crate) fn expire_pending(
    root: &Path,
    bound: Duration,
    now_millis: u64,
) -> AgentResult<Vec<String>> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(Vec::new());
    }
    agent_queue::queue::validate_existing_queue(root)?;
    let directories = QueueDirectories::new(root);
    /// A lock waiter that gives a contended lock up at once.
    struct NoWait;
    impl agent_queue::fsio::Waiter for NoWait {
        fn cancelled(&self) -> bool {
            true
        }
        fn sleep(&self, _duration: Duration) {}
    }
    let Ok(_lock) = agent_queue::queue::lock_delivery(
        root,
        agent_queue::queue::directory_identity(root)?,
        &NoWait,
    ) else {
        return Ok(Vec::new());
    };
    // The standalone shape stays the identifiers set aside; a set
    // this pass settled against a processed record is the drain's
    // to count, and no drain is running here to count it.
    Ok(expire_pending_locked(root, &directories, bound, now_millis)?.0)
}

/// [`expire_pending`] with the queue's delivery lock already held,
/// also naming the identifiers whose copies settled against a
/// processed record, so the drain counts those delivered rather than
/// letting this pass swallow them.
fn expire_pending_locked(
    root: &Path,
    directories: &QueueDirectories,
    bound: Duration,
    now_millis: u64,
) -> AgentResult<(Vec<String>, Vec<String>)> {
    // A standalone expiry pass records the hold itself, as a drain
    // does before it can settle the barrier.
    agent_queue::queue::record_delivery_order_holds(directories)?;
    let mut expired = Vec::new();
    let mut settled_ids = Vec::new();
    let mut settled: Option<Option<f64>> = None;
    for path in pending_in_queue_order(directories)? {
        let Ok(document) = load_message(&path) else {
            continue;
        };
        let Ok(identifier) = message_id_from_path(&path) else {
            continue;
        };
        // Copies first, as at a claim: an aged prompt that's already
        // delivered, filed, claimed or retired mustn't end as expired
        // untyped work, and two lanes or a safe archive proceed at the
        // canonical copy. A set that refuses stays for the claim,
        // which names the error in the drain result.
        let (path, mut document) = match agent_queue::queue::judge_pending_claim(directories, &path)
        {
            Ok(agent_queue::queue::PendingClaim::Alone) => {
                if fs::symlink_metadata(directories.cancel.join(format!("{identifier}.json")))
                    .is_ok()
                {
                    continue;
                }
                (path, document)
            }
            Ok(agent_queue::queue::PendingClaim::Clear { path, document }) => (path, document),
            Ok(agent_queue::queue::PendingClaim::Settled) => {
                settled_ids.push(identifier);
                continue;
            }
            Ok(
                agent_queue::queue::PendingClaim::Held(_)
                | agent_queue::queue::PendingClaim::Retired { .. },
            )
            | Err(_) => continue,
        };
        if ever_typed(&document) {
            continue;
        }
        let own =
            agent_queue::queue::set_aside_reason(directories, &identifier, &document, now_millis)
                .filter(|(reason, _)| *reason == "expired");
        let detail = match own {
            Some((_, detail)) => Some(detail),
            // The pending bound never ends an ordering item, or work a
            // barrier holds or has held. A paused or long-blocked lane
            // would otherwise lose its teaching after the bound and then
            // drain its queue untaught, which is the failure the order
            // exists to prevent, and a failed barrier can hold carried
            // work for as long as an operator takes to answer it. The
            // held stamp is what survives the barrier, so cancelling it
            // can't expire the work it was meant to release. An item's
            // own not_after above still ends it, because that deadline
            // was its writer's explicit word.
            None if document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                || agent_queue::queue::delivery_order_held(&document)
                || matches!(
                    delivery_order_gate(directories, &identifier, &document),
                    OrderGate::Held(_)
                ) =>
            {
                None
            }
            None => document
                .get("queued_at")
                .and_then(Value::as_f64)
                .filter(|queued_at| *queued_at + bound.as_secs_f64() <= now_millis as f64 / 1000.0)
                .map(|queued_at| {
                    format!(
                        "pending_expiry: queued {:.0} s before, past the registry's \
                         pending_expiry_seconds of {}; never typed",
                        now_millis as f64 / 1000.0 - queued_at,
                        bound.as_secs()
                    )
                }),
        };
        // A barrier that settled under a build that wrote no held stamp
        // still held this work, and its settled artifact says when.
        // Only work the bound would set aside pays for that scan, and
        // the stamp lands now so later passes and receipts agree.
        if detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with("pending_expiry:"))
        {
            let latest = *settled
                .get_or_insert_with(|| agent_queue::queue::latest_settled_barrier(directories));
            if agent_queue::queue::settled_barrier_held(&document, latest) {
                document.insert(
                    agent_queue::queue::DELIVERY_ORDER_HELD_AT.to_owned(),
                    json!(now_millis as f64 / 1000.0),
                );
                atomic_json(&path, &Value::Object(document))?;
                continue;
            }
        }
        if let Some(detail) = detail {
            expired.push(agent_queue::queue::set_aside(
                root,
                directories,
                &path,
                document,
                "expired",
                &detail,
            )?);
        }
    }
    Ok((expired, settled_ids))
}

/// `agentctl receipt` exit status for a prompt still in transit (pending or inflight).
pub const RECEIPT_IN_TRANSIT: i32 = crate::error::EXIT_BUSY;
/// `agentctl receipt` exit status for a prompt filed failed: its `resend` field decides.
pub const RECEIPT_FAILED: i32 = crate::error::EXIT_TIMEOUT;
/// `agentctl receipt` exit status for a prompt set aside untyped.
pub const RECEIPT_SET_ASIDE: i32 = 65;
/// `agentctl receipt` exit status for an identifier this queue never held.
pub const RECEIPT_UNKNOWN: i32 = 1;

/// Where the prompt `message_id` ended in the queue at `root`, as one definite state for its
/// sender (#2874 agentctl-send-pending-no-recipient): `delivered` (with the pane it reached and
/// what proved it), `pending` or `inflight` (still in transit), `failed` (with the reason and
/// whether it reached the target pane), `cancelled` (set aside untyped, with the reason), or
/// `unknown`. `resend` says what the sender should do. Read-only: the queue is not changed and
/// no lock is taken, so a drain moving the item meanwhile shows on the next read. Returns the
/// document and its exit status ([`RECEIPT_IN_TRANSIT`], [`RECEIPT_FAILED`],
/// [`RECEIPT_SET_ASIDE`], [`RECEIPT_UNKNOWN`], or 0 for delivered).
pub fn receipt(root: &Path, message_id: &str) -> AgentResult<(Value, i32)> {
    let (document, code, _) = receipt_for(root, message_id, ReceiptContext::Pane)?;
    Ok((document, code))
}

/// [`receipt`] for the queue `context` names, with what a delivery
/// order holding the prompt needs beside the document. The wrapper
/// honours an item's own `not_after` but doesn't enforce the registry's
/// pending bound, so ordinary headless work has no deadline to promise
/// beyond a valid `not_after`; the other contexts share the pane
/// reader and differ only in the escape their words may promise. The
/// classification stays out of the JSON: the managed receipt spends it
/// on its journal sentence and drops it.
pub(crate) fn receipt_for(
    root: &Path,
    message_id: &str,
    context: ReceiptContext,
) -> AgentResult<(Value, i32, Option<GateKind>)> {
    agent_queue::queue::validate_message_id(message_id)?;
    let directories = QueueDirectories::new(root);
    // Copies answer in the resend's precedence — a claim, a processed
    // record, a decisive filing, a cancelled copy, then pending —
    // with one difference: dated archives alone still answer failed
    // and acknowledged here, where a resend treats ordinary ones as
    // tidied away. A safe archive beside pending work is pending,
    // because the drain will type that copy; an unsafe one is failed.
    let found = if fs::symlink_metadata(root).is_ok() {
        let copies = agent_queue::queue::queue_copies_for(&directories, message_id)?;
        if copies.is_empty() {
            None
        } else {
            agent_queue::queue::merge_queue_copies(message_id, &copies)?;
            let filings = copies_in_state(&copies, QueueMessageState::Failed);
            let pending = copies_in_state(&copies, QueueMessageState::Pending);
            let cancelled = copies_in_state(&copies, QueueMessageState::Cancelled);
            let decisive =
                agent_queue::queue::failed_filings_decisive(&directories, message_id, &filings)?;
            let single = |state: QueueMessageState| {
                copies_in_state(&copies, state)
                    .into_iter()
                    .next()
                    .map(|copy| (state, copy.path, false, copy.document))
            };
            if let Some(found) = single(QueueMessageState::Inflight) {
                Some(found)
            } else if let Some(found) = single(QueueMessageState::Processed) {
                Some(found)
            } else if decisive
                || (!filings.is_empty() && cancelled.is_empty() && pending.is_empty())
            {
                Some((
                    QueueMessageState::Failed,
                    filings[0].path.clone(),
                    filings.iter().all(|copy| archived_copy(&directories, copy)),
                    failed_copies_document(message_id, &copies)?,
                ))
            } else if let Some(copy) = cancelled.into_iter().next() {
                Some((
                    QueueMessageState::Cancelled,
                    copy.path,
                    false,
                    copy.document,
                ))
            } else {
                Some((
                    QueueMessageState::Pending,
                    pending[0].path.clone(),
                    false,
                    agent_queue::queue::merge_queue_copies(message_id, &pending)?,
                ))
            }
        }
    } else {
        None
    };
    let Some((state, path, acknowledged, document)) = found else {
        return Ok((
            json!({
                "message_id": message_id,
                "state": "unknown",
                "resend": "unknown: this queue holds no prompt with this id",
            }),
            RECEIPT_UNKNOWN,
            None,
        ));
    };
    let text_field = |key: &str| document.get(key).and_then(Value::as_str).map(str::to_owned);
    let text = agent_queue::text::original(&document).unwrap_or_default();
    // The recipient recorded at enqueue (#2874); the managed receipt fills the token marker
    // from the agent record for a prompt queued before stamps existed.
    let sender = text_field("sender_agent")
        .unwrap_or_else(|| crate::failed_digest::sender_of(&document, text));
    let mut receipt = json!({
        "message_id": message_id,
        "sender": sender,
        "pane": text_field("delivery_pane"),
        "record": path,
        "recipient_agent": text_field("recipient_agent"),
        "recipient_token": text_field("recipient_token"),
    });
    // When a pending prompt ends: its own not_after, else the registry's pending bound
    // from its queued_at, where a drain enforces that bound at all. The registry is the
    // queue's grandparent's parent (`<registry>/agents/<name>/queue`); a bare queue root
    // keeps the default bound.
    let writer_bound = document
        .get(agent_queue::queue::NOT_AFTER)
        .and_then(Value::as_u64)
        .map(|millis| millis as f64 / 1000.0);
    let deadline = writer_bound.or_else(|| {
        if context == ReceiptContext::Headless {
            return None;
        }
        let queued_at = document.get("queued_at").and_then(Value::as_f64)?;
        let bound = root
            .ancestors()
            .nth(3)
            .map(|registry| crate::profiles::pending_expiry(registry).0)
            .unwrap_or(crate::profiles::DEFAULT_PENDING_EXPIRY);
        Some(queued_at + bound.as_secs_f64())
    });
    let mut gate_kind = None;
    let code = match state {
        QueueMessageState::Pending => {
            // A gated prompt is held, not pending: the next drain won't
            // type it until its barrier or dependency settles, and the
            // receipt names which, in words this queue can keep. The
            // managed receipt puts a journal in front of this one.
            let gate = delivery_order_hold_for(root, message_id, &document, context);
            gate_kind = gate.as_ref().map(|(_, kind)| *kind);
            let gate = gate.map(|(detail, _)| detail);
            receipt["state"] = json!(if gate.is_some() { "held" } else { "pending" });
            receipt["reason"] = json!(gate.clone().or_else(|| text_field("delivery_error")));
            receipt["blocked_reason"] = json!(text_field("blocked_reason"));
            receipt["blocked_passes"] = document
                .get("blocked_passes")
                .cloned()
                .unwrap_or(Value::Null);
            receipt["queued_at"] = document.get("queued_at").cloned().unwrap_or(Value::Null);
            receipt["deadline"] =
                json!(if document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                    || gate.is_some()
                    || (context != ReceiptContext::Headless
                        && agent_queue::queue::barrier_has_held(&directories, &document))
                {
                    // The pending bound never ends an ordering item or work
                    // a barrier holds or has held — the settled-barrier
                    // question expiry asks included — so neither has a
                    // deadline to promise
                    // except a valid `not_after` on ordinary held work. Writers can't
                    // set one on an ordering item, so that shape there is a hand edit.
                    writer_bound
                } else {
                    deadline
                });
            receipt["resend"] = json!(if gate.is_some() {
                "no: it is held untyped by a delivery order, and a drain types it when \
                 that order allows; the reason names what has to change first"
            } else {
                "no: it is still queued and the next drain types it"
            });
            RECEIPT_IN_TRANSIT
        }
        QueueMessageState::Inflight => {
            receipt["state"] = json!("inflight");
            receipt["queued_at"] = document.get("queued_at").cloned().unwrap_or(Value::Null);
            // An exemption doesn't end when a drain claims the
            // item: an in-flight barrier, and ordinary work a
            // barrier has held, carry no bound the pending receipt
            // wouldn't have promised them either.
            receipt["deadline"] =
                json!(if document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                    || (context != ReceiptContext::Headless
                        && agent_queue::queue::barrier_has_held(&directories, &document))
                {
                    writer_bound
                } else {
                    deadline
                });
            receipt["resend"] = json!("no: a drain is typing it now");
            RECEIPT_IN_TRANSIT
        }
        QueueMessageState::Processed => {
            receipt["state"] = json!("delivered");
            receipt["delivery_state"] = json!(text_field("delivery_state"));
            receipt["confirmed_at"] = document.get("confirmed_at").cloned().unwrap_or(Value::Null);
            // What proved it, and how strongly (#3160
            // delivered-transcript-proof). Only `harness_transcript`
            // says the harness's own record names the prompt; a screen
            // or lifecycle delivery leaves transcript presence
            // unproven, which the receipt says out loud instead of
            // letting `delivered` claim more than the drain saw.
            let proof = delivery_proof_kind(&document);
            receipt["proof"] = json!(proof);
            receipt["evidence"] =
                json!(text_field("delivery_evidence").or_else(|| text_field("transcript_proof")));
            receipt["transcript"] = json!(if proof == Some("harness_transcript") {
                "proved"
            } else {
                "unproven"
            });
            receipt["reclassified_at"] = document
                .get("reclassified_at")
                .cloned()
                .unwrap_or(Value::Null);
            receipt["resend"] = json!(match proof {
                Some("harness_transcript") =>
                    "no: it was delivered, and the harness transcript names the prompt",
                Some("native_goal") =>
                    "no: Codex already held this exact goal, so the drain typed nothing",
                Some(_) =>
                    "no blind retype: it was delivered on the proof above, but no harness \
                     transcript proof names the prompt, so transcript presence is unproven \
                     rather than disproved; read the agent's transcript before sending it \
                     again under a new id",
                None =>
                    "no blind retype: an older drainer filed it delivered without recording \
                     what proved it; read the agent's transcript before sending it again \
                     under a new id",
            });
            0
        }
        QueueMessageState::Failed => {
            receipt["state"] = json!("failed");
            receipt["acknowledged"] = json!(acknowledged);
            receipt["reason"] = json!(text_field("delivery_error"));
            receipt["probable_misroute"] =
                json!(document.get("probable_misroute") == Some(&Value::Bool(true)));
            let verdict = agent_queue::queue::ReachedTarget::from_document(&document);
            receipt["reached_pane"] = json!(verdict.map_or("not recorded", |v| v.pane_answer()));
            receipt["reached_target"] = json!(verdict.map(|v| v.as_str()));
            receipt["reached_other"] = json!(text_field("reached_other"));
            receipt["reached_pane_evidence"] = json!(text_field("reached_pane_evidence"));
            let holding = agent_queue::queue::holding_failed_barriers(&directories)
                .iter()
                .any(|barrier| barrier.id == message_id);
            // Beside a journal a same-id resend still loads first and
            // refuses, so the recheck waits for the rerun even where
            // the cancel below doesn't. Settled headless phases and
            // archived copies get their own words from the managed
            // receipt, which is why only the journal differs here.
            let journal = context == ReceiptContext::Journal;
            let advice = if attempt_bound_filing(&document)
                && verdict != Some(agent_queue::queue::ReachedTarget::Proven)
            {
                // The recheck can still prove arrival, but it can
                // never prove non-arrival here, so the ordinary
                // sentence would invite a requeue that won't happen.
                // Beside a journal it waits for the rerun, as the
                // ordinary sentences do.
                if journal {
                    "not yet: this filing reached the delivery-attempt bound, so once the \
                     journal completes, a same-id resend can only reclassify it delivered \
                     on transcript proof, never requeue it, and never send it under a \
                     new id"
                } else {
                    "not yet: this filing reached the delivery-attempt bound, so a same-id \
                     resend can only reclassify it delivered on transcript proof, never \
                     requeue it, and never send it under a new id"
                }
            } else {
                match verdict {
                    Some(agent_queue::queue::ReachedTarget::Proven) => {
                        "no: it reached the target pane, so sending it again would duplicate it"
                    }
                    Some(agent_queue::queue::ReachedTarget::ProvenNot) if journal => {
                        "yes, once the journal completes: it never reached the target \
                     pane; send it again under this same id"
                    }
                    Some(agent_queue::queue::ReachedTarget::ProvenNot) => {
                        "yes: it never reached the target pane; send it again under this same id"
                    }
                    Some(agent_queue::queue::ReachedTarget::Unproven) if journal => {
                        "not yet: whether it reached the target pane is unproven; once the \
                     journal completes, send it again under this same id, which \
                     rechecks arrival before requeueing, never under a new id"
                    }
                    Some(agent_queue::queue::ReachedTarget::Unproven) => {
                        "not yet: whether it reached the target pane is unproven; send it again \
                     under this same id, which rechecks arrival before requeueing, never under \
                     a new id"
                    }
                    None if journal => {
                        "not yet: this filing records no reach verdict; once the journal \
                     completes, send it again under this same id, which rechecks \
                     arrival before requeueing, never under a new id"
                    }
                    None => {
                        "not yet: this filing records no reach verdict; send it again under this \
                     same id, which rechecks arrival before requeueing, never under a new id"
                    }
                }
            };
            receipt["resend"] = json!(if holding && journal {
                format!(
                    "{advice}; this barrier keeps holding its queue until an operator \
                     answers it; the Rust cancel verb always releases it and works \
                     beside the journal, though an operation that's actually running \
                     may defer it, and a same-id resend rechecks arrival only once \
                     the journal completes"
                )
            } else if holding {
                format!(
                    "{advice}; this barrier keeps holding its queue until an operator \
                     answers it; the Rust cancel verb always releases it, and a \
                     same-id resend rechecks arrival"
                )
            } else {
                advice.to_owned()
            });
            RECEIPT_FAILED
        }
        QueueMessageState::Cancelled => {
            receipt["state"] = json!("cancelled");
            receipt["reason"] = json!(text_field("cancel_reason"));
            receipt["detail"] = json!(text_field("cancel_detail"));
            receipt["resend"] = json!(
                if text_field("cancel_reason").as_deref() == Some("expired") {
                    "yes, if still wanted: its time bound passed and it was never typed"
                } else {
                    "only if still wanted: it was set aside untyped"
                }
            );
            RECEIPT_SET_ASIDE
        }
    };
    Ok((receipt, code, gate_kind))
}

/// The identifiers of the prompts in the queue's inbox: those the next drain types, in queue
/// order, before any prompt queued after them. Empty when the queue does not exist yet. A prompt
/// in flight, processed or failed is not one: a drain never types it, and files one a crash left
/// in flight as failed.
pub(crate) fn queued_prompts(root: &Path) -> AgentResult<Vec<String>> {
    Ok(agent_queue::queue::pending_identifiers(root)?)
}

/// The pending prompts with their enqueue time (Unix milliseconds) when the item
/// records one, oldest first: what a watcher needs to say how long a prompt has
/// waited, not only that one waits (#804 agentctl-queue-only-drain). The stored
/// `queued_at` is Unix seconds (a float), never milliseconds.
pub(crate) fn pending_prompts(root: &Path) -> AgentResult<Vec<(String, Option<u64>)>> {
    let directories = agent_queue::queue::QueueDirectories::new(root);
    let mut prompts = Vec::new();
    for identifier in agent_queue::queue::pending_identifiers(root)? {
        let queued_at = [&directories.inbox, &directories.inbox_v2]
            .iter()
            .map(|lane| lane.join(format!("{identifier}.json")))
            .find(|path| path.is_file())
            .and_then(|path| agent_queue::queue::load_message(&path).ok())
            .and_then(|document| {
                document
                    .get("queued_at")
                    .and_then(Value::as_f64)
                    .map(|seconds| (seconds * 1000.0) as u64)
            });
        prompts.push((identifier, queued_at));
    }
    Ok(prompts)
}

/// The identifiers of the prompts a drain has claimed in `inflight/`, sorted by name: what a
/// watcher needs to know that a queue holds work only a drain can settle, even when nothing
/// is pending (#1434 inflight-only-queue-recovery). Empty when the queue does not exist yet.
/// This only lists the directory; whether a claim is live is recovery's judgement, made
/// under the delivery lock.
pub(crate) fn inflight_prompts(root: &Path) -> AgentResult<Vec<String>> {
    let directories = agent_queue::queue::QueueDirectories::new(root);
    Ok(identifiers_if_directory(&directories.inflight)?)
}

/// Take the prompt `message_id` back out of the queue's inbox, untyped, and say whether it was
/// there to take. It holds the queue's delivery lock, which a drain holds to claim and commit
/// each item (#1480), so a prompt still in the inbox is either taken out or claimed, never
/// both. A prompt in any other phase is left as it is:
/// one in flight, processed or failed may have been typed. The prompt's file is removed, so its
/// identifier can be queued again. Waiting for the lock ends when `runtime` is cancelled.
pub(crate) fn withdraw(
    root: &Path,
    message_id: &str,
    runtime: &dyn AgentRuntime,
) -> AgentResult<bool> {
    Ok(agent_queue::queue::withdraw(
        root,
        message_id,
        &RuntimeWaiter(runtime),
    )?)
}

/// Write the tombstone that keeps every drain from typing queue message `message_id`, without
/// waiting for any lock, and report where the message is. A drain checks the tombstone after it
/// moves a prompt to `inflight/` and before it types, so a prompt reported pending is never typed.
pub fn cancel(root: &Path, message_id: &str, reason: &str) -> AgentResult<CancelOutcome> {
    Ok(agent_queue::queue::cancel(root, message_id, reason)?)
}

/// [`cancel`] for a caller that holds the queue's delivery lock, so no drain can be typing: a
/// prompt still waiting is set aside untyped at once rather than left for the next drain (#1020
/// agentctl-rebind-queue-target). Any other phase is reported as [`cancel`] reports it, and so
/// is a `raw_slash` command typing may already have reached (#2838): [`cancel`] leaves it
/// pending under its tombstone for the next drain to file possibly-submitted, and setting it
/// aside here would delete its flag and stamps and relabel it untyped — the held lock proves
/// no drain is typing it *now*, not that none ever did.
pub(crate) fn cancel_holding_delivery(
    root: &Path,
    message_id: &str,
    reason: &str,
) -> AgentResult<CancelOutcome> {
    let outcome = cancel(root, message_id, reason)?;
    if outcome != CancelOutcome::Pending {
        return Ok(outcome);
    }
    let directories = agent_queue::queue::QueueDirectories::new(root);
    // Every lane first: an untyped copy set aside before a typed one
    // was seen would report SetAside for an id still pending typed.
    let mut waiting = Vec::new();
    for inbox in [&directories.inbox, &directories.inbox_v2] {
        let item = inbox.join(format!("{message_id}.json"));
        if fs::symlink_metadata(&item).is_ok() {
            let document = agent_queue::queue::load_message(&item)?;
            if agent_queue::queue::raw_slash_typing_may_have_reached(&document) {
                return Ok(CancelOutcome::Pending);
            }
            waiting.push((item, document));
        }
    }
    if !waiting.is_empty() {
        // Every copy, as the queue's own cancel does with the lock
        // free: one lane set aside alone would report SetAside for
        // an id the other lane still holds. A barrier filing beside
        // them keeps the tombstone, since only a spent one goes.
        for (item, document) in waiting {
            agent_queue::queue::set_aside(
                root,
                &directories,
                &item,
                document,
                "cancelled",
                reason,
            )?;
        }
        return Ok(CancelOutcome::SetAside);
    }
    Ok(outcome)
}

pub use agent_queue::queue::now_millis;

/// Read recent terminal output from a validated interactive-agent target.
pub fn read<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    lines: usize,
) -> AgentResult<String> {
    let info = resolve_target(client, target)?;
    read_recent(client, &info.pane_id, lines)
}

/// Read what a chat bridge scans for replies from a validated interactive-agent target: the
/// screen of a pane that herdr reports keeps no scrollback, otherwise the same recent rows as
/// [`read`]. A recent read of such a pane can return more than one screen, joined from what the
/// program drew at different times.
pub fn read_capture<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    lines: usize,
) -> AgentResult<String> {
    let info = resolve_target(client, target)?;
    if info.keeps_no_scrollback() {
        client
            .read(&info.pane_id, "visible", Some(lines))
            .map_err(client_error)
    } else {
        read_recent(client, &info.pane_id, lines)
    }
}

fn read_recent<A: AgentApi + ?Sized>(
    client: &A,
    pane_id: &str,
    lines: usize,
) -> AgentResult<String> {
    let text = client
        .read(pane_id, "recent-unwrapped", Some(lines))
        .map_err(client_error)?;
    if text.is_empty() {
        client
            .read(pane_id, "recent", Some(lines))
            .map_err(client_error)
    } else {
        Ok(text)
    }
}

/// Return the stable SHA-256 lock identity for one resolved live pane.
#[must_use]
pub fn pane_lock_digest(pane_id: &str) -> String {
    let identity = json!({"kind": "pane", "pane_id": pane_id});
    let encoded = serde_json::to_vec(&identity).expect("JSON value serialization cannot fail");
    format!("{:x}", Sha256::digest(encoded))
}

/// The bounded refusal for a pane whose composer holds a draft agentctl may
/// not submit (#1775 (a)+(b)): it names the composer wait and keeps the
/// draft's first 40 characters, so a blocked send says what it waited on
/// instead of blaming a lock or a readiness timeout.
fn composer_occupied_error<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    runtime: &dyn AgentRuntime,
    refusal: Option<String>,
) -> AgentError {
    let preview = client
        .read_with_runtime(&info.pane_id, "visible", Some(200), runtime)
        .ok()
        .and_then(|screen| {
            crate::submission::composer_view(info.agent.as_deref().unwrap_or_default(), &screen)
        })
        .and_then(|view| crate::submission::composer_draft(&view))
        // A blocked send names what it waited on (#1775 (b)): a draft
        // agentctl itself typed is quoted (its first 40 characters — it is
        // agentctl's own text, already in the queue); a person's draft is
        // only described, never quoted, as everywhere else in agentctl.
        .map(|draft| {
            let ours = runtime.typed_prompts_queue().is_some_and(|queue| {
                crate::stale_draft::find(
                    &queue,
                    &draft,
                    crate::stale_draft::Vouching::Unproven,
                    std::time::SystemTime::now(),
                )
                .is_some()
            });
            match (&draft, ours) {
                (crate::stale_draft::Draft::Text(text), true) => {
                    text.chars().take(40).collect::<String>()
                }
                (other, _) => other.describe(),
            }
        })
        .filter(|preview| !preview.is_empty())
        .or(refusal);
    match preview {
        Some(preview) => AgentError::delivery(format!(
            "pane {} composer occupied: {preview:?}; the draft was left alone and \
             nothing was typed — the prompt stays pending until the composer clears",
            info.pane_id
        )),
        None => AgentError::delivery(format!(
            "pane {} composer occupied (staged); nothing was typed — the prompt \
             stays pending until the composer clears",
            info.pane_id
        )),
    }
}

/// Whether `screen` shows a person's decision — an approval prompt or
/// another blocking question or picker — that no typed prompt or urgent
/// key may answer (#2683). The one detector set the typing gate
/// ([`wait_ready`], under the pane locks), the submission baseline and
/// the urgent interrupt all read, so they cannot disagree about a
/// blocked pane.
pub(crate) fn screen_blocks_typing(harness: Option<&str>, screen: &str) -> bool {
    crate::agent_watch::approval_prompt_line(screen, harness).is_some()
        || crate::harness_tui::followup_tui(harness).is_some_and(|adapter| {
            matches!(
                adapter.classify(screen).state,
                crate::harness_tui::State::BlockingQuestion
                    | crate::harness_tui::State::MenuOrPicker
            )
        })
}

/// What a blocked screen is called in a refusal: the decision it
/// shows, in the words its own flow already uses. A Codex Replace-goal
/// picker keeps its established refusal (#1939) — the gate now refuses
/// it before the goal flow can, and the wording a caller acts on must
/// not change with which layer refused.
pub(crate) fn blocked_screen_detail(harness: Option<&str>, screen: &str) -> String {
    if harness == Some("codex")
        && crate::goal_command::CodexReplacement::read(&crate::harness_tui::plain(screen)).is_some()
    {
        return "a Codex Replace-goal picker is already open; answer it with \
                `agentctl answer` or in the pane, then resend"
            .to_owned();
    }
    if let Some(line) = crate::agent_watch::approval_prompt_line(screen, harness) {
        format!("approval prompt: {line}; answer it in the pane")
    } else if let Some(adapter) = crate::harness_tui::followup_tui(harness) {
        crate::harness_tui::blocked_hint(&adapter.classify(screen))
    } else {
        "answer it in the pane".to_owned()
    }
}

/// The refusal for a pane whose screen shows a person's decision.
fn blocked_typing_error(pane_id: &str, harness: Option<&str>, screen: &str) -> AgentError {
    AgentError::delivery(format!(
        "pane {pane_id} is blocked; {}",
        blocked_screen_detail(harness, screen)
    ))
}

/// Re-read `info`'s screen at the typing gate and refuse a decision
/// pane (#2683 d8 MUST 2): a screen sampled before the locks were taken
/// may have flipped to an approval since, and a screen that cannot be
/// read proves nothing, so both refuse — nothing is typed on unproven
/// state. The prompt stays pending for a later drain.
fn refuse_typing_into_blocked_screen<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    runtime: &dyn AgentRuntime,
) -> AgentResult<()> {
    let screen = client
        .read_with_runtime(&info.pane_id, "visible", Some(200), runtime)
        .map_err(|error| {
            AgentError::delivery(format!(
                "pane {} screen could not be read before typing ({error}); \
                 nothing was typed",
                info.pane_id
            ))
        })?;
    if screen_blocks_typing(info.agent.as_deref(), &screen) {
        return Err(blocked_typing_error(
            &info.pane_id,
            info.agent.as_deref(),
            &screen,
        ));
    }
    Ok(())
}

/// Whether this queue holds anything `reclassify_unproven_with` could
/// act on, over the same candidates it reads: the failed lane, plus
/// the holding barriers an archive may have taken out of it. A
/// possibly-submitted filing may earn transcript proof, and any
/// identifier standing in more than one copy may need the processed
/// record's settlement or the duplicates' refusal, torn and
/// disagreeing copies included. A lone filing that wasn't possibly
/// submitted is the one candidate reclassification always passes over.
fn has_reclassification_work(directories: &QueueDirectories) -> bool {
    let possibly = |document: &Map<String, Value>| {
        document.get("possibly_submitted") == Some(&Value::Bool(true))
    };
    let barriers = agent_queue::queue::holding_failed_barriers(directories);
    if barriers.iter().any(|barrier| possibly(&barrier.document)) {
        return true;
    }
    let mut paths = agent_queue::queue::json_paths(&directories.failed).unwrap_or_default();
    if paths
        .iter()
        .any(|path| load_message(path).is_ok_and(|document| possibly(&document)))
    {
        return true;
    }
    for barrier in &barriers {
        if !paths.contains(&barrier.path) {
            paths.push(barrier.path.clone());
        }
    }
    let mut identifiers: Vec<String> = Vec::new();
    for path in &paths {
        if let Ok(identifier) = message_id_from_path(path) {
            if !identifiers.contains(&identifier) {
                identifiers.push(identifier);
            }
        }
    }
    let archives: Vec<_> = agent_queue::queue::failed_directories(directories)
        .into_iter()
        .skip(1)
        .collect();
    identifiers.iter().any(|identifier| {
        let filename = format!("{identifier}.json");
        directories
            .states()
            .iter()
            .map(|(directory, _)| directory.join(&filename))
            .chain(archives.iter().map(|directory| directory.join(&filename)))
            .filter(|path| fs::symlink_metadata(path).is_ok())
            .count()
            > 1
    })
}

/// Whether `detail` names a composer-unreadable refusal, alone or wrapped
/// in a send's pending sentence.
pub(crate) fn composer_unreadable_detail(detail: &str) -> bool {
    detail.contains(&format!("{}:", crate::submission::COMPOSER_UNREADABLE_KIND))
}

/// One lock-free look at a pane for a managed probe loop: a coarse
/// signature of what readiness depends on, plus whether it looks ready
/// enough that a locked attempt is worth making now.
///
/// This is only a gate. It types nothing, recovers no draft, and proves
/// nothing about the recipient; the locked attempt re-resolves the pane and
/// re-reads its screen under the target lock before claiming anything
/// (#2683). A working pane's signature carries its composer class rather
/// than its screen text, because a running turn redraws constantly while
/// its typeability rarely changes, and a blocked pane carries a screen
/// hash, because each distinct dialog earns an attempt. Staged and
/// unknown panes carry only their status. They aren't ready, and the loop
/// clears its signature memory on every not-ready look, so a hash there
/// would cost a screen read at poll frequency and then be thrown away;
/// housekeeping bounds what only a locked attempt can see on such a pane.
/// Errors are signatures too, so a pane that comes back is noticed
/// without probing it under the locks at poll frequency while it's gone.
pub(crate) fn readiness_signature<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    options: &DrainOptions,
) -> (String, bool) {
    let info = match resolve_target(client, target) {
        Ok(info) => info,
        Err(error) => return (format!("error:{error}"), false),
    };
    let runtime = SystemRuntime::default();
    let screen = || {
        client
            .read_with_runtime(&info.pane_id, "visible", Some(200), &runtime)
            .map_err(|error| error.to_string())
    };
    match info.status.as_str() {
        "idle" | "done" => {
            let blocked = screen()
                .map(|screen| screen_blocks_typing(info.agent.as_deref(), &screen))
                .unwrap_or(true);
            (format!("{}:blocked={blocked}", info.status), true)
        }
        "working" if options.idle_only => ("working:idle-only".to_owned(), false),
        "working" => {
            let screen = match screen() {
                Ok(screen) => screen,
                Err(error) => return (format!("working:read-error:{error}"), false),
            };
            if screen_blocks_typing(info.agent.as_deref(), &screen) {
                // A decision screen ends the wait in the locked attempt
                // rather than at housekeeping cadence.
                return ("working:decision".to_owned(), true);
            }
            let Some(adapter) = crate::harness_tui::followup_tui(info.agent.as_deref()) else {
                return ("working:unsupported".to_owned(), false);
            };
            let state = adapter.classify(&screen).state;
            let typeable = matches!(
                state,
                crate::harness_tui::State::Working | crate::harness_tui::State::IdleComposer
            ) || options.deliver_while_working;
            (format!("working:{state:?}"), typeable)
        }
        "unknown" if info.agent.as_deref() == Some("codex") => {
            let ready = client
                .codex_idle_ready_with_runtime(&info, &runtime)
                .unwrap_or(false);
            if ready {
                return ("unknown:codex-idle".to_owned(), true);
            }
            ("unknown".to_owned(), false)
        }
        "blocked" => match screen() {
            Ok(screen) => (
                format!("blocked:{:x}", Sha256::digest(screen.as_bytes())),
                true,
            ),
            Err(error) => (format!("blocked:read-error:{error}"), true),
        },
        _ => (info.status.clone(), false),
    }
}

fn wait_ready<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    timeout: Duration,
    runtime: &dyn AgentRuntime,
    locked_pane_id: &str,
    mut initial_info: Option<AgentPaneInfo>,
    // `delivering`: the prompt this drain types, so a staged editor holding it, pasted by an
    // earlier attempt, counts as ready (#2399). `occupied_ending`: this look serves a real
    // readiness budget even when its own timeout is zero, so a foreign draft stops it with
    // #1775's clear outcome rather than probe wording (#3412).
    (allow_followups, allow_working_claude, delivering, occupied_ending): (
        bool,
        bool,
        Option<&str>,
        bool,
    ),
) -> AgentResult<AgentPaneInfo> {
    let deadline = runtime.monotonic().saturating_add(timeout);
    let occupied_ending = occupied_ending || timeout > Duration::ZERO;
    // Why a `staged` pane's draft was left alone, once a recovery refused it (#720
    // agentctl-muse-stale-draft).
    let mut draft_refused: Option<String> = None;
    let mut recovered = 0;
    let mut codex_draft_checked = false;
    loop {
        if runtime.cancelled() {
            return Err(AgentError::delivery(
                "delivery was cancelled before terminal injection",
            ));
        }
        let info = match initial_info.take() {
            Some(info) => info,
            None => resolve_target_with_runtime(client, target, runtime)?,
        };
        if info.pane_id != locked_pane_id {
            return Err(AgentError::delivery(format!(
                "target moved from locked pane {locked_pane_id:?} to {:?}",
                info.pane_id
            )));
        }
        if matches!(info.status.as_str(), "idle" | "done") {
            // The typing gate re-reads the screen under the locks: an
            // idle status alone never types into a decision pane whose
            // approval appeared after any pre-lock sample (#2683 d8
            // MUST 2).
            refuse_typing_into_blocked_screen(client, &info, runtime)?;
            return Ok(info);
        }
        let adapter = crate::harness_tui::harness_tui(info.agent.as_deref());
        let followup = crate::harness_tui::followup_tui(info.agent.as_deref());
        // Codex and managed Muse panes take ordinary follow-ups while working by default; Claude
        // Code only with `deliver_while_working` (each adapter's `followup_policy`).
        let policy = crate::harness::adapter_for(info.agent.as_deref())
            .map(|harness| harness.followup_policy());
        let takes_followups = match policy {
            Some(crate::harness::FollowupPolicy::Always) => true,
            Some(crate::harness::FollowupPolicy::WhenVerified) => client.verifies_muse_followups(),
            _ => false,
        };
        if allow_followups
            && (allow_working_claude || takes_followups)
            && info.status == "working"
            && followup.is_some_and(|a| a.working_followups())
        {
            // Every working branch classifies the screen it would type
            // into, the opt-in one included (#2683 d8 MUST 2): a
            // decision pane is refused here, under the locks, whatever
            // a pre-lock sample saw. A busy non-decision screen keeps
            // its old path — opt-in panes type, the rest type on a
            // working or idle composer and otherwise keep waiting.
            let screen = client
                .read_with_runtime(&info.pane_id, "visible", Some(200), runtime)
                .map_err(|error| {
                    AgentError::delivery(format!(
                        "pane {} screen could not be read before typing ({error}); \
                         nothing was typed",
                        info.pane_id
                    ))
                })?;
            if screen_blocks_typing(info.agent.as_deref(), &screen) {
                return Err(blocked_typing_error(
                    &info.pane_id,
                    info.agent.as_deref(),
                    &screen,
                ));
            }
            if policy == Some(crate::harness::FollowupPolicy::OptIn) {
                return Ok(info);
            }
            let view = followup.expect("supported adapter").classify(&screen);
            if matches!(
                view.state,
                crate::harness_tui::State::Working | crate::harness_tui::State::IdleComposer
            ) {
                return Ok(info);
            }
        }
        if info.status == "unknown"
            && info.agent.as_deref() == Some("codex")
            && client
                .codex_idle_ready_with_runtime(&info, runtime)
                .map_err(client_error)?
        {
            refuse_typing_into_blocked_screen(client, &info, runtime)?;
            return Ok(info);
        }
        if info.status == "blocked" {
            let hint = adapter.map_or_else(
                || "Inspect agentctl prompts NAME; unsupported forms require interactive attention.".to_owned(),
                |adapter| match client.read_with_runtime(&info.pane_id, "visible", Some(200), runtime) {
                    Ok(screen) => crate::harness_tui::blocked_hint(&adapter.classify(&screen)),
                    Err(error) => format!("Screen read failed: {error}; inspect agentctl prompts NAME"),
                });
            return Err(AgentError::delivery(format!(
                "pane {} is blocked; {hint}",
                info.pane_id
            )));
        }
        // A Muse editor holding a draft reads `staged`, and a Codex composer holding one is not
        // an idle Codex (which reads `unknown`); neither becomes ready by itself. A draft
        // agentctl typed and the harness left unsent is submitted, and the pane looked at again;
        // any other draft is left alone and named in the refusal (#720
        // agentctl-muse-stale-draft). An idle Codex's composer is looked at once per wait,
        // unless a draft was submitted.
        let codex_unready = info.status == "unknown" && info.agent.as_deref() == Some("codex");
        // A staged editor holding the very prompt this drain delivers, pasted by an earlier
        // attempt that left no record of typing it, is ready: the delivery submits that copy
        // and never types the prompt again (#2399 agentctl-muse-delivery-unrecorded-paste).
        // A draft that may be this prompt or another one agentctl typed is left alone.
        if info.status == "staged" && draft_refused.is_none() {
            if let Some(text) = delivering {
                match client.holds_prompt_being_delivered_with_runtime(&info.pane_id, text, runtime)
                {
                    Ok(true) => return Ok(info),
                    Ok(false) => {}
                    Err(error) => {
                        if occupied_ending {
                            return Err(composer_occupied_error(
                                client,
                                &info,
                                runtime,
                                Some(error.to_string()),
                            ));
                        }
                        draft_refused = Some(error.to_string());
                    }
                }
            }
        }
        if (info.status == "staged" || (codex_unready && !codex_draft_checked))
            && draft_refused.is_none()
            && recovered < MAX_DRAFT_RECOVERIES
        {
            match client.recover_stale_draft_with_runtime(&info.pane_id, runtime) {
                Ok(Some(_)) => {
                    recovered += 1;
                    continue;
                }
                Ok(None) => {
                    codex_draft_checked |= codex_unready;
                    // A staged pane whose draft recovery found nothing of
                    // agentctl's to submit holds someone else's draft: the
                    // composer is occupied, and waiting out a real readiness
                    // timeout (behind the caller's lifecycle lock) cannot
                    // clear it (#1775 (a)). Name it and stop at once; the
                    // prompt stays pending for a later drain. A probe with
                    // no real budget behind it keeps the probe's wording.
                    if info.status == "staged" && occupied_ending {
                        return Err(composer_occupied_error(client, &info, runtime, None));
                    }
                }
                Err(error) => {
                    if info.status == "staged" && occupied_ending {
                        return Err(composer_occupied_error(
                            client,
                            &info,
                            runtime,
                            Some(error.to_string()),
                        ));
                    }
                    draft_refused = Some(error.to_string());
                }
            }
        }
        let now = runtime.monotonic();
        if now >= deadline {
            return Err(AgentError::delivery(format!(
                "pane {} {NOT_READY} {}s; last status={}{}",
                info.pane_id,
                timeout.as_secs_f64(),
                info.status,
                draft_refused
                    .as_deref()
                    .filter(|_| info.status == "staged" || codex_unready)
                    .map_or(String::new(), |why| format!(": {why}"))
            )));
        }
        runtime.sleep(POLL_INTERVAL.min(deadline.saturating_sub(runtime.monotonic())));
    }
}

/// Result of one delivery that did not fail after typing began.
enum Delivered {
    /// The prompt was submitted and confirmed.
    Confirmed {
        /// Whether the submission was verified against the agent's composer, which the queue
        /// checked before typing: with printed evidence or with the prompt leaving the composer.
        verified: bool,
        /// What the screen showed as the proof, for a verified submission.
        evidence: Option<String>,
        /// Whether the agent queued the prompt behind a running turn instead
        /// of starting a turn with it (#884 item 4 (B)): delivered, and
        /// recorded as `queued`, never as possibly submitted.
        queued: bool,
    },
    /// Nothing was typed, so the prompt remains safe to retry.
    NotStaged(String),
    /// The prompt reached the wrong program, which was told to ignore it; retry is safe.
    Misrouted(String),
}

/// Unsent drafts one readiness wait submits before it stops looking for more (#720
/// agentctl-muse-stale-draft).
const MAX_DRAFT_RECOVERIES: u32 = 3;

/// Misroutes tolerated for one message before it is quarantined instead of retried.
pub const MAX_MISROUTES: usize = 2;

/// Most prompts one working-pane batch types as a single combined prompt (#697
/// send-muse-while-working).
const BATCH_MAX: usize = 20;

/// A delivery that failed after typing may have begun; the prompt is quarantined.
struct Undelivered {
    error: AgentError,
    /// The pane failed its recipient check immediately after input was written, so the
    /// input may have reached another program.
    probable_misroute: bool,
    /// The pane stopped holding the verified recipient around the
    /// confirmation, so pane-level screen evidence cannot attribute the
    /// prompt to the intended program (#2874/#2875). Filed durably as
    /// `recipient_changed: true`, absent otherwise (#1596): distinct from
    /// `probable_misroute`, which proves non-arrival, because the prompt may
    /// have reached the original program before the change.
    recipient_changed: bool,
}

/// Whether a queue record's pane-level evidence may never attribute its
/// prompt to the intended program: a probable misroute, or a pane that
/// stopped holding the verified recipient around the delivery (#1596).
/// Each field counts only as the JSON boolean `true` its filing writes.
/// Such a record is never rescued by the pane's screen, and never vouches
/// for a draft or paste sitting in the pane now.
pub(crate) fn pane_evidence_blocked(document: &Map<String, Value>) -> bool {
    document.get("probable_misroute") == Some(&Value::Bool(true))
        || document.get("recipient_changed") == Some(&Value::Bool(true))
}

impl From<AgentError> for Undelivered {
    fn from(error: AgentError) -> Self {
        Self {
            error,
            probable_misroute: false,
            recipient_changed: false,
        }
    }
}

/// Burst pacing between two deliveries of one drain to the same pane
/// (#731 agentctl-paste-tail-flush): wait the minimum gap, then until the
/// editor no longer holds a draft — the previous message was accepted —
/// flushing a tail of ours left there. Returns `Some(report)` when the
/// bound is hit or the draft is not ours to flush: the drain stops and
/// reports it instead of typing over text. Where the composer cannot be
/// read, the gap alone paces.
///
/// This wait deliberately stays inside the drain's locks. It runs only
/// between confirmed deliveries of one drain to a pane that was ready,
/// it's bounded by [`BURST_ACCEPT_BOUND`], and releasing the pane here
/// would let another drainer type into the composer this drain is pacing
/// against, which is the interleaving the pace exists to prevent. A pane
/// that never became ready never reaches it.
fn pace_burst<A: AgentApi + ?Sized>(
    client: &A,
    pane_id: &str,
    harness: Option<&str>,
    runtime: &dyn AgentRuntime,
    last_confirmed: Duration,
) -> crate::error::Result<Option<String>> {
    let elapsed = runtime.monotonic().saturating_sub(last_confirmed);
    if elapsed < BURST_MIN_GAP {
        runtime.sleep(BURST_MIN_GAP - elapsed);
    }
    let Some(harness) = harness else {
        return Ok(None);
    };
    if pane_id.is_empty() {
        return Ok(None);
    }
    let deadline = runtime.monotonic() + BURST_ACCEPT_BOUND;
    loop {
        // A tail of ours still in the editor is submitted here, never
        // typed over; a failure to flush is reported, not retried forever.
        match client.recover_stale_draft_with_runtime(pane_id, runtime) {
            Ok(Some(_)) => {}
            Ok(None) => {}
            Err(error) => {
                return Ok(Some(format!(
                    "burst pacing: agentctl could not flush a draft it typed into pane {pane_id}: {error}"
                )));
            }
        }
        let Ok(screen) = client.read_with_runtime(pane_id, "visible", Some(200), runtime) else {
            return Ok(None);
        };
        let Some(view) = crate::submission::composer_view(harness, &screen) else {
            return Ok(None);
        };
        if crate::submission::composer_draft(&view).is_none() {
            return Ok(None);
        }
        if runtime.monotonic() >= deadline {
            return Ok(Some(format!(
                "burst pacing bound hit: the editor of pane {pane_id} still holds a draft {}s after the previous delivery; the next message was not typed",
                BURST_ACCEPT_BOUND.as_secs()
            )));
        }
        runtime.sleep(Duration::from_millis(100));
    }
}

/// Seconds before a delivery's claim stamp a transcript entry may be written
/// and still prove this delivery: the harness records the prompt as it takes
/// the paste, which the claim stamp follows by moments (#1882
/// agentctl-false-failed-deliveries; the stranded check's slack, #1099).
const TRANSCRIPT_PROOF_SLACK: f64 = 60.0;

/// The harness transcript's proof that it took `text`, claimed in `document`, as
/// an accepted user turn, when it did (#1882 agentctl-false-failed-deliveries).
/// Consulted when screen verification is about to file the delivery failed,
/// and once positively before a confirmed record closes (#3160
/// delivered-transcript-proof); `None` — no claim stamp, no adapter, no
/// matching entry — leaves the screen's verdict standing.
fn transcript_delivery_proof<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
    document: &Map<String, Value>,
    runtime: &dyn AgentRuntime,
) -> Option<String> {
    let claimed = document.get("inflight_at").and_then(Value::as_f64)?;
    client.transcript_took_with_runtime(info, text, claimed - TRANSCRIPT_PROOF_SLACK, runtime)
}

/// The pre-typing transcript counts a delivery records with its inflight
/// barrier (#2874/#2875): copies of the typed text above the composer on the
/// visible screen and in the scrollback tail, each `None` where that leg
/// could not be read before typing. Only a count that rose over this
/// baseline proves the delivery was taken: the same prompt text an earlier
/// send left above the composer proves nothing for this one, and staged
/// composer text never counts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TranscriptBaseline {
    visible: Option<usize>,
    scrollback: Option<usize>,
}

impl TranscriptBaseline {
    /// The baseline `document` recorded, or `None` when it carries no
    /// record: its recheck keeps the presence semantics (a prompt
    /// showing above the composer proves arrival, never non-arrival from
    /// absence).
    fn from_document(document: &Map<String, Value>) -> Option<Self> {
        let raw = document.get("transcript_baseline")?.as_object()?;
        let leg = |key: &str| {
            raw.get(key)
                .and_then(Value::as_u64)
                .map(|value| value as usize)
        };
        Some(Self {
            visible: leg("visible"),
            scrollback: leg("scrollback"),
        })
    }

    fn to_value(self) -> Value {
        json!({"visible": self.visible, "scrollback": self.scrollback})
    }
}

/// Scrollback tail a transcript proof reads when the visible screen does not
/// show a new copy.
const SCROLLBACK_PROOF_LINES: usize = 4000;

/// What one look at the target shows: whether its composer holds the prompt,
/// and the transcript copies above the composer, visible and in scrollback.
struct ScreenTranscript {
    holds: Option<bool>,
    visible: Option<usize>,
    scrollback: Option<usize>,
}

/// Transcript copies in the scrollback tail, or `None` when unreadable.
fn scrollback_count<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
) -> Option<usize> {
    let scrollback = match client.read(
        &info.pane_id,
        "recent-unwrapped",
        Some(SCROLLBACK_PROOF_LINES),
    ) {
        Ok(text) if !text.is_empty() => text,
        Ok(_) => client
            .read(&info.pane_id, "recent", Some(SCROLLBACK_PROOF_LINES))
            .ok()?,
        Err(_) => return None,
    };
    let view =
        crate::submission::composer_view(info.agent.as_deref().unwrap_or_default(), &scrollback)?;
    Some(crate::subagents::input_occurrences(&view.transcript, text))
}

/// One look at the target's composer and transcript region (#2874/#2875).
fn screen_transcript<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
) -> ScreenTranscript {
    let unreadable = ScreenTranscript {
        holds: None,
        visible: None,
        scrollback: None,
    };
    let Ok(screen) = client.read_visible_screen(&info.pane_id) else {
        return unreadable;
    };
    let harness = info.agent.as_deref().unwrap_or_default();
    let Some(view) = crate::submission::composer_view(harness, &screen) else {
        return unreadable;
    };
    ScreenTranscript {
        holds: crate::submission::composer_holds_prompt(harness, &screen, text),
        // Copies count only where typed input lands above the composer
        // (the read-back fingerprint regions): words a command printed
        // into tool output are no evidence a paste landed (#2874/#2875).
        visible: Some(crate::subagents::input_occurrences(&view.transcript, text)),
        scrollback: scrollback_count(client, info, text),
    }
}

/// The transcript evidence before typing, for the inflight record (#2874/#2875).
fn capture_transcript_baseline<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
) -> TranscriptBaseline {
    let state = screen_transcript(client, info, text);
    TranscriptBaseline {
        visible: state.visible,
        scrollback: state.scrollback,
    }
}

/// Whether the screen proves the pane took the prompt: a copy above the
/// composer beyond the pre-typing baseline, never staged composer text.
/// A filing with no recorded baseline keeps the presence semantics.
fn screen_proves_taken(state: &ScreenTranscript, baseline: Option<&TranscriptBaseline>) -> bool {
    if state.holds == Some(true) {
        return false;
    }
    match baseline {
        None => {
            state.visible.is_some_and(|count| count > 0)
                || state.scrollback.is_some_and(|count| count > 0)
        }
        Some(baseline) => {
            state
                .visible
                .zip(baseline.visible)
                .is_some_and(|(after, before)| after > before)
                || state
                    .scrollback
                    .zip(baseline.scrollback)
                    .is_some_and(|(after, before)| after > before)
        }
    }
}

/// Whether a copy showing blocks a proven-not verdict: it sits on a leg
/// whose baseline could not be read, so it may be this delivery's copy or
/// an earlier send's identical text.
fn screen_blocks_nonarrival(
    state: &ScreenTranscript,
    baseline: Option<&TranscriptBaseline>,
) -> bool {
    baseline.is_some_and(|baseline| {
        (baseline.visible.is_none() && state.visible.is_some_and(|count| count > 0))
            || (baseline.scrollback.is_none() && state.scrollback.is_some_and(|count| count > 0))
    })
}

/// The definite-state delivery proof consulted before a delivery is filed
/// failed (#2874/#2875): the screen's transcript region first — a copy
/// above the composer beyond the pre-typing baseline, in the same
/// words every edition records — then the
/// harness transcript's own record. Either proves the pane took the prompt.
/// The screen proof is pane-level evidence, so it never overrides a
/// probable-misroute or recipient-changed verdict: the prompt showing in
/// the pane does not say which program in it took the prompt, and only the
/// harness transcript's program-level record rescues such a filing.
fn delivery_proof<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
    document: &Map<String, Value>,
    runtime: &dyn AgentRuntime,
    screen_proof_blocked: bool,
) -> Option<String> {
    // A slash command is proved only by the harness's answer at typing
    // time (#2838): its echo above the composer, or a transcript turn an
    // identical earlier command left, never rescues or reclassifies it.
    if document.contains_key("raw_slash") {
        return None;
    }
    if !screen_proof_blocked {
        let baseline = TranscriptBaseline::from_document(document);
        let state = screen_transcript(client, info, text);
        if screen_proves_taken(&state, baseline.as_ref()) {
            return Some(format!("pane {}{SCREEN_TAKEN_SUFFIX}", info.pane_id));
        }
    }
    transcript_delivery_proof(client, info, text, document, runtime)
}

/// Whether a prompt whose delivery is being filed failed reached the target pane, and the
/// evidence (#2875 agentctl-misroute-quarantine-busy-target), in three states: proven (the
/// prompt's text is in the target pane, in its composer or taken from it, so sending it again
/// would duplicate it), proven-not (it never reached the target, so sending it again is
/// safe), or unproven (neither is proved, so only a same-id recheck may decide). The binary
/// answer this replaces collapsed unproven into "no" and invited duplicate resends. Recorded
/// additively as `reached_target` with `reached_pane_evidence`; the two-state `reached_pane`
/// field maps unproven to `yes` so older readers never invite a blind resend. Quoted by `agentctl receipt`
/// and by the notice to its sender.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Reach {
    /// The three-state verdict.
    pub(crate) verdict: agent_queue::queue::ReachedTarget,
    /// What showed it, in words.
    pub(crate) evidence: String,
    /// The other pane the prompt is proved to have reached, on a misroute filing.
    pub(crate) reached_other: Option<String>,
    /// The delivery's confirmed input stamps, kept on the filing so a same-id recheck can
    /// weigh them again.
    pub(crate) written: Map<String, Value>,
    /// Whether typing began (`paste_started_at` was stamped).
    pub(crate) typing_began: bool,
    /// Whether the filing this verdict rechecks carries no three-state record:
    /// recording the verdict then
    /// also records `reached_legacy`, so a later recheck still knows the filing's
    /// stamps cannot prove non-arrival.
    pub(crate) legacy: bool,
}

impl Reach {
    fn yes(evidence: String) -> Self {
        Self {
            verdict: agent_queue::queue::ReachedTarget::Proven,
            evidence,
            reached_other: None,
            written: Map::new(),
            typing_began: true,
            legacy: false,
        }
    }
    fn no(evidence: String) -> Self {
        Self {
            verdict: agent_queue::queue::ReachedTarget::ProvenNot,
            evidence,
            reached_other: None,
            written: Map::new(),
            typing_began: false,
            legacy: false,
        }
    }
    pub(crate) fn unproven(evidence: String) -> Self {
        Self {
            verdict: agent_queue::queue::ReachedTarget::Unproven,
            evidence,
            reached_other: None,
            written: Map::new(),
            typing_began: true,
            legacy: false,
        }
    }

    /// Whether the prompt is proved in the target pane.
    #[cfg(test)]
    pub(crate) fn reached(&self) -> bool {
        self.verdict == agent_queue::queue::ReachedTarget::Proven
    }

    /// Record the answer on a failed item, with the pane it was meant for and the input
    /// stamps the verdict weighed.
    fn record(&self, document: &mut Map<String, Value>, pane: &str) {
        self.verdict.record(document, &self.evidence);
        document.insert("delivery_pane".to_owned(), json!(pane));
        if let Some(other) = &self.reached_other {
            document.insert("reached_other".to_owned(), json!(other));
        }
        for (field, stamp) in &self.written {
            document
                .entry(field.clone())
                .or_insert_with(|| stamp.clone());
        }
        if self.typing_began {
            document.insert("typing_began".to_owned(), Value::Bool(true));
        }
        if self.legacy {
            document.insert("reached_legacy".to_owned(), Value::Bool(true));
        }
    }
}

/// The pane a probable-misroute detail names as newly showing the prompt, from the peer
/// states the read-back quoted (`other panes {"w1:p2":"fresh", ...}`): the structured
/// `reached_other` of a misroute filing. `None` when the detail names no fresh peer (a
/// recipient change around a write, or an older detail's shape).
fn fresh_peer_in(detail: &str) -> Option<String> {
    let states = detail.split("other panes ").nth(1)?;
    let json_text = states.split(';').next()?.trim();
    let parsed: Value = serde_json::from_str(json_text).ok()?;
    let mut fresh = parsed
        .as_object()?
        .iter()
        .filter(|(_, state)| state.as_str() == Some("fresh"))
        .map(|(pane, _)| pane.clone());
    let first = fresh.next()?;
    // Exactly one fresh peer names where it went; several cannot be told apart.
    fresh.next().is_none().then_some(first)
}

/// What one delivery recorded for its reach verdict: the confirmed input
/// stamps, whether typing began, and the pre-typing transcript baseline.
struct DeliveryEvidence<'a> {
    written: &'a Map<String, Value>,
    typing_began: bool,
    baseline: Option<&'a TranscriptBaseline>,
}

/// Decide [`Reach`] for a delivery to `info`'s pane that is about to be filed failed, from what
/// this delivery recorded (`written`: the stamps of [`AgentRuntime::note_input_written`];
/// `typing_began`: `paste_started_at`; `baseline`: the pre-typing transcript counts) and a
/// look at the target's composer and transcript region now. The look uses a plain read, which
/// the cancellation that may have ended the delivery cannot cut.
///
/// * A probable misroute (another pane newly shows the prompt, or the pane changed program
///   around a write) did not reach the target's program: proven-not, naming the other pane.
/// * A pane that stopped holding the verified recipient around the delivery: unproven,
///   whatever its screen or input stamps show, since that pane-level evidence cannot say
///   which program took the prompt and the original may have had it first.
/// * The target's composer holds the prompt: proven, unsubmitted.
/// * A copy above the composer beyond the baseline: proven, taken.
/// * Herdr confirmed the paste (or the native prompt) in the target pane: proven.
/// * Nothing was typed: proven-not.
/// * Typing began but Herdr confirmed no write, and a settled second look finds the text
///   neither staged nor newly taken: the submission was cut before it landed, so proven-not.
/// * The same with the composer unreadable, or a copy showing on a leg whose baseline could
///   not be read: unproven — only a same-id recheck may decide.
fn reached_pane<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    typed: &str,
    evidence: &DeliveryEvidence<'_>,
    detail: &str,
    probable_misroute: bool,
    recipient_changed: bool,
) -> Reach {
    let pane = &info.pane_id;
    let written = evidence.written;
    let typing_began = evidence.typing_began;
    let baseline = evidence.baseline;
    let stamps: Map<String, Value> = written
        .iter()
        .filter(|(field, _)| input_written_field_from(field).is_some())
        .map(|(field, stamp)| (field.clone(), stamp.clone()))
        .collect();
    let finish = |mut reach: Reach| {
        reach.written = stamps.clone();
        reach.typing_began = typing_began || !stamps.is_empty();
        reach
    };
    if probable_misroute {
        let mut reach = Reach::no(format!(
            "it did not reach the intended program in pane {pane}: {}",
            detail.chars().take(300).collect::<String>()
        ));
        reach.reached_other = fresh_peer_in(detail);
        return finish(reach);
    }
    if recipient_changed {
        return finish(Reach::unproven(format!(
            "pane {pane} stopped holding the verified recipient around the delivery, so \
             pane-level screen and input evidence cannot attribute the prompt to the \
             intended program: {}",
            detail.chars().take(300).collect::<String>()
        )));
    }
    let state = screen_transcript(client, info, typed);
    if state.holds == Some(true) {
        return finish(Reach::yes(format!(
            "the prompt sits unsubmitted in the composer of pane {pane}"
        )));
    }
    if screen_proves_taken(&state, baseline) {
        return finish(Reach::yes(format!(
            "pane {pane} shows the prompt above its composer, taken"
        )));
    }
    if written.contains_key("prompt_written_at") {
        return finish(Reach::yes(format!(
            "Herdr confirmed the prompt and its submission key in pane {pane}"
        )));
    }
    if written.contains_key("paste_written_at") {
        let key = if written.contains_key("key_sent_at") {
            " and a key after it"
        } else {
            ""
        };
        return finish(Reach::yes(format!(
            "Herdr confirmed the paste{key} in pane {pane}"
        )));
    }
    if written.contains_key("key_sent_at") {
        // A stranded prompt's flush: an earlier pass pasted it, this one pressed a key on it.
        return finish(Reach::yes(format!(
            "Herdr confirmed a key in pane {pane} on the prompt an earlier pass typed there"
        )));
    }
    if !typing_began {
        return finish(Reach::no(format!("nothing was typed into pane {pane}")));
    }
    if state.holds == Some(false) {
        // A settled second look: the text is neither staged nor newly taken,
        // so the submission was cut before it landed.
        std::thread::sleep(Duration::from_millis(50));
        let again = screen_transcript(client, info, typed);
        if again.holds == Some(true) {
            return finish(Reach::yes(format!(
                "the prompt sits unsubmitted in the composer of pane {pane}"
            )));
        }
        if screen_proves_taken(&again, baseline) {
            return finish(Reach::yes(format!(
                "pane {pane} shows the prompt above its composer, taken"
            )));
        }
        if again.holds == Some(false) && !screen_blocks_nonarrival(&again, baseline) {
            return finish(Reach::no(format!(
                "the submission to pane {pane} was cut before it landed, and its settled \
                 composer and transcript region do not hold the prompt"
            )));
        }
    }
    finish(Reach::unproven(format!(
        "the submission to pane {pane} ended ambiguously and its composer could not be \
         read, so whether the text reached the pane is unproven"
    )))
}

/// The input kind a stamp field records, or `None`: the inverse of [`input_written_field`].
fn input_written_field_from(field: &str) -> Option<&'static str> {
    match field {
        "paste_written_at" => Some(INPUT_PASTE),
        "key_sent_at" => Some(INPUT_KEY),
        "prompt_written_at" => Some(INPUT_PROMPT),
        _ => None,
    }
}

/// [`Reach`] for a prompt filed after it misrouted [`MAX_MISROUTES`] times: each time another
/// program took it and was told to ignore it, so the target never had it.
fn misrouted_reach(pane: &str, detail: &str) -> Reach {
    let mut reach = Reach::no(format!(
        "it reached another program instead of the target in pane {pane}, {MAX_MISROUTES} \
         times, and was countermanded each time: {}",
        detail.chars().take(300).collect::<String>()
    ));
    reach.reached_other = fresh_peer_in(detail);
    reach.typing_began = true;
    reach
}

/// [`Reach`] for a paste filed after [`MAX_LOST_PASTE_PASSES`] passes found it never drawn: the
/// composer holding it now is `yes`; otherwise the pane never took it.
fn lost_paste_reach<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    typed: &str,
    baseline: Option<&TranscriptBaseline>,
) -> Reach {
    let pane = &info.pane_id;
    let state = screen_transcript(client, info, typed);
    if state.holds == Some(true) {
        return Reach::yes(format!(
            "the prompt sits unsubmitted in the composer of pane {pane}"
        ));
    }
    if screen_proves_taken(&state, baseline) {
        return Reach::yes(format!(
            "pane {pane} shows the prompt above its composer, taken"
        ));
    }
    match state.holds {
        Some(false) => Reach::no(format!(
            "pane {pane} never drew the paste in {MAX_LOST_PASTE_PASSES} passes, and its \
             composer does not hold it"
        )),
        _ => Reach::unproven(format!(
            "pane {pane} never drew the paste in {MAX_LOST_PASTE_PASSES} passes and its \
             composer could not be read, so whether the text reached the pane is unproven"
        )),
    }
}

/// Why a pending prompt's last drain stopped before typing it (#2874
/// agentctl-send-pending-no-recipient): a closed enum recorded on the item as
/// `blocked_reason`, so a head blocked for good is told apart from a lane that is merely
/// busy. The permanent classes file the prompt failed at [`BLOCKED_PASS_BOUND`]; the busy
/// classes never file for busyness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BlockedReason {
    /// The recipient check refused the pane: it no longer holds the recorded agent.
    RecipientRefused,
    /// The target pane (or its workspace or tab) is gone.
    PaneMissing,
    /// The queue's binding and the resolved target disagree.
    BindingMismatch,
    /// The composer holds a draft agentctl did not type.
    ForeignDraft,
    /// A dialog, menu, or blocking question holds the pane.
    DialogOpen,
    /// The lane is busy or a wait ran out: not ready, a lock held, a deadline passed.
    Busy,
    /// The composer could not be read.
    ComposerUnreadable,
    /// An earlier paste has not been drawn; the pane is not taking input.
    InputStalled,
    /// Anything else: counted as busy, never filed for it.
    Other,
}

impl BlockedReason {
    /// The `blocked_reason` field value.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::RecipientRefused => "recipient_refused",
            Self::PaneMissing => "pane_missing",
            Self::BindingMismatch => "binding_mismatch",
            Self::ForeignDraft => "foreign_draft",
            Self::DialogOpen => "dialog_open",
            Self::Busy => "busy",
            Self::ComposerUnreadable => "composer_unreadable",
            Self::InputStalled => "input_stalled",
            Self::Other => "other",
        }
    }

    /// Whether this class can end a pending prompt: it will refuse the same way on every
    /// pass until a person or a registry event changes it, so counted passes may file it.
    pub(crate) const fn permanent(self) -> bool {
        matches!(
            self,
            Self::RecipientRefused
                | Self::PaneMissing
                | Self::BindingMismatch
                | Self::ForeignDraft
                | Self::DialogOpen
        )
    }
}

/// Consecutive drain passes recording the same permanent [`BlockedReason`] with the
/// screen settled between passes after which the blocked prompt is filed failed (#2874):
/// event-counted, never a wall-clock verdict, so a busy lane's passes count for nothing
/// and a hot machine cannot file a prompt early. Named in the issue design beside
/// `pending_expiry_seconds`.
pub(crate) const BLOCKED_PASS_BOUND: u64 = 3;

/// A slash or goal item a working pane holds for an idle one (#3180
/// codex-goal-pending-retype). The drain records it, ordinary prompts
/// behind it pass it, and status and the watcher name it by this kind.
pub(crate) const HEAD_OF_LINE_SLASH_HELD: &str = "head_of_line_slash_held";

/// The command word of an idle-gated slash item, or `None`. The gate is
/// the readiness one: stored text opening with `/`. Only the first word
/// ever leaves the queue document, so a goal's objective doesn't ride
/// into status or a watcher notice.
fn slash_command(document: &Map<String, Value>) -> Option<String> {
    let text = message_text(document).ok()?;
    let text = text.trim_start();
    if !text.starts_with('/') {
        return None;
    }
    Some(text.split_whitespace().next()?.chars().take(64).collect())
}

/// Whether a queued document is an ordinary prompt a working pane may
/// take behind a held slash (#3180).
fn ordinary_queued(document: &Map<String, Value>) -> bool {
    // An ordering item isn't ordinary work behind a slash: the slash's
    // own orientation can't pass it, and a barrier means the slash
    // itself is held, so neither may turn a slash wait into a probe or
    // swell the count status reports.
    !document.contains_key(agent_queue::queue::DELIVERY_ORDER)
        && message_text(document).is_ok()
        && slash_command(document).is_none()
}

/// The blocked class a drain's recorded `detail` names. Order matters: the specific
/// permanent refusals are recognised before the busy fallbacks their texts can also
/// mention.
pub(crate) fn classify_blocked(detail: &str) -> BlockedReason {
    let lower = detail.to_lowercase();
    if crate::submission::is_composer_unreadable(detail) {
        return BlockedReason::ComposerUnreadable;
    }
    if crate::submission::is_input_stalled(detail)
        || crate::submission::is_late_paste_lost(detail)
        || crate::unknown_harness::is_stranded_prompt(detail)
    {
        return BlockedReason::InputStalled;
    }
    if lower.contains("composer already holds unsubmitted text")
        || lower.contains("composer is occupied by an unattributed draft")
        || lower.contains("refusing to append")
    {
        return BlockedReason::ForeignDraft;
    }
    if lower.contains("pane_not_found")
        || lower.contains("workspace_not_found")
        || lower.contains("tab_not_found")
        || lower.contains("pane-missing")
        || lower.contains("no such pane")
    {
        return BlockedReason::PaneMissing;
    }
    if lower.contains("target moved from locked pane")
        || lower.contains("queue is bound")
        || lower.contains("binding mismatch")
        || lower.contains("does not match the queue")
    {
        return BlockedReason::BindingMismatch;
    }
    if lower.contains("refusing input")
        || lower.contains("recipient")
        || lower.contains("workspace is")
        || lower.contains("cwd is")
    {
        return BlockedReason::RecipientRefused;
    }
    if lower.contains("is blocked")
        || lower.contains("dialog or menu may be open")
        || lower.contains("blocking question")
    {
        return BlockedReason::DialogOpen;
    }
    if lower.contains(NOT_READY)
        || lower.contains("stayed held for the drain")
        || detail.contains(PROBE_CUT_SHORT)
        || lower.contains("deadline passed")
        || lower.contains("cancelled before")
        || lower.contains("waits for the agent")
        || lower.contains("did not accept the prompt")
        || lower.contains("burst pacing")
        || lower.contains("admission hold bound")
        || lower.contains("composer read failed")
        || lower.contains("no composer model")
        || lower.contains(HEAD_OF_LINE_SLASH_HELD)
    {
        return BlockedReason::Busy;
    }
    BlockedReason::Other
}

/// A hash of the target's visible screen now, for the settled-screen count: `Some` of the
/// hash when the screen was read, `Some("pane-missing")` when Herdr positively reports
/// the pane gone (a gone pane's screen is settled by definition), `None` when the screen
/// could not be read, which settles nothing.
fn settled_screen_hash<A: AgentApi + ?Sized>(
    client: &A,
    pane: &str,
    detail: &str,
) -> Option<String> {
    // Only a permanent block counts settled passes; `note_blocked`
    // discards the hash for every other class, so reading the screen for a
    // busy pane would be a Herdr call under the locks for nothing.
    if !classify_blocked(detail).permanent() {
        return None;
    }
    match client.read_visible_screen(pane) {
        Ok(screen) => Some(format!("{:x}", Sha256::digest(screen.as_bytes()))),
        Err(error) => {
            let detail = error.to_string().to_lowercase();
            (detail.contains("pane_not_found")
                || detail.contains("workspace_not_found")
                || detail.contains("tab_not_found"))
            .then(|| "pane-missing".to_owned())
        }
    }
}

/// Record one blocked drain pass on `document` (#2874): the closed reason class, and —
/// for a permanent class — the count of consecutive passes recording that class with the
/// screen settled (unchanged) between passes. A pass whose screen could not be read, or
/// whose screen changed, does not advance the count. Returns whether the count reached
/// [`BLOCKED_PASS_BOUND`], so the caller files the prompt failed and its followers proceed.
fn note_blocked(
    document: &mut Map<String, Value>,
    detail: &str,
    screen_hash: Option<&str>,
) -> bool {
    let reason = classify_blocked(detail);
    let previous_reason = document
        .get("blocked_reason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let previous_passes = document
        .get("blocked_passes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let previous_screen = document
        .get("blocked_screen")
        .and_then(Value::as_str)
        .map(str::to_owned);
    document.insert("blocked_reason".to_owned(), json!(reason.as_str()));
    if document.contains_key(agent_queue::queue::DELIVERY_ORDER) {
        // Blocked passes never file an ordering item. The block is a
        // state of the pane, not of the teaching, and filing it would
        // release everything behind it untaught; the attempt bound
        // stays, because attempts are the item's own accounting.
        document.remove("blocked_passes");
        document.remove("blocked_screen");
        return false;
    }
    if !reason.permanent() {
        document.remove("blocked_passes");
        document.remove("blocked_screen");
        return false;
    }
    let Some(hash) = screen_hash else {
        return false;
    };
    let passes = if previous_reason.as_deref() == Some(reason.as_str())
        && previous_screen.as_deref() == Some(hash)
        && previous_passes > 0
    {
        previous_passes.saturating_add(1)
    } else {
        1
    };
    document.insert("blocked_passes".to_owned(), json!(passes));
    document.insert("blocked_screen".to_owned(), json!(hash));
    passes >= BLOCKED_PASS_BOUND
}

/// File a permanently blocked prompt failed (#2874): never typed, so reached is
/// proven-not and its sender may resend; the prompts behind it proceed in the same drain.
/// `path` is the item's current file (pending lane or inflight).
fn file_blocked(
    directories: &QueueDirectories,
    path: &Path,
    mut document: Map<String, Value>,
    detail: &str,
    pane: &str,
    attempts: u64,
) -> AgentResult<()> {
    let reason = classify_blocked(detail);
    let filed_detail = format!(
        "blocked_{}: {detail}; filed after {BLOCKED_PASS_BOUND} consecutive drain passes \
         recording the same permanent block with the screen settled between them; never typed",
        reason.as_str()
    );
    let attempts = attempts.saturating_add(1);
    document.insert("delivery_attempts".to_owned(), json!(attempts));
    document.insert("tui_delivery_attempts".to_owned(), json!(attempts));
    document.insert("delivery_error".to_owned(), json!(filed_detail.clone()));
    document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
    document.remove("possibly_submitted");
    Reach::no(format!(
        "nothing was typed into pane {pane}: the prompt was blocked ({}) on every pass",
        reason.as_str()
    ))
    .record(&mut document, pane);
    strip_paste_stamps(&mut document);
    document.remove("inflight_at");
    atomic_json(path, &Value::Object(document))?;
    let filename = path
        .file_name()
        .expect("validated queued filename")
        .to_owned();
    let failed_path = agent_queue::queue::transition_into_failed(directories, path)?;
    failed_metadata(&failed_path, "possibly_submitted", &filed_detail)?;
    agent_queue::queue::remove_claim_lock(directories, &filename);
    Ok(())
}

/// What a plain (unmanaged) delivery pins at claim time (#1596
/// readback-composer-raw-clients): the exact pane and, when reported, its terminal,
/// anchored by the harness process when one can be pinned, else by the reported
/// session. In memory only: a crash after the inflight barrier already quarantines,
/// and a durable pin would break a long-pending prompt after a legitimate restart.
struct PlainRecipientPin {
    pane_id: String,
    terminal_id: Option<String>,
    agent: Option<String>,
    session: Option<(Option<String>, String)>,
    process: Option<CustomProcessIdentity>,
}

impl PlainRecipientPin {
    /// Pin `info`, the readiness snapshot, before the first input effect. A pane with
    /// neither a pinnable harness process nor a reported session is refused, as a
    /// managed unanchored record is: a replacement in the same pane could not be told
    /// apart. A process query that fails leaves the process unobtainable, so the
    /// reported session anchors instead when there is one.
    fn new<A: AgentApi + ?Sized>(client: &A, info: &AgentPaneInfo) -> Result<Self, String> {
        let session = info
            .session_value
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| (info.session_agent.clone(), value.to_owned()));
        let kind = info
            .agent
            .as_deref()
            .or(info.session_agent.as_deref())
            .unwrap_or_default();
        let (process, process_error) = match client.harness_identity(&info.pane_id, kind) {
            Ok(process) => (process, None),
            Err(error) => (None, Some(error.to_string())),
        };
        if process.is_none() && session.is_none() {
            return Err(format!(
                "refusing input to pane {}: it pins no harness process or reported \
                 session, so a replacement in the same pane could not be told apart{}",
                info.pane_id,
                process_error
                    .map(|error| format!(" (the process check failed: {error})"))
                    .unwrap_or_default()
            ));
        }
        Ok(Self {
            pane_id: info.pane_id.clone(),
            terminal_id: info.terminal_id.clone(),
            agent: info.agent.clone(),
            session,
            process,
        })
    }

    /// Recheck the exact pane, never a re-resolved target. Cwd, tab, and workspace are
    /// not pinned: a legitimate move does not change the recipient. Before typing, the
    /// harness and reported session must still be the readiness ones, so a swap between
    /// readiness and the process capture cannot pin the replacement. Afterwards a
    /// process anchor stands alone, because a slash clear may change the session in
    /// the same process; a session anchor must still report that session.
    fn check<A: AgentApi + ?Sized>(
        &self,
        client: &A,
        runtime: &dyn AgentRuntime,
        before_typing: bool,
    ) -> Result<(), String> {
        let current = client
            .pane_info_with_runtime(&self.pane_id, runtime)
            .map_err(|error| format!("pane {} identity check failed: {error}", self.pane_id))?;
        let mut failures = Vec::new();
        if current.pane_id != self.pane_id {
            failures.push(format!("pane is {}", current.pane_id));
        }
        if self.terminal_id.is_some() && current.terminal_id != self.terminal_id {
            failures.push("its terminal changed".to_owned());
        }
        if before_typing && self.agent.is_some() && current.agent != self.agent {
            failures.push(format!(
                "its harness is {:?}, not {:?}",
                current.agent, self.agent
            ));
        }
        let session_holds = self.session.as_ref().is_none_or(|(agent, value)| {
            current.session_agent == *agent && current.session_value.as_deref() == Some(value)
        });
        if (before_typing || self.process.is_none()) && !session_holds {
            failures.push("its reported session changed".to_owned());
        }
        if let Some(process) = &self.process {
            match client.verify_harness_identity(&self.pane_id, process) {
                Ok(true) => {}
                Ok(false) => failures.push(format!(
                    "the pinned harness process (pid {}) is no longer its foreground \
                     harness process",
                    process.pid
                )),
                Err(error) => {
                    return Err(format!(
                        "pane {} identity check failed: {error}",
                        self.pane_id
                    ))
                }
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "recipient changed in pane {}: {}",
                self.pane_id,
                failures.join("; ")
            ))
        }
    }
}

fn deliver_one<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
    working_timeout: Duration,
    runtime: &dyn AgentRuntime,
) -> std::result::Result<Delivered, Undelivered> {
    // No transport is handed a text the queue's text rule would still change (#2804); the
    // refusal's kind makes the drain file the prompt instead of holding the queue behind it. A
    // stranded prompt's flush types nothing (it only presses Enter on text an earlier pass
    // left in the editor), so it is never refused: filing it would leave that text in the
    // editor while saying nothing was typed.
    if !runtime.stranded_retry() {
        if let Some(refusal) = crate::submission::text_refusal(text) {
            return Ok(Delivered::NotStaged(refusal));
        }
    }
    // A managed workspace client checks its record around every effect itself. A
    // plain client gets a claim-time pin instead (#1596): pinned after readiness and
    // before the first effect, rechecked on the exact pane just before submission and
    // again after submission plus any working wait. This detects a pane swapped
    // between check and write; it does not prevent the one wrong write, which is why
    // a failed post-check quarantines rather than retries.
    if client.guards_delivery_recipient() {
        return deliver_one_unchecked(client, info, text, working_timeout, runtime);
    }
    let pin = match PlainRecipientPin::new(client, info) {
        Ok(pin) => pin,
        Err(detail) => return Ok(Delivered::NotStaged(format!("{detail}; nothing was typed"))),
    };
    if let Err(detail) = pin.check(client, runtime, true) {
        return Ok(Delivered::NotStaged(format!("{detail}; nothing was typed")));
    }
    let outcome = deliver_one_unchecked(client, info, text, working_timeout, runtime);
    // A confirmed delivery, an ambiguous failure, and a not-staged outcome that began
    // typing (a stranded paste) all need the post-check: a printed receipt or a
    // working transition from a replacement proves nothing about the recipient, and
    // `recipient_changed` keeps the pane's screen from rescuing the filing. Nothing
    // typed stays pending unchecked, and a countermanded misroute is already settled.
    let may_have_typed = match &outcome {
        Ok(Delivered::Confirmed { .. }) | Err(_) => true,
        Ok(Delivered::NotStaged(_)) => runtime.typed_anything() == Some(true),
        Ok(Delivered::Misrouted(_)) => false,
    };
    if !may_have_typed {
        return outcome;
    }
    let Err(detail) = pin.check(client, runtime, false) else {
        return outcome;
    };
    let (probable_misroute, detail) = match outcome {
        Err(failed) => (
            failed.probable_misroute,
            format!("{}; {detail}", failed.error),
        ),
        _ => (false, detail),
    };
    Err(Undelivered {
        error: AgentError::delivery(format!(
            "{detail}; prompt may have been submitted and is quarantined, never \
             reported delivered"
        )),
        probable_misroute,
        recipient_changed: true,
    })
}

fn deliver_one_unchecked<A: AgentApi + ?Sized>(
    client: &A,
    info: &AgentPaneInfo,
    text: &str,
    working_timeout: Duration,
    runtime: &dyn AgentRuntime,
) -> std::result::Result<Delivered, Undelivered> {
    let submission = match client.submit_with_runtime(&info.pane_id, text, runtime) {
        Ok(submission) => submission,
        // A recipient check refused the first input effect: nothing reached the pane.
        Err(error) if error.kind() == AdapterErrorKind::NotStaged => {
            return Ok(Delivered::NotStaged(error.to_string()))
        }
        Err(error) if error.kind() == AdapterErrorKind::MisrouteRecovered => {
            return Ok(Delivered::Misrouted(error.to_string()))
        }
        Err(error) if error.kind() == AdapterErrorKind::ProbableMisroute => {
            return Err(Undelivered {
                error: AgentError::delivery(format!(
                    "pane {}: PROBABLE MISROUTE, quarantined: {error}",
                    info.pane_id
                )),
                probable_misroute: true,
                recipient_changed: false,
            })
        }
        // Cancelled before the first input (a sender whose deadline ran out while it waited
        // behind another): nothing reached the pane, so the prompt stays pending and is tried
        // again, never set aside as possibly submitted (#884 pane-lock-held-on-unobserved-paste).
        Err(error)
            if error.kind() == AdapterErrorKind::Cancelled
                && runtime.typed_anything() == Some(false) =>
        {
            return Ok(Delivered::NotStaged(format!(
                "pane {}: delivery was cancelled before anything was typed: {error}",
                info.pane_id
            )))
        }
        Err(error) if error.kind() == AdapterErrorKind::RecipientChanged => {
            return Err(Undelivered {
                error: AgentError::delivery(format!(
                    "pane {} agent-prompt outcome is unknown; prompt may have been submitted: {error}",
                    info.pane_id
                )),
                probable_misroute: false,
                recipient_changed: true,
            })
        }
        // #2838: the queue stamps typing durably before a slash command's
        // first input effect, so an unstamped generic failure (a record or
        // screen read on the way there) typed nothing and stays pending,
        // rather than losing the command as possibly submitted.
        Err(error)
            if runtime.raw_slash().is_some() && runtime.typed_anything() == Some(false) =>
        {
            return Ok(Delivered::NotStaged(format!(
                "pane {}: {error}; nothing was typed",
                info.pane_id
            )))
        }
        Err(error) => {
            return Err(AgentError::delivery(format!(
                "pane {} agent-prompt outcome is unknown; prompt may have been submitted: {error}",
                info.pane_id
            ))
            .into())
        }
    };
    match submission {
        // The screen already proved the prompt left the composer. A lifecycle
        // transition adds nothing and is absent when the agent queues the prompt.
        // A weak verification counts only once its wait settled: see `SubmissionReceipt::settled`.
        // A receipt that neither printed nor settled proves nothing about the recipient.
        Submission::Verified(receipt) if !receipt.printed && !receipt.settled => {
            return Err(AgentError::delivery(format!(
                "pane {} submission receipt neither printed nor settled; prompt may have been submitted",
                info.pane_id
            ))
            .into())
        }
        Submission::Verified(receipt) => {
            return Ok(Delivered::Confirmed {
                verified: true,
                evidence: Some(receipt.evidence),
                queued: receipt.queued,
            })
        }
        Submission::NotStaged(reason) => return Ok(Delivered::NotStaged(reason)),
        // #2838: a lifecycle transition is no harness answer, so an
        // unconfirmed slash submission is possibly submitted, never
        // confirmed by the working wait below.
        Submission::Unconfirmed if runtime.raw_slash().is_some() => {
            return Err(AgentError::delivery(format!(
                "pane {} slash submission showed no harness answer; prompt may have been \
                 submitted",
                info.pane_id
            ))
            .into())
        }
        Submission::Unconfirmed => {}
    }
    // A confirmation key (such as a goal-replacement Enter) can itself misroute.
    let misrouted = |error: &AdapterError| -> Option<std::result::Result<Delivered, Undelivered>> {
        match error.kind() {
            AdapterErrorKind::MisrouteRecovered => {
                Some(Ok(Delivered::Misrouted(error.to_string())))
            }
            AdapterErrorKind::ProbableMisroute => Some(Err(Undelivered {
                error: AgentError::delivery(format!(
                    "pane {}: PROBABLE MISROUTE, quarantined: {error}",
                    info.pane_id
                )),
                probable_misroute: true,
                recipient_changed: false,
            })),
            // The confirmation came from a pane that no longer holds the recipient.
            AdapterErrorKind::RecipientChanged => Some(Err(Undelivered {
                error: AgentError::delivery(format!(
                    "pane {} did not confirm idle/done -> working submission: {error}",
                    info.pane_id
                )),
                probable_misroute: false,
                recipient_changed: true,
            })),
            _ => None,
        }
    };
    // At the real submission deadline (never at an intermediate chunk of the
    // wait), a staged prompt the agent never accepted is taken back out of its
    // editor when the client can prove that (#2683), so it stays pending
    // instead of quarantined as possibly submitted.
    let withdraw_at_deadline =
        |error: &AdapterError| -> Option<std::result::Result<Delivered, Undelivered>> {
            if runtime.raw_slash().is_some() {
                // #2838: never taken back to stay pending and be typed again.
                return None;
            }
            match client.withdraw_staged_prompt(&info.pane_id, runtime) {
                Ok(Some(detail)) => Some(Ok(Delivered::NotStaged(detail))),
                Ok(None) => None,
                Err(detail) => Some(Err(AgentError::delivery(format!(
                    "pane {} did not confirm idle/done -> working submission: {error}; \
                 taking the staged prompt back out failed: {detail}",
                    info.pane_id
                ))
                .into())),
            }
        };
    let Some(chunk) = runtime.delivery_wait_chunk() else {
        let millis = working_timeout.as_millis().clamp(1, u64::MAX.into()) as u64;
        return match client.wait_agent_status_with_runtime(
            &info.pane_id,
            "working",
            millis,
            runtime,
        ) {
            Ok(()) => Ok(Delivered::Confirmed {
                verified: client.working_wait_proves_printed(),
                evidence: None,
                queued: false,
            }),
            Err(error) => misrouted(&error)
                .or_else(|| withdraw_at_deadline(&error))
                .unwrap_or_else(|| {
                    Err(AgentError::delivery(format!(
                        "pane {} did not confirm idle/done -> working submission: {error}",
                        info.pane_id
                    ))
                    .into())
                }),
        };
    };
    let deadline = runtime.monotonic().saturating_add(working_timeout);
    let mut last_error = None;
    loop {
        if runtime.cancelled() {
            return Err(AgentError::delivery(format!(
                "pane {} delivery was cancelled after terminal injection; outcome is unknown",
                info.pane_id
            ))
            .into());
        }
        let remaining = deadline.saturating_sub(runtime.monotonic());
        if remaining.is_zero() {
            let detail = last_error.unwrap_or_else(|| "working-state deadline elapsed".to_owned());
            let error = AdapterError::unavailable(detail.clone());
            if let Some(outcome) = withdraw_at_deadline(&error) {
                return outcome;
            }
            return Err(AgentError::delivery(format!(
                "pane {} did not confirm idle/done -> working submission: {detail}",
                info.pane_id
            ))
            .into());
        }
        let wait = chunk.min(remaining);
        let millis = wait.as_millis().clamp(1, u64::MAX.into()) as u64;
        match client.wait_agent_status_with_runtime(&info.pane_id, "working", millis, runtime) {
            Ok(()) => {
                return Ok(Delivered::Confirmed {
                    verified: client.working_wait_proves_printed(),
                    evidence: None,
                    queued: false,
                })
            }
            Err(error) => {
                if let Some(outcome) = misrouted(&error) {
                    return outcome;
                }
                last_error = Some(error.to_string());
            }
        }
    }
}

fn binding(target: &Target) -> AgentResult<Value> {
    let expected_cwd = target
        .expected_cwd
        .as_deref()
        .map(real_path)
        .transpose()?
        .map(|path| path.display().to_string());
    if let Some(value) = target.session_value.as_deref() {
        Ok(json!({
            "kind": "session",
            "agent": target.session_agent,
            "value": value,
            "expected_agent": target.expected_agent,
            "expected_workspace": target.expected_workspace,
            "expected_cwd": expected_cwd,
        }))
    } else {
        Ok(json!({
            "kind": "pane",
            "pane_id": target.pane_id,
            "expected_agent": target.expected_agent,
            "expected_workspace": target.expected_workspace,
            "expected_cwd": expected_cwd,
        }))
    }
}

fn same_binding_identity(left: &Value, right: &Value) -> bool {
    left == right
}

fn binding_identity_matches(
    actual: &Value,
    expected: &Value,
    allow_legacy_workspace_binding: bool,
) -> bool {
    if same_binding_identity(actual, expected) {
        return true;
    }
    let (Some(mut compatible), Some(expected)) =
        (actual.as_object().cloned(), expected.as_object())
    else {
        return false;
    };
    if !allow_legacy_workspace_binding
        || !expected
            .get("expected_workspace")
            .is_some_and(Value::is_null)
        || !compatible
            .get("expected_workspace")
            .is_some_and(Value::is_string)
    {
        return false;
    }
    compatible.insert("expected_workspace".to_owned(), Value::Null);
    &compatible == expected
}

#[cfg(test)]
fn bind_queue(root: &Path, target: &Target) -> AgentResult<()> {
    bind_queue_with_runtime(root, target, &SystemRuntime::default(), false).map(|_| ())
}

fn bind_queue_with_runtime(
    root: &Path,
    target: &Target,
    runtime: &dyn AgentRuntime,
    allow_legacy_workspace_binding: bool,
) -> AgentResult<QueueDirectoryIdentity> {
    validate_target_authority(target)?;
    prepare(root)?;
    let directory_identity = queue_directory_identity(root)?;
    let lock_path = root.join(".binding.lock");
    let binding_path = root.join("target.json");
    let lock = open_private_lock(&lock_path, "queue binding lock")?;
    lock_exclusive_with_runtime(&lock, &lock_path, "queue binding", runtime)?;
    let lock = agent_queue::fsio::HeldLock::new(lock);
    verify_queue_lock(
        root,
        directory_identity,
        &lock_path,
        &lock,
        "queue binding lock",
    )?;
    let expected = binding(target)?;
    match fs::symlink_metadata(&binding_path) {
        Ok(_) => {
            let actual = read_private_json(&binding_path)?;
            if !binding_identity_matches(&actual, &expected, allow_legacy_workspace_binding) {
                return Err(AgentError::delivery(format!(
                    "queue {} is bound to {actual}, refusing different target {expected}",
                    root.display()
                )));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            atomic_json(&binding_path, &expected)?;
        }
        Err(error) => {
            return Err(io_error(
                "inspect queue target binding",
                &binding_path,
                error,
            ))
        }
    }
    Ok(directory_identity)
}

/// Replace one queue's exact target binding after a verified pane move.
///
/// Delivery is excluded while the binding changes. The old binding must be
/// byte-semantically identical to `previous`; accepting `replacement` makes
/// recovery idempotent when the binding commit succeeded but the surrounding
/// agent-record commit did not.
#[cfg(test)]
pub(crate) fn rebind_queue(
    root: &Path,
    previous: &Target,
    replacement: &Target,
) -> AgentResult<()> {
    validate_target_authority(previous)?;
    validate_target_authority(replacement)?;
    prepare(root)?;
    let directory_identity = queue_directory_identity(root)?;

    let delivery_path = root.join(".delivery.lock");
    let delivery = open_private_lock(&delivery_path, "queue delivery lock")?;
    lock_exclusive_with_runtime(
        &delivery,
        &delivery_path,
        "queue delivery",
        &SystemRuntime::default(),
    )?;
    verify_queue_lock(
        root,
        directory_identity,
        &delivery_path,
        &delivery,
        "queue delivery lock",
    )?;

    let binding_lock_path = root.join(".binding.lock");
    let binding_lock = open_private_lock(&binding_lock_path, "queue binding lock")?;
    lock_exclusive_with_runtime(
        &binding_lock,
        &binding_lock_path,
        "queue binding",
        &SystemRuntime::default(),
    )?;
    verify_queue_lock(
        root,
        directory_identity,
        &binding_lock_path,
        &binding_lock,
        "queue binding lock",
    )?;

    let path = root.join("target.json");
    let old = binding(previous)?;
    let new = binding(replacement)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let actual = read_private_json(&path)?;
            if !same_binding_identity(&actual, &old) && !same_binding_identity(&actual, &new) {
                return Err(AgentError::delivery(format!(
                    "queue {} is bound to {actual}, refusing move from {old} to {new}",
                    root.display()
                )));
            }
            if actual != new {
                atomic_json(&path, &new)?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => atomic_json(&path, &new)?,
        Err(error) => return Err(io_error("inspect queue target binding", &path, error)),
    }
    Ok(())
}

pub(crate) fn rebind_queue_after<T, F>(
    root: &Path,
    previous: &Target,
    already_replacement: Option<&Target>,
    allow_legacy_workspace_binding: bool,
    operation: F,
) -> AgentResult<T>
where
    F: FnOnce() -> AgentResult<(Target, T)>,
{
    rebind_queue_after_with_runtime(
        root,
        previous,
        already_replacement,
        allow_legacy_workspace_binding,
        operation,
        &SystemRuntime::default(),
    )
}

pub(crate) fn rebind_queue_after_with_runtime<T, F>(
    root: &Path,
    previous: &Target,
    already_replacement: Option<&Target>,
    allow_legacy_workspace_binding: bool,
    operation: F,
    runtime: &dyn AgentRuntime,
) -> AgentResult<T>
where
    F: FnOnce() -> AgentResult<(Target, T)>,
{
    validate_target_authority(previous)?;
    prepare(root)?;
    let directory_identity = queue_directory_identity(root)?;
    let delivery_path = root.join(".delivery.lock");
    let delivery = open_private_lock(&delivery_path, "queue delivery lock")?;
    lock_exclusive_with_runtime(&delivery, &delivery_path, "queue delivery", runtime)?;
    verify_queue_lock(
        root,
        directory_identity,
        &delivery_path,
        &delivery,
        "queue delivery lock",
    )?;
    let binding_lock_path = root.join(".binding.lock");
    let binding_lock = open_private_lock(&binding_lock_path, "queue binding lock")?;
    lock_exclusive_with_runtime(&binding_lock, &binding_lock_path, "queue binding", runtime)?;
    verify_queue_lock(
        root,
        directory_identity,
        &binding_lock_path,
        &binding_lock,
        "queue binding lock",
    )?;
    let path = root.join("target.json");
    let old = binding(previous)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let actual = read_private_json(&path)?;
            let replacement_allowed = already_replacement
                .map(binding)
                .transpose()?
                .as_ref()
                .is_some_and(|replacement| same_binding_identity(&actual, replacement));
            if !binding_identity_matches(&actual, &old, allow_legacy_workspace_binding)
                && !replacement_allowed
            {
                return Err(AgentError::delivery(format!(
                    "queue {} is bound to {actual}, refusing move from {old}",
                    root.display()
                )));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error("inspect queue target binding", &path, error)),
    }
    let (replacement, result) = operation()?;
    validate_target_authority(&replacement)?;
    atomic_json(&path, &binding(&replacement)?)?;
    Ok(result)
}

/// The queue's recorded target binding and the binding `target` would need, when the two
/// disagree; `None` while they agree or the queue is not bound yet. `agentctl status` names such
/// a mismatch, which refuses every send and drain (#1020 agentctl-rebind-queue-target).
pub(crate) fn queue_binding_mismatch(
    root: &Path,
    target: &Target,
) -> AgentResult<Option<(Value, Value)>> {
    let binding_path = root.join("target.json");
    let actual = match fs::symlink_metadata(&binding_path) {
        Ok(_) => read_private_json(&binding_path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(io_error(
                "inspect queue target binding",
                &binding_path,
                error,
            ))
        }
    };
    let expected = binding(target)?;
    Ok((!binding_identity_matches(&actual, &expected, true)).then_some((actual, expected)))
}

fn validate_existing_binding(
    root: &Path,
    target: &Target,
    allow_legacy_workspace_binding: bool,
) -> AgentResult<()> {
    let binding_path = root.join("target.json");
    let actual = match fs::symlink_metadata(&binding_path) {
        Ok(_) => read_private_json(&binding_path)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(io_error(
                "inspect queue target binding",
                &binding_path,
                error,
            ))
        }
    };
    let expected = binding(target)?;
    if !binding_identity_matches(&actual, &expected, allow_legacy_workspace_binding) {
        return Err(AgentError::delivery(format!(
            "queue {} is bound to {actual}, refusing different target {expected}",
            root.display()
        )));
    }
    Ok(())
}

pub(crate) fn validate_target_authority(target: &Target) -> AgentResult<()> {
    let pane = target
        .pane_id
        .as_deref()
        .is_some_and(|value| !value.is_empty());
    let session = target
        .session_value
        .as_deref()
        .is_some_and(|value| !value.is_empty());
    if pane || session {
        Ok(())
    } else {
        Err(AgentError::delivery(
            "target needs --pane or a stable session value",
        ))
    }
}

/// One held host-wide target lock. Dropping it releases every file it holds.
///
/// It holds the file under the account-state root and, while editions that know only the
/// shared `/tmp` root may still run, the compatibility file there as well, so a new and an
/// old process still exclude each other. Both are taken in that fixed order by every new
/// process, and an old process takes only the `/tmp` file, so the two orders cannot deadlock.
pub(crate) struct TargetLock {
    _account: agent_queue::fsio::HeldLock,
    _legacy: agent_queue::fsio::HeldLock,
}

/// The lock files for one target name, in acquisition order: account state, then `/tmp`.
pub(crate) fn target_lock_paths(name: &str) -> AgentResult<[PathBuf; 2]> {
    let file = format!("{}.lock", pane_lock_digest(name));
    let [account, legacy] = target_lock_roots()?;
    create_private_directory(&account, "host-wide target lock directory", true, false)?;
    create_private_directory(
        &legacy,
        "legacy host-wide target lock directory",
        true,
        false,
    )?;
    Ok([account.join(&file), legacy.join(file)])
}

/// Open and lock every file of one target lock in order, waiting on each with `wait`.
fn lock_target_with(
    name: &str,
    purpose: &str,
    mut wait: impl FnMut(&File, &Path) -> AgentResult<()>,
) -> AgentResult<TargetLock> {
    let [account_path, legacy_path] = target_lock_paths(name)?;
    // Held as soon as taken, so a failure on the second file releases the first (#1032).
    let account =
        agent_queue::fsio::HeldLock::new(lock_current_file(&account_path, purpose, &mut wait)?);
    let legacy =
        agent_queue::fsio::HeldLock::new(lock_current_file(&legacy_path, purpose, &mut wait)?);
    if let (Some(account_directory), Some(legacy_directory)) =
        (account_path.parent(), legacy_path.parent())
    {
        refresh_lock_files_when_due(
            &account_directory.join(LEGACY_REFRESH_MARKER),
            legacy_directory,
        );
    }
    Ok(TargetLock {
        _account: account,
        _legacy: legacy,
    })
}

/// Open and lock the file at `path`, retrying until the locked file is still the one the path
/// names, then set its modification time to now.
///
/// The host's daily cleaner deletes `/tmp` files by modification time, so it can unlink a lock
/// file while a sender waits on it. A sender that then took the lock would hold a file no
/// other process can open, while the next sender locked a fresh file at the same path; the
/// check after locking sends it back to contend on the file that is there.
/// How often taking a target lock refreshes the file's modification time: the
/// `/tmp` cleaner works in days, so an hourly refresh protects exactly as well
/// as one per acquisition did, without a timestamp write (and its filesystem
/// journal) on every delivery attempt of a busy watcher (#932).
const TARGET_LOCK_MTIME_REFRESH: Duration = Duration::from_secs(60 * 60);

fn lock_current_file(
    path: &Path,
    purpose: &str,
    wait: &mut dyn FnMut(&File, &Path) -> AgentResult<()>,
) -> AgentResult<File> {
    loop {
        let file = open_private_lock(path, purpose)?;
        wait(&file, path)?;
        let held = file
            .metadata()
            .map_err(|error| io_error(&format!("inspect {purpose}"), path, error))?;
        match fs::symlink_metadata(path) {
            Ok(current) if current.dev() == held.dev() && current.ino() == held.ino() => {
                let fresh = held
                    .modified()
                    .ok()
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age < TARGET_LOCK_MTIME_REFRESH);
                if !fresh {
                    file.set_modified(SystemTime::now())
                        .map_err(|error| io_error(&format!("mark {purpose} used"), path, error))?;
                }
                return Ok(file);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(&format!("inspect {purpose}"), path, error)),
        }
    }
}

/// The account-state file whose modification time records the last refresh of the `/tmp` lock
/// files. It lives outside `/tmp`, so the cleaner never removes it.
const LEGACY_REFRESH_MARKER: &str = "legacy-locks-refreshed";

/// How often senders refresh the `/tmp` lock files: far inside the cleaner's four days, and
/// rare enough that a steady stream of deliveries does not scan a directory each time.
const LEGACY_REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Refresh every lock file in `directory` unless `marker` shows a refresh within the last
/// [`LEGACY_REFRESH_INTERVAL`]. A missing marker, or one dated in the future, is due.
fn refresh_lock_files_when_due(marker: &Path, directory: &Path) {
    let now = SystemTime::now();
    let fresh = fs::metadata(marker)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age < LEGACY_REFRESH_INTERVAL);
    if fresh {
        return;
    }
    // A marker that cannot be written only means the next sender refreshes again.
    let _ = OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(marker)
        .and_then(|file| file.set_modified(now));
    refresh_lock_files(directory);
}

/// Set the modification time of every lock file in `directory` to now.
///
/// Refreshing only the file a sender locks leaves two gaps. The cleaner examines a file and
/// deletes it a moment later, so a file that was four days old when examined can be deleted
/// just after a sender refreshed and locked it. And a target no one sends to for four days
/// ages out while a process that takes only the `/tmp` file may still open it. Refreshing the
/// whole directory at least hourly means no file there reaches four days while any process
/// that takes both files delivers on the host. Failures are ignored: a file that another
/// sender is creating or the cleaner is deleting needs nothing from this sender, whose own
/// lock is already valid.
fn refresh_lock_files(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().as_bytes().ends_with(b".lock") {
            continue;
        }
        let Ok(path) = CString::new(entry.path().as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: `path` is NUL-terminated and outlives the call; null times mean now.
        unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                path.as_ptr(),
                std::ptr::null(),
                libc::AT_SYMLINK_NOFOLLOW,
            );
        }
    }
}

/// Lock one target like [`lock_target`], giving up after `within` instead of waiting.
///
/// Used where the caller already holds another target lock, so it can never deadlock.
pub(crate) fn lock_target_within(
    name: &str,
    purpose: &str,
    within: Duration,
) -> AgentResult<TargetLock> {
    let deadline = Instant::now() + within;
    lock_target_with(name, purpose, |file, path| loop {
        match FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(AgentError::delivery(format!(
                        "{purpose} for {name} is held by another sender"
                    )));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(io_error(&format!("lock {purpose}"), path, error)),
        }
    })
}

/// Lock one target name, blocking until every holder releases it.
pub(crate) fn lock_target(name: &str, purpose: &str) -> AgentResult<TargetLock> {
    lock_target_with(name, purpose, |file, path| {
        FileExt::lock_exclusive(file)
            .map_err(|error| io_error(&format!("lock {purpose}"), path, error))
    })
}

/// The directory every agentctl process for this user serialises pane delivery in.
///
/// It is account state, resolved from the account database rather than `$HOME` or
/// `$TMPDIR`, so callers with different environments still meet on one file. It must not be
/// under `/tmp` or `/var/tmp`: the host's daily cleaner deletes files there by modification
/// time, and a lock file is never written, so once the file was four days old the cleaner
/// could delete it while it was held and a second sender would lock a fresh file at the same
/// path.
fn host_target_lock_root() -> AgentResult<PathBuf> {
    target_lock_root_under(crate::client::account_home()?)
}

/// The account-state lock root under `home`, which must be absolute: a relative home would
/// resolve against each caller's working directory, so senders started in different
/// directories would lock different files.
fn target_lock_root_under(home: PathBuf) -> AgentResult<PathBuf> {
    if !home.is_absolute() {
        return Err(AgentError::delivery(format!(
            "account home directory is not an absolute path: {}",
            home.display()
        )));
    }
    Ok(home.join(".local/state/agentctl/target-locks"))
}

/// The root earlier editions lock in. New editions lock it second, after the account root.
fn legacy_host_target_lock_root() -> PathBuf {
    Path::new("/tmp").join(format!("herdr-agent-target-locks-{}", unsafe {
        libc::getuid()
    }))
}

/// The roots every agentctl process on the host locks in, in acquisition order.
fn host_target_lock_roots() -> AgentResult<[PathBuf; 2]> {
    Ok([host_target_lock_root()?, legacy_host_target_lock_root()])
}

/// Test-injectable target-lock roots (#1480): when `AGENTCTL_TARGET_LOCK_ROOT`
/// names an absolute directory, locks live there and in its second child directory, so
/// tests and differentials never touch the real account or `/tmp` roots. Unset
/// (or empty) keeps the production roots. A relative value is refused: senders
/// started in different directories would lock different files.
fn env_target_lock_roots() -> AgentResult<Option<[PathBuf; 2]>> {
    let Some(root) = std::env::var_os("AGENTCTL_TARGET_LOCK_ROOT") else {
        return Ok(None);
    };
    if root.is_empty() {
        return Ok(None);
    }
    let root = PathBuf::from(root);
    if !root.is_absolute() {
        return Err(AgentError::delivery(format!(
            "AGENTCTL_TARGET_LOCK_ROOT is not an absolute path: {}",
            root.display()
        )));
    }
    Ok(Some([root.clone(), root.join("legacy")]))
}

#[cfg(not(test))]
fn target_lock_roots() -> AgentResult<[PathBuf; 2]> {
    if let Some(roots) = env_target_lock_roots()? {
        return Ok(roots);
    }
    host_target_lock_roots()
}

/// Unit tests lock roots private to this test process. The fixture panes (`w1:p1`) are
/// real pane identities, so on the host roots any concurrent holder (another checkout's
/// validation, or a live agent on that pane) stalls them. Within one process the tests still
/// share one root, so concurrent senders keep exercising the real cross-queue flock.
#[cfg(test)]
fn target_lock_roots() -> AgentResult<[PathBuf; 2]> {
    if let Some(roots) = env_target_lock_roots()? {
        return Ok(roots);
    }
    let root = test_target_lock_root();
    Ok([root.join("account"), root.join("legacy")])
}

#[cfg(test)]
fn test_target_lock_root() -> PathBuf {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    extern "C" fn remove_root() {
        if let Some(root) = ROOT.get() {
            let _ = fs::remove_dir_all(root);
        }
    }
    ROOT.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "agentctl-test-target-locks-{}-{}-{nanos}",
            unsafe { libc::getuid() },
            std::process::id()
        ));
        unsafe { libc::atexit(remove_root) };
        root
    })
    .clone()
}

pub(crate) fn lock_resolved_target<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
) -> AgentResult<(TargetLock, AgentPaneInfo)> {
    lock_resolved_target_with_runtime(client, target, &SystemRuntime::default())
}

pub(crate) fn lock_resolved_target_with_runtime<A: AgentApi + ?Sized>(
    client: &A,
    target: &Target,
    runtime: &dyn AgentRuntime,
) -> AgentResult<(TargetLock, AgentPaneInfo)> {
    let initial = resolve_target_with_runtime(client, target, runtime)?;
    let lock = lock_target_with(&initial.pane_id, "host-wide target lock", |file, path| {
        lock_exclusive_with_runtime(file, path, TARGET_LOCK_WAIT, runtime)
    })?;
    let confirmed = resolve_target_with_runtime(client, target, runtime)?;
    if confirmed.pane_id != initial.pane_id {
        return Err(AgentError::delivery(format!(
            "target moved from pane {:?} to {:?} while waiting for its host-wide lock",
            initial.pane_id, confirmed.pane_id
        )));
    }
    Ok((lock, confirmed))
}

/// The text a drain types for a queued message: its stored text, except that a chat request prompt
/// that recorded its message's create time gets its opening decided now (see `prompt_time`), and
/// that a control or direction character still in it is shown, with the closing note
/// [`with_shown_note`] adds (#2804).
fn typed_text(document: &Map<String, Value>) -> AgentResult<String> {
    let text = message_text(document)?;
    let retimed = document
        .get("sent_at")
        .and_then(Value::as_str)
        .zip(document.get("opening").and_then(Value::as_str))
        .and_then(|(sent_at, opening)| {
            crate::prompt_time::retime(&text, sent_at, opening, crate::prompt_time::now_millis())
        })
        // A retimed opening is a few bytes longer than the stored one; the typed-prompt limit
        // leaves room for it under Herdr's argument limit, and should a text ever outgrow that
        // room the stored opening is typed instead of filing the prompt.
        .filter(|retimed| retimed.len() <= HERDR_ARGUMENT_BYTES);
    let typed = retimed.unwrap_or(text);
    let identifier = document.get("id").and_then(Value::as_str);
    Ok(with_shown_note(&typed, identifier).into_owned())
}

/// Largest argument one Herdr call takes: the system refuses a larger one.
const HERDR_ARGUMENT_BYTES: usize = 128 * 1024;

/// The line [`with_shown_note`] closes a text with when it showed `escaped` characters, naming
/// the queue message whose record keeps the exact text, when there is one.
fn shown_note(escaped: usize, message_id: Option<&str>) -> String {
    let what = if escaped == 1 {
        "1 control or direction character".to_owned()
    } else {
        format!("{escaped} control or direction characters")
    };
    match message_id {
        Some(identifier) => format!(
            "[agentctl: {what} shown as \\u{{..}} escapes; the exact text is kept with queue \
             message {identifier}]"
        ),
        None => format!("[agentctl: {what} shown as \\u{{..}} escapes]"),
    }
}

/// `text` under the queue's text rule (#2804 agentctl-queue-undeliverable-head-blocks, the queue
/// library's text module): control and direction characters shown as `\u{hex}`, line breaks typed
/// as line feeds, and, when any character was shown, one closing line saying so. Unchanged text
/// comes back borrowed; the result holds nothing the rule would change again.
pub(crate) fn with_shown_note<'a>(text: &'a str, message_id: Option<&str>) -> Cow<'a, str> {
    let shown = agent_queue::text::show_controls(text);
    if shown.escaped == 0 {
        return shown.text;
    }
    let mut text = shown.text.into_owned();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&shown_note(shown.escaped, message_id));
    Cow::Owned(text)
}

/// Why the stored `text` of queue message `message_id` can never be typed, if it can't: blank,
/// or, under `limit`, too large once [`with_shown_note`] has applied the text rule. A pure
/// function of the stored text, so a drain asks it once and files a prompt it refuses (#2804).
pub(crate) fn stored_undeliverable(
    text: &str,
    message_id: Option<&str>,
    limit: Option<usize>,
) -> Option<agent_queue::text::Undeliverable> {
    agent_queue::text::check(&with_shown_note(text, message_id), limit).err()
}

/// Why `text` cannot be queued for an interactive agent, if it can't: what the drain would refuse
/// once the text is stored (a chat request's send-time field resolved, the text rule applied),
/// sized with the longest message identifier so the check holds whatever identifier the queue
/// gives it (#2804). The sender's `send` then fails and nothing is written.
pub(crate) fn enqueue_refusal(text: &str, raw: bool, limit: Option<usize>) -> Option<String> {
    let resolved = (!raw)
        .then(|| crate::prompt_time::queue_deferred(text, crate::prompt_time::now_millis()))
        .flatten()
        .map(|queued| queued.text);
    let stored = resolved.as_deref().unwrap_or(text);
    let longest = "x".repeat(agent_queue::queue::MESSAGE_ID_MAX);
    stored_undeliverable(stored, Some(longest.as_str()), limit)
        .map(|reason| format!("{reason}; nothing was queued"))
}

/// Store `item`'s `text` under the queue's text rule (#2804): the shown text with its closing
/// note, and the exact original in `raw_text` whenever the rule changed anything, so every
/// drainer of the queue, whatever its version, types a text that holds no control character.
pub(crate) fn store_shown(item: &mut Value, identifier: &str) {
    let Some(text) = item.get("text").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    let shown = match with_shown_note(&text, Some(identifier)) {
        Cow::Owned(shown) => shown,
        Cow::Borrowed(_) => return,
    };
    item[agent_queue::text::RAW_TEXT] = json!(text);
    item["text"] = json!(shown);
}

/// File the untyped prompt at `path` (pending, or claimed in `inflight/`) in `failed/` with
/// `detail` as its delivery error and quarantine error, and `outcome` (`invalid_message`: nothing
/// of it was ever typed; `possibly_submitted`: earlier attempts may have been) (#2804). The
/// prompts behind it are not held. The filing records its reach verdict (#2874/#2875) so
/// its receipt and sender notice decide the resend from the record, never from a pane
/// someone is told to read: text that can never be typed is proven-not; an
/// out-of-attempts filing takes the verdict its earlier attempts' stamps prove,
/// unproven when they prove neither way.
fn file_undelivered(
    directories: &QueueDirectories,
    path: &Path,
    mut document: Map<String, Value>,
    detail: &str,
    outcome: &str,
) -> AgentResult<()> {
    // The verdict is weighed from the stamps as they stand, before the claim stamps
    // below are cleared; the confirmed-write stamps stay on the filing for a recheck.
    let typing_began = document.contains_key("typing_began")
        || document.contains_key("paste_started_at")
        || ["paste_written_at", "key_sent_at", "prompt_written_at"]
            .iter()
            .any(|stamp| document.contains_key(*stamp));
    let (verdict, evidence) = if agent_queue::text::is_undeliverable(detail) {
        (
            agent_queue::queue::ReachedTarget::ProvenNot,
            "nothing was typed into the target pane: the prompt text can never be typed".to_owned(),
        )
    } else if agent_queue::text::is_out_of_attempts(detail) {
        match agent_queue::queue::recovered_reach(&document).0 {
            agent_queue::queue::ReachedTarget::Proven => (
                agent_queue::queue::ReachedTarget::Proven,
                "an earlier attempt recorded Herdr confirming its input in the target \
                 pane; filed when its delivery attempts ran out"
                    .to_owned(),
            ),
            _ => (
                agent_queue::queue::ReachedTarget::Unproven,
                "its delivery attempts ran out and its stamps do not prove whether \
                 earlier attempts reached the target pane"
                    .to_owned(),
            ),
        }
    } else if outcome == "invalid_message" {
        (
            agent_queue::queue::ReachedTarget::ProvenNot,
            "nothing was typed into the target pane".to_owned(),
        )
    } else {
        agent_queue::queue::recovered_reach(&document)
    };
    for stamp in [
        "possibly_submitted",
        "inflight_at",
        "paste_tracking",
        "inflight_from",
        "paste_started_at",
        "delivery_claimed_at",
    ] {
        document.remove(stamp);
    }
    if outcome == "possibly_submitted" {
        document.insert("possibly_submitted".to_owned(), Value::Bool(true));
    }
    document.insert("delivery_error".to_owned(), json!(detail));
    document.insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
    verdict.record(&mut document, &evidence);
    if typing_began {
        document.insert("typing_began".to_owned(), Value::Bool(true));
    }
    atomic_json(path, &Value::Object(document))?;
    let filename = path
        .file_name()
        .ok_or_else(|| {
            AgentError::delivery(format!(
                "queued message has no filename: {}",
                path.display()
            ))
        })?
        .to_owned();
    let failed_path = agent_queue::queue::transition_into_failed(directories, path)?;
    failed_metadata(&failed_path, outcome, detail)?;
    agent_queue::queue::remove_claim_lock(directories, &filename);
    Ok(())
}

/// Whether a queued prompt came from the owner (#698 chat-requests-unbatched): a chat-bridge
/// request (queue ID `chat-<key>`; the bridge's own reminders and reply feedback are not the
/// owner's), or console input, whose sender header names `human@HOST`. The owner's prompts are
/// typed first and each on its own, never in a batch, so the owner sees their own message in the
/// pane and the bridge's delivered mark belongs to it.
/// Whether a queued prompt's document marks it raw (#1136 raw-message-bridge): bare text to
/// type verbatim, never combined, never reordered behind later owner prompts.
pub(crate) fn raw_prompt(document: &Map<String, Value>) -> bool {
    document.get("raw").and_then(Value::as_bool) == Some(true)
}

/// Append one body-free pacing row under the watcher state directory.
/// Best effort by design: pacing bookkeeping must never hold a prompt
/// the drain already judged, so a directory that cannot be made or
/// written loses the row and nothing else.
pub(crate) fn append_pacing_row(directory: &Path, file: &str, row: &Value) {
    use std::io::Write as _;
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .is_err()
    {
        return;
    }
    if let Ok(mut handle) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(directory.join(file))
    {
        let _ = writeln!(handle, "{row}");
    }
}

/// Who a pacing row names as the sender: the stamped sender, else the
/// sender header (`human@...` for owner console input), else `owner`
/// for a bridge request that carries neither. The digest can only
/// message a registered agent, so it routes the last two to the
/// recipient instead of dropping them.
pub(crate) fn pacing_sender(document: &Map<String, Value>) -> String {
    document
        .get("sender_agent")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            message_text(document)
                .ok()
                .and_then(|text| header_sender(&text))
        })
        .unwrap_or_else(|| "owner".to_owned())
}

/// Record one exhausted owner budget for the watcher's digest. The
/// drain and the digest test share this writer, so the row shape
/// cannot drift between them.
pub(crate) fn record_pacing_budget(
    directory: &Path,
    sender: &str,
    recipient: &str,
    spent: u32,
    budget: u32,
    now: f64,
) {
    append_pacing_row(
        directory,
        "pacing-reminders.jsonl",
        &json!({
            "sender": sender,
            "recipient": recipient,
            "spent": spent,
            "budget": budget,
            "at": now,
        }),
    );
}

/// Whether pacing lets one prompt go now (#3131), shared by the drain
/// filter and the watcher's retry choice so the retry cannot spend
/// itself on a prompt the filter would hold. `record` writes the
/// telemetry and any budget reminder; the retry choice judges without
/// recording, because the drain it starts records for itself.
/// `judged_owner` counts owner prompts this drain already let through,
/// so a burst judged against one snapshot still spends as it goes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pacing_due(
    identifier: &str,
    document: &Map<String, Value>,
    processed: &[Map<String, Value>],
    now: f64,
    options: &DrainOptions,
    record: bool,
    judged_owner: u32,
) -> bool {
    // Recording needs a registered recipient as well as a state
    // directory. Spacing still applies without one, because
    // bookkeeping must never hold a prompt, but no row is written.
    let recording = record
        .then(|| {
            let recipient = options.pacing_recipient.as_deref()?;
            agent_queue::registry::is_agent_name(recipient)
                .then_some((options.pacing_state_dir.as_deref()?, recipient))
        })
        .flatten();
    if document.contains_key("stranded_at")
        || document.contains_key(agent_queue::queue::DELIVERY_ORDER)
    {
        // Delivery recovery, not a new interruption, and agentctl's own
        // ordering work: both pass and spend no budget. Spacing a notice
        // behind its orientation would hold the whole queue for the
        // spacing, since the barrier holds everything else meanwhile.
        return true;
    }
    if document.get(crate::failed_digest::DIGEST_FLAG) == Some(&Value::Bool(true))
        && identifier.starts_with(crate::failed_digest::DIGEST_ID_PREFIX)
        && !document.contains_key("raw_slash")
    {
        // The failed-message digest is best effort at most once: its
        // entries are recorded shown when it queues, so holding it
        // for spacing would destroy the only notice they get.
        return true;
    }
    let owner_slash = valid_raw_slash(document)
        .ok()
        .flatten()
        .filter(|provenance| provenance.proof == "owner-console");
    if owner_prompt(identifier, document) || owner_slash.is_some() {
        // Owner provenance never waits, a valid owner-console slash
        // command included. The budget counts owner deliveries in
        // the last hour alone, and exhaustion only reminds.
        if let Some((directory, recipient)) = recording {
            let sender = owner_slash
                .as_ref()
                .map(|provenance| provenance.sender.clone())
                .unwrap_or_else(|| pacing_sender(document));
            crate::pacing::append_telemetry(
                directory,
                &json!({"message_id":identifier,"queued_at":document.get("queued_at"),"sender":sender,"recipient":recipient,"tier":"owner","due":true,"delayed":false,"at":now}),
                now,
            );
            let spent = processed
                .iter()
                .filter(|done| {
                    done.get("confirmed_at")
                        .and_then(Value::as_f64)
                        .is_some_and(|t| (0.0..3600.0).contains(&(now - t)))
                        && pacing_owner(
                            done.get("id").and_then(Value::as_str).unwrap_or_default(),
                            done,
                        )
                })
                .count() as u32
                + judged_owner;
            if spent + 1 > options.pacing_budget {
                record_pacing_budget(
                    directory,
                    &sender,
                    recipient,
                    spent + 1,
                    options.pacing_budget,
                    now,
                );
            }
        }
        return true;
    }
    let tier = match document.get("pacing_tier").and_then(Value::as_str) {
        Some("status") if options.pacing_policy.tier0 => agent_queue::pacing::Tier::Status,
        Some("blocker")
            if document
                .get("pacing_reason")
                .and_then(Value::as_str)
                .is_some_and(|r| !r.trim().is_empty()) =>
        {
            agent_queue::pacing::Tier::Blocker
        }
        _ => agent_queue::pacing::Tier::Update,
    };
    let last = processed
        .iter()
        .filter_map(|d| d.get("confirmed_at").and_then(Value::as_f64))
        .max_by(f64::total_cmp);
    let sender = document.get("sender_agent").and_then(Value::as_str);
    let last_sender = processed
        .iter()
        .filter(|d| sender.is_some() && d.get("sender_agent").and_then(Value::as_str) == sender)
        .filter_map(|d| d.get("confirmed_at").and_then(Value::as_f64))
        .max_by(f64::total_cmp);
    let since = document
        .get("pacing_owed_since")
        .and_then(Value::as_f64)
        .or_else(|| document.get("queued_at").and_then(Value::as_f64))
        .unwrap_or(now);
    let gate = (tier == agent_queue::pacing::Tier::Status)
        .then(|| {
            options
                .pacing_policy
                .tier0_gate(options.pacing_recipient_idle, last, since, now)
        })
        .flatten();
    // Deadlines order eligible work; they never waive spacing
    // (owner 250-252), so an overdue backlog can't flood the pane.
    // Tier0's cap waives only its quiet bound: the digest still
    // waits out ordinary recipient spacing and the idle gate.
    let due = if tier == agent_queue::pacing::Tier::Status {
        gate.is_some()
            && last.is_none_or(|at| now - at >= agent_queue::pacing::Tier::Update.spacing_seconds())
    } else {
        tier.due(last, last_sender, now)
    };
    if let Some((directory, recipient)) = recording {
        crate::pacing::append_telemetry(
            directory,
            &json!({"message_id":identifier,"queued_at":document.get("queued_at"),"sender":sender,"recipient":recipient,"tier":format!("{tier:?}").to_lowercase(),"due":due,"delayed":!due,"gate":gate,"oldest_age_seconds":(tier == agent_queue::pacing::Tier::Status).then_some(now - since),"entry_count":document.get("pacing_entry_count"),"at":now}),
            now,
        );
    }
    due
}

/// Eligible work below absolute tier3 by deadline (#3131): owner
/// and stranded recovery keep their places, then deadline, higher
/// tier, and queue order. Aged tier0 or tier1 therefore beats a
/// fresh blocker, and an outage backlog can't starve low tiers.
pub(crate) fn pacing_order(
    paths: Vec<PathBuf>,
    policy: agent_queue::pacing::Policy,
) -> Vec<PathBuf> {
    let mut keyed: Vec<(usize, PathBuf)> = paths.into_iter().enumerate().collect();
    let key = |path: &Path| {
        let Ok(document) = load_message(path) else {
            return (1, f64::INFINITY, 0u8);
        };
        let id = message_id_from_path(path).unwrap_or_default();
        if pacing_owner(&id, &document) || document.contains_key("stranded_at") {
            return (0, 0.0, 0);
        }
        let tier = match document.get("pacing_tier").and_then(Value::as_str) {
            Some("status") if policy.tier0 => agent_queue::pacing::Tier::Status,
            Some("blocker")
                if document
                    .get("pacing_reason")
                    .and_then(Value::as_str)
                    .is_some_and(|r| !r.trim().is_empty()) =>
            {
                agent_queue::pacing::Tier::Blocker
            }
            _ => agent_queue::pacing::Tier::Update,
        };
        let since = document
            .get("pacing_owed_since")
            .and_then(Value::as_f64)
            .or_else(|| document.get("queued_at").and_then(Value::as_f64))
            .unwrap_or(f64::INFINITY);
        (1, policy.deadline(tier, since), u8::MAX - tier.rank())
    };
    keyed.sort_by(|(ai, a), (bi, b)| {
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0)
            .then(ka.1.total_cmp(&kb.1))
            .then(ka.2.cmp(&kb.2))
            .then(ai.cmp(bi))
    });
    keyed.into_iter().map(|(_, path)| path).collect()
}

/// The prompt the watcher's retry should spend itself on (#3131): the
/// first one pacing allows in drain order, owner's first, rather than
/// the oldest pending. `None` when pacing holds everything, so the
/// retry ends the pass instead of emptying a drain.
pub(crate) fn pacing_retry_candidate(
    root: &Path,
    exclude: Option<&str>,
    options: &DrainOptions,
) -> (Option<String>, Vec<String>) {
    let directories = QueueDirectories::new(root);
    let processed: Vec<Map<String, Value>> = std::fs::read_dir(&directories.processed)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| load_message(&e.path()).ok())
        .collect();
    let now = unix_seconds();
    let mut candidate = None;
    let mut held = Vec::new();
    let Ok(paths) = pending_in_queue_order(&directories) else {
        return (None, held);
    };
    for path in delivery_ordered(pacing_order(drain_order(paths), options.pacing_policy)) {
        let Ok(id) = message_id_from_path(&path) else {
            continue;
        };
        if exclude == Some(id.as_str()) {
            continue;
        }
        let Ok(document) = load_message(&path) else {
            continue;
        };
        // The retry respects the gate, so it can't spend itself on a
        // prompt the drain it starts would hold. A malformed head still
        // counts, because that drain files it where an operator can
        // see it, and the filing then keeps holding the queue.
        if matches!(
            delivery_order_gate(&directories, &id, &document),
            OrderGate::Held(_)
        ) || agent_queue::queue::pending_duplicate_hold(&directories, &path).is_some()
        {
            continue;
        }
        if pacing_due(&id, &document, &processed, now, options, false, 0) {
            candidate.get_or_insert(id);
        } else {
            held.push(id);
        }
    }
    (candidate, held)
}

/// Name pacing in `result` when nothing else blocks it and a held
/// prompt still waits (#3131). The drain and the watcher pass share
/// this, because a retry that delivers the owner's prompt judged
/// nothing about the update beside it.
pub(crate) fn restore_pacing_block(result: &mut QueueResult, held: &[String]) {
    if result.blocked.is_none() {
        if let Some(first) = held.iter().find(|id| result.pending.contains(id)) {
            result.blocked = Some(format!(
                "pacing held {} prompt(s) for recipient spacing; \
                 they stay pending for a later drain",
                held.len()
            ));
            result.blocked_id = Some(first.clone());
            if result.unknown.is_empty() {
                result.outcome = QueueOutcome::Pending;
            }
        }
    }
}

pub(crate) fn owner_prompt(identifier: &str, document: &Map<String, Value>) -> bool {
    // #2838: a caller-chosen chat-shaped id never buys a raw slash
    // command the owner's place (or raw owner-prompt handling at all).
    if document.contains_key("raw_slash") {
        return false;
    }
    // A definition request carries a chat request id without holding
    // the owner's place in the queue (#3454). The stamp only ever
    // removes standing here, so a forged one buys nothing.
    if document.get("send_kind").and_then(Value::as_str) == Some("system-request") {
        return false;
    }
    let request = |id: &str| crate::chat_runtime::request_key_of_message(id).is_some();
    request(identifier)
        || document
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(request)
        || message_text(document).is_ok_and(|text| {
            crate::sender_header::parse(text.lines().next().unwrap_or_default())
                .is_some_and(|header| header.sender.starts_with("human@"))
        })
        // The enqueue's stamp, for a brief whose hand-written header no
        // longer stands on the first line. Whoever could stamp human@
        // could already write it into the brief, so this grants no new
        // standing; it only keeps the standing the brief had.
        || document
            .get("sender_agent")
            .and_then(Value::as_str)
            .is_some_and(|sender| sender.starts_with("human@"))
}

/// What a drain may do with one pending prompt under the queue's delivery
/// orders: type it, hold it with the reason named, or file it because its
/// own order is malformed and its turn has come.
enum OrderGate {
    Eligible,
    Held(GateHold),
    Malformed(String),
}

/// Which queue a receipt reads, since the escape a gate reason may
/// promise depends on it. A pane queue has the cancel and the
/// same-id recheck; beside a rename or revive journal the cancel
/// still works while a resend loads first and refuses; a wrapper
/// queue has no recheck at all; and nothing settles an archived
/// queue, so it gets no live escape.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ReceiptContext {
    Pane,
    Journal,
    Headless,
    Archived,
}

/// What a held prompt needs before it can go: time, an operator, or
/// a filing, since its own order is the malformed one. The managed
/// receipt picks its journal sentence from this rather than
/// re-reading a queue that may have moved.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum GateKind {
    Waits,
    NeedsOperator,
    Malformed,
}

/// The escape, if any, a gate reason carries beside its core.
#[derive(Clone, Copy, PartialEq)]
enum HoldEscape {
    None,
    FailedBarrier,
    /// A malformed head this prompt stands behind. The reason names
    /// it and needs no suffix, but the work behind it still needs an
    /// operator: the head files invalid and keeps holding.
    MalformedHead,
}

/// One gate hold: the reason's core, which every context shares,
/// and the escape each context words for itself.
struct GateHold {
    core: String,
    escape: HoldEscape,
}

impl GateHold {
    fn kind(&self) -> GateKind {
        match self.escape {
            HoldEscape::None => GateKind::Waits,
            HoldEscape::FailedBarrier | HoldEscape::MalformedHead => GateKind::NeedsOperator,
        }
    }

    fn render(&self, context: ReceiptContext) -> String {
        match self.escape {
            HoldEscape::None | HoldEscape::MalformedHead => self.core.clone(),
            HoldEscape::FailedBarrier => format!(
                "{}{}",
                self.core,
                match context {
                    ReceiptContext::Pane =>
                        ", which is filed failed and keeps holding the queue until an \
                         operator answers it; the Rust cancel verb always releases \
                         it, and a same-id resend rechecks arrival",
                    ReceiptContext::Journal =>
                        ", which is filed failed and keeps holding the queue until an \
                         operator answers it; the Rust cancel verb always releases \
                         it and works beside the journal, though an operation \
                         that's actually running may defer it, and a same-id resend \
                         rechecks arrival only once the journal completes",
                    ReceiptContext::Headless =>
                        ", which is filed failed and keeps holding the queue until an \
                         operator answers it; the Rust cancel verb always releases \
                         it, and there's no headless same-id recheck",
                    ReceiptContext::Archived =>
                        ", which is filed failed and held the queue when the \
                         recipient was archived",
                }
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum StandingPhase {
    Pending,
    Inflight,
    /// A barrier filed failed, which keeps holding its queue.
    Failed,
}

/// One item still standing in a queue: pending in either lane, inflight
/// under a claim a concurrent drain may be typing right now, or a barrier
/// filed failed. Failed items that aren't barriers never stand here, so a
/// failed slash dependency still releases its teaching.
struct StandingItem {
    id: String,
    path: PathBuf,
    document: Map<String, Value>,
    phase: StandingPhase,
}

/// The queue-order key of one item, as the queue crate sorts a lane: items
/// without a numeric `queued_at` first, then the time, the file name, and
/// `inbox/` before `inbox.v2/`. Selection needs it because drain and
/// pacing order have already moved the owner's prompts, and barriers tie
/// in queue order rather than in whatever order those passes left.
pub(crate) fn queue_order_key(
    path: &Path,
    document: Option<&Map<String, Value>>,
) -> (bool, f64, std::ffi::OsString, u8) {
    let queued_at = document
        .and_then(|document| document.get("queued_at"))
        .and_then(Value::as_f64)
        .map(|seconds| if seconds == 0.0 { 0.0 } else { seconds });
    (
        queued_at.is_some(),
        queued_at.unwrap_or(0.0),
        path.file_name().unwrap_or_default().to_owned(),
        u8::from(
            path.parent()
                .and_then(Path::file_name)
                .is_some_and(|lane| lane == agent_queue::queue::INBOX_V2),
        ),
    )
}

pub(crate) fn queue_order_cmp(
    left: &(bool, f64, std::ffi::OsString, u8),
    right: &(bool, f64, std::ffi::OsString, u8),
) -> std::cmp::Ordering {
    left.0
        .cmp(&right.0)
        .then_with(|| left.1.total_cmp(&right.1))
        .then_with(|| left.2.cmp(&right.2))
        .then_with(|| left.3.cmp(&right.3))
}

fn barrier_rank(document: &Map<String, Value>, identifier: &str) -> Option<(u8, u32)> {
    agent_queue::queue::delivery_barrier_rank(document, identifier)
}

/// Every readable item pending or inflight in `directories`, pending ones
/// in queue order. The file name is the identifier, because that's what a
/// dependency names and what a claim moves; an unreadable item is left
/// out, since the drain quarantines it at its own turn and no order can be
/// read from it meanwhile.
fn standing_items(directories: &QueueDirectories) -> Vec<StandingItem> {
    let readable = |path: PathBuf, phase: StandingPhase| {
        let id = message_id_from_path(&path).ok()?;
        let document = load_message(&path).ok()?;
        Some(StandingItem {
            id,
            path,
            document,
            phase,
        })
    };
    let mut standing: Vec<StandingItem> = pending_in_queue_order(directories)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|path| readable(path, StandingPhase::Pending))
        .collect();
    let mut inflight: Vec<StandingItem> = agent_queue::queue::json_paths(&directories.inflight)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|path| readable(path, StandingPhase::Inflight))
        .collect();
    inflight.sort_by(|left, right| {
        queue_order_cmp(
            &queue_order_key(&left.path, Some(&left.document)),
            &queue_order_key(&right.path, Some(&right.document)),
        )
    });
    standing.extend(inflight);
    standing
}

/// The barriers of `standing` in the given phases, in the order they may
/// type. Pending and failed barriers rank together, so a pending
/// sequence 0 still types in front of a failed sequence 1.
fn barriers_in_order<'a>(
    standing: &'a [StandingItem],
    phases: &[StandingPhase],
) -> Vec<&'a StandingItem> {
    let mut barriers: Vec<&StandingItem> = standing
        .iter()
        .filter(|item| {
            phases.contains(&item.phase) && barrier_rank(&item.document, &item.id).is_some()
        })
        .collect();
    barriers.sort_by(|left, right| {
        barrier_rank(&left.document, &left.id)
            .cmp(&barrier_rank(&right.document, &right.id))
            .then_with(|| {
                queue_order_cmp(
                    &queue_order_key(&left.path, Some(&left.document)),
                    &queue_order_key(&right.path, Some(&right.document)),
                )
            })
    });
    barriers
}

/// What holds a prompt, in words [`classify_pending`] and
/// [`classify_blocked`] both call other. That wording is deliberate: a
/// gate isn't a busy pane or a held lock, and saying so in those words
/// would make an urgent send press Escape on a pane that isn't busy.
fn order_hold(identifier: &str, what: &str) -> String {
    format!("held by delivery order: {identifier} waits for {what}")
}

fn barrier_what(item: &StandingItem) -> (String, HoldEscape) {
    let (what, malformed) = match agent_queue::queue::delivery_order_for(&item.document, &item.id) {
        Some(Ok(agent_queue::queue::DeliveryOrder::Barrier { sequence })) => (
            format!("barrier prompt {} (sequence {sequence})", item.id),
            false,
        ),
        _ => (
            format!("prompt {}, whose delivery_order is malformed", item.id),
            true,
        ),
    };
    let escape = if item.phase == StandingPhase::Failed {
        HoldEscape::FailedBarrier
    } else if malformed {
        HoldEscape::MalformedHead
    } else {
        HoldEscape::None
    };
    (what, escape)
}

fn barrier_hold(identifier: &str, head: &StandingItem) -> OrderGate {
    let (what, escape) = barrier_what(head);
    OrderGate::Held(GateHold {
        core: order_hold(identifier, &what),
        escape,
    })
}

/// Whether the pending prompt `identifier`, whose document is `document`,
/// may type now, judged against the queue as it stands at this moment.
///
/// This is the decisive check, and the drain runs it at claim time as well
/// as at selection, because the delivery lock drops during readiness waits
/// and a barrier can arrive, or settle, while a prompt waits. Inflight
/// counts throughout: recovery settles dead claims only at the start of a
/// drain, so a barrier or dependency in flight is a concurrent drain typing
/// it right now, and nothing pending may pass it. A barrier filed failed
/// counts too, however it got there — the attempt bound, a proven
/// non-arrival, crash recovery, a malformed order — because the filing
/// says the teaching didn't land, and typing the backlog anyway is the
/// failure the order exists to prevent. It keeps holding until an operator
/// requeues or cancels it, or transcript proof reclassifies it delivered.
/// A dependency that's processed, failed, cancelled, expired, superseded
/// or simply missing still releases its dependent, because teaching a
/// fresh lane beats wedging it on a crash mid-pair or a processed item a
/// carry didn't bring; only barriers join from `failed/`, never the rest.
fn delivery_order_gate(
    directories: &QueueDirectories,
    identifier: &str,
    document: &Map<String, Value>,
) -> OrderGate {
    let mut standing = standing_items(directories);
    // The caller's copy is the one it would claim, so it stands in for the
    // file even when an edit landed between the two reads.
    match standing
        .iter_mut()
        .find(|item| item.id == identifier && item.phase == StandingPhase::Pending)
    {
        Some(item) => item.document = document.clone(),
        None => standing.push(StandingItem {
            id: identifier.to_owned(),
            path: directories.inbox.join(format!("{identifier}.json")),
            document: document.clone(),
            phase: StandingPhase::Pending,
        }),
    }
    let failed = agent_queue::queue::holding_failed_barriers(directories);
    // A pending copy beside its own holding filing ranks as the
    // filing, never beside it. Older recovery and requeue paths left
    // exactly that shape, and letting the pending head through typed
    // a teaching its filing said may already have landed; the claim
    // holds that item by name, and the gate holds everything behind
    // the filing here.
    standing.retain(|item| {
        item.phase != StandingPhase::Pending || !failed.iter().any(|barrier| barrier.id == item.id)
    });
    standing.extend(failed.into_iter().map(|barrier| StandingItem {
        id: barrier.id,
        path: barrier.path,
        document: barrier.document,
        phase: StandingPhase::Failed,
    }));
    if let Some(head) = barriers_in_order(&standing, &[StandingPhase::Inflight]).first() {
        return barrier_hold(identifier, head);
    }
    if let Some(head) =
        barriers_in_order(&standing, &[StandingPhase::Pending, StandingPhase::Failed])
            .first()
            .copied()
    {
        // Only a pending head may type; a failed head holds its own
        // pending copy with everything else.
        if head.id != identifier || head.phase != StandingPhase::Pending {
            return barrier_hold(identifier, head);
        }
        return match agent_queue::queue::delivery_order_for(document, identifier) {
            Some(Err(why)) => OrderGate::Malformed(why),
            _ => OrderGate::Eligible,
        };
    }
    if let Some(Ok(agent_queue::queue::DeliveryOrder::After { id })) =
        agent_queue::queue::delivery_order_for(document, identifier)
    {
        if standing
            .iter()
            .any(|item| item.id == id && item.phase != StandingPhase::Failed)
        {
            return OrderGate::Held(GateHold {
                core: order_hold(identifier, &format!("prompt {id}")),
                escape: HoldEscape::None,
            });
        }
    }
    OrderGate::Eligible
}

/// The gate detail for a pending prompt in a pane queue, when one holds
/// it. A malformed head answers with its own invalidity, since the next
/// drain files it rather than typing it and a receipt must not promise
/// otherwise. The wrapper's claim check only asks whether a hold
/// stands, so it takes this form too and never surfaces the words.
pub(crate) fn delivery_order_hold(
    root: &Path,
    identifier: &str,
    document: &Map<String, Value>,
) -> Option<String> {
    delivery_order_hold_for(root, identifier, document, ReceiptContext::Pane)
        .map(|(detail, _)| detail)
}

/// [`delivery_order_hold`] in `context`'s words, with what the prompt
/// needs beside it. Only the escape changes by context: who files a
/// malformed head, and whether a cancel or a same-id recheck can run
/// at all.
fn delivery_order_hold_for(
    root: &Path,
    identifier: &str,
    document: &Map<String, Value>,
    context: ReceiptContext,
) -> Option<(String, GateKind)> {
    match delivery_order_gate(&QueueDirectories::new(root), identifier, document) {
        OrderGate::Eligible => None,
        OrderGate::Held(hold) => Some((hold.render(context), hold.kind())),
        OrderGate::Malformed(why) => Some((
            match context {
                ReceiptContext::Pane | ReceiptContext::Journal => format!(
                    "held by delivery order: {identifier} carries a malformed \
                     delivery_order ({why}), so the next drain files it invalid, and \
                     it keeps holding the queue until an operator cancels it with \
                     the Rust edition's cancel verb"
                ),
                ReceiptContext::Headless => format!(
                    "held by delivery order: {identifier} carries a malformed \
                     delivery_order ({why}), so the wrapper's next scan files it \
                     invalid, and it keeps holding the queue until an operator \
                     cancels it with the Rust edition's cancel verb"
                ),
                ReceiptContext::Archived => format!(
                    "held by delivery order: {identifier} carries a malformed \
                     delivery_order ({why}), and no live drain will file it invalid \
                     or type what it holds"
                ),
            },
            GateKind::Malformed,
        )),
    }
}

/// `paths` in an order a drain may take them in: barriers first by
/// sequence and queue order, then the rest as given, except that an
/// `after` item never stands ahead of a dependency present beside it.
///
/// Ordering at selection only saves waits. It can't be the rule itself,
/// because a barrier should release the queue behind it within the same
/// drain and one can arrive while an item waits, so
/// [`delivery_order_gate`] decides again at claim time. A dependency cycle
/// a hand edit wrote keeps its given order here; the gate then holds every
/// member, which is at least visible in each receipt.
fn delivery_ordered(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    struct Selected {
        path: PathBuf,
        id: String,
        document: Option<Map<String, Value>>,
    }
    let selected: Vec<Selected> = paths
        .into_iter()
        .map(|path| Selected {
            id: message_id_from_path(&path).unwrap_or_default(),
            document: load_message(&path).ok(),
            path,
        })
        .collect();
    let (mut barriers, rest): (Vec<Selected>, Vec<Selected>) =
        selected.into_iter().partition(|item| {
            item.document
                .as_ref()
                .is_some_and(|document| barrier_rank(document, &item.id).is_some())
        });
    barriers.sort_by(|left, right| {
        left.document
            .as_ref()
            .and_then(|document| barrier_rank(document, &left.id))
            .cmp(
                &right
                    .document
                    .as_ref()
                    .and_then(|document| barrier_rank(document, &right.id)),
            )
            .then_with(|| {
                queue_order_cmp(
                    &queue_order_key(&left.path, left.document.as_ref()),
                    &queue_order_key(&right.path, right.document.as_ref()),
                )
            })
    });
    // A stable walk that visits a present dependency before its dependent.
    let mut ordered: Vec<PathBuf> = barriers.into_iter().map(|item| item.path).collect();
    let mut done = vec![false; rest.len()];
    let mut visiting = vec![false; rest.len()];
    fn visit(
        at: usize,
        rest: &[Selected],
        done: &mut [bool],
        visiting: &mut [bool],
        ordered: &mut Vec<PathBuf>,
    ) {
        if done[at] || visiting[at] {
            return;
        }
        visiting[at] = true;
        if let Some(Ok(agent_queue::queue::DeliveryOrder::After { id })) = rest[at]
            .document
            .as_ref()
            .and_then(|document| agent_queue::queue::delivery_order_for(document, &rest[at].id))
        {
            if let Some(dependency) = rest.iter().position(|item| item.id == id) {
                visit(dependency, rest, done, visiting, ordered);
            }
        }
        visiting[at] = false;
        done[at] = true;
        ordered.push(rest[at].path.clone());
    }
    for at in 0..rest.len() {
        visit(at, &rest, &mut done, &mut visiting, &mut ordered);
    }
    ordered
}

/// What a priority drain of `identifier` must take, in order: the pending
/// barriers by sequence, then the target's pending dependency chain,
/// oldest dependency first, then the target. A failed barrier isn't in
/// the closure — nothing here can type it — so the gate simply holds
/// everything the closure brought. An urgent send therefore types the teaching first and
/// still skips the carried backlog, rather than refusing outright or
/// jumping ahead of a conversation that hasn't been taught.
fn priority_closure(directories: &QueueDirectories, identifier: &str) -> AgentResult<Vec<PathBuf>> {
    let standing: Vec<StandingItem> = standing_items(directories)
        .into_iter()
        .filter(|item| item.phase == StandingPhase::Pending)
        .collect();
    // An unreadable target still belongs to its drain, which quarantines
    // it as before; the readable standing items can't name it.
    let unreadable_target = pending_in_queue_order(directories)?
        .into_iter()
        .find(|path| {
            message_id_from_path(path).is_ok_and(|id| id == identifier)
                && !standing.iter().any(|item| item.path == *path)
        });
    let mut closure: Vec<PathBuf> = barriers_in_order(&standing, &[StandingPhase::Pending])
        .into_iter()
        .map(|item| item.path.clone())
        .collect();
    if let Some(target) = standing.iter().find(|item| item.id == identifier) {
        // The whole chain, not one level: current writers only make one,
        // but a hand-written chain should type in order rather than stay
        // held. A cycle stops the walk, and the gate holds its members.
        let mut chain: Vec<PathBuf> = Vec::new();
        let mut seen = std::collections::HashSet::from([identifier.to_owned()]);
        let mut current = target;
        while let Some(Ok(agent_queue::queue::DeliveryOrder::After { id })) =
            agent_queue::queue::delivery_order_for(&current.document, &current.id)
        {
            if !seen.insert(id.clone()) {
                break;
            }
            let Some(dependency) = standing.iter().find(|item| item.id == id) else {
                break;
            };
            chain.push(dependency.path.clone());
            current = dependency;
        }
        for path in chain.into_iter().rev() {
            if !closure.contains(&path) {
                closure.push(path);
            }
        }
        if !closure.contains(&target.path) {
            closure.push(target.path.clone());
        }
    } else if let Some(target) = unreadable_target {
        closure.push(target);
    }
    Ok(closure)
}

/// `paths` with the owner's prompts first; each group keeps its queue order (#698
/// chat-requests-unbatched). A prompt that cannot be read stays with the backlog, where the
/// drain quarantines it as before. An owner slash command (a chat `/goal`) keeps its place too:
/// it waits for an idle pane, and at the head it would hold back older backlog that a working
/// pane can take. A raw prompt is the exception (#1136 raw-message-bridge): marked `raw`, it
/// stays among the owner prompts in queue order even when it opens with `/`, because its
/// place among the owner's requests is the order the owner sent them in.
/// Drain order (#3131): an input-stalled stranded prompt first,
/// because nothing behind it can move, then the owner's prompts,
/// then the backlog. The drain and the retry choice share it, so
/// the retry can't spend itself behind a stalled paste.
fn drain_order(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let (stalled, others): (Vec<PathBuf>, Vec<PathBuf>) =
        owner_first(paths).into_iter().partition(|path| {
            load_message(path).is_ok_and(|document| {
                document.contains_key("stranded_at")
                    && document
                        .get("delivery_error")
                        .and_then(Value::as_str)
                        .is_some_and(crate::submission::is_input_stalled)
            })
        });
    stalled.into_iter().chain(others).collect()
}

/// Owner standing for pacing: bridge or console provenance, or a
/// valid owner-console slash command. One judgment for the prompt,
/// its processed receipts, and the burst count, so slash commands
/// accumulate toward the budget they spend.
pub(crate) fn pacing_owner(identifier: &str, document: &Map<String, Value>) -> bool {
    owner_prompt(identifier, document)
        || valid_raw_slash(document)
            .ok()
            .flatten()
            .is_some_and(|provenance| provenance.proof == "owner-console")
}

fn owner_first(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let (owner, backlog): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|path| {
        message_id_from_path(path).is_ok_and(|identifier| {
            load_message(path).is_ok_and(|document| {
                owner_prompt(&identifier, &document)
                    && (raw_prompt(&document)
                        || message_text(&document)
                            .is_ok_and(|text| !text.trim_start().starts_with('/')))
            })
        })
    });
    owner.into_iter().chain(backlog).collect()
}

fn message_text(document: &Map<String, Value>) -> AgentResult<String> {
    document
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| AgentError::delivery("queued message has no string text field"))
}

// The queue format, its file primitives and the queue reads and moves every drainer shares live in
// the agent-queue crate; these keep this module's error type and runtime for its callers.

impl From<agent_queue::Error> for AgentError {
    fn from(error: agent_queue::Error) -> Self {
        Self::Delivery(error.to_string())
    }
}

/// Waits for a queue lock through an agent runtime's clock and cancellation.
struct RuntimeWaiter<'a>(&'a dyn AgentRuntime);

impl Waiter for RuntimeWaiter<'_> {
    fn cancelled(&self) -> bool {
        self.0.cancelled()
    }

    fn sleep(&self, duration: Duration) {
        self.0.sleep(duration);
    }
}

pub(crate) fn prepare(root: &Path) -> AgentResult<QueueDirectories> {
    Ok(agent_queue::queue::prepare(root)?)
}

fn queue_directory_identity(root: &Path) -> AgentResult<QueueDirectoryIdentity> {
    Ok(agent_queue::queue::directory_identity(root)?)
}

fn verify_queue_lock(
    root: &Path,
    directory_identity: QueueDirectoryIdentity,
    path: &Path,
    lock: &File,
    purpose: &str,
) -> AgentResult<()> {
    Ok(agent_queue::queue::verify_queue_lock(
        root,
        directory_identity,
        path,
        lock,
        purpose,
    )?)
}

fn validate_existing_queue(root: &Path) -> AgentResult<()> {
    Ok(agent_queue::queue::validate_existing_queue(root)?)
}

pub(crate) fn create_private_directory(
    path: &Path,
    purpose: &str,
    recursive: bool,
    tighten: bool,
) -> AgentResult<()> {
    Ok(agent_queue::fsio::create_private_directory(
        path, purpose, recursive, tighten,
    )?)
}

pub(crate) fn validate_private_directory(
    path: &Path,
    purpose: &str,
    tighten: bool,
) -> AgentResult<()> {
    Ok(agent_queue::fsio::validate_private_directory(
        path, purpose, tighten,
    )?)
}

pub(crate) fn open_private_lock(path: &Path, purpose: &str) -> AgentResult<File> {
    Ok(agent_queue::fsio::open_private_lock(path, purpose)?)
}

pub(crate) fn lock_exclusive_with_runtime(
    lock: &File,
    path: &Path,
    purpose: &str,
    runtime: &dyn AgentRuntime,
) -> AgentResult<()> {
    Ok(agent_queue::fsio::lock_exclusive(
        lock,
        path,
        purpose,
        &RuntimeWaiter(runtime),
    )?)
}

/// Every lock in `locks` in one acquisition at `rank`, through the queue
/// library's `lock_exclusive_ranked_all`, calling `waiting` before each
/// pause: only a caller that finds a lock or a higher gate taken ever pauses.
pub(crate) fn lock_exclusive_ranked_with_runtime(
    locks: &[RankedLock<'_>],
    purpose: &str,
    runtime: &dyn AgentRuntime,
    rank: LockRank,
    waiting: &dyn Fn(),
) -> AgentResult<()> {
    struct Noting<'a> {
        runtime: &'a dyn AgentRuntime,
        waiting: &'a dyn Fn(),
    }
    impl Waiter for Noting<'_> {
        fn cancelled(&self) -> bool {
            self.runtime.cancelled()
        }
        fn sleep(&self, duration: Duration) {
            (self.waiting)();
            self.runtime.sleep(duration);
        }
    }
    Ok(agent_queue::fsio::lock_exclusive_ranked_all(
        locks,
        purpose,
        &Noting { runtime, waiting },
        rank,
    )?)
}

pub(crate) fn atomic_json(path: &Path, value: &Value) -> AgentResult<()> {
    Ok(agent_queue::fsio::atomic_json(path, value)?)
}

/// Recognize one securely owned named temporary created by [`atomic_json`].
pub(crate) fn is_atomic_json_temporary(path: &Path) -> AgentResult<bool> {
    Ok(agent_queue::fsio::is_atomic_json_temporary(path)?)
}

/// Remove only securely recognized atomic-write residue and fsync the containing directory.
pub(crate) fn cleanup_atomic_json_temporaries(directory: &Path) -> AgentResult<()> {
    Ok(agent_queue::fsio::cleanup_atomic_json_temporaries(
        directory,
    )?)
}

#[cfg(test)]
fn read_json(path: &Path) -> AgentResult<Value> {
    Ok(agent_queue::fsio::read_json(path)?)
}

pub(crate) fn read_private_json(path: &Path) -> AgentResult<Value> {
    Ok(agent_queue::fsio::read_private_json(path)?)
}

pub(crate) fn sync_directory(path: &Path) -> AgentResult<()> {
    Ok(agent_queue::fsio::sync_directory(path)?)
}

fn real_path(path: &Path) -> AgentResult<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                AgentError::delivery(format!("cannot read current directory: {error}"))
            })?
            .join(path)
    };
    Ok(fs::canonicalize(&absolute).unwrap_or_else(|_| lexical_normalize(&absolute)))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn client_error(error: AdapterError) -> AgentError {
    AgentError::Client(error)
}

fn io_error(action: &str, path: &Path, error: io::Error) -> AgentError {
    AgentError::delivery(format!("cannot {action} {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    // #2874/#2875: definite delivery states (deadline-free typing, reached_pane, receipt).
    mod definite_state;
    // #2838: authorized bare slash commands in the queue.
    mod raw_slash;
    // #2640: a drain yields the pane before waiting for delivery.
    mod lock_order;
    // Owner 358: delivery orders, judged on panes that refuse.
    mod delivery_order;

    #[test]
    fn an_admission_refusal_stamps_no_typing_on_the_unconfirmed_direct_path() {
        // #3029 pane-admission-state-failures: the direct client stamped
        // typing before admission, so a state refusal that typed nothing
        // still read as a prompt that may have been typed, and a pane that
        // changed meanwhile quarantined it. The stamp is inside the
        // admitted closure now, before the prompt command itself.
        struct StampingRuntime {
            marker: PathBuf,
            stamps: AtomicU64,
        }
        impl AgentRuntime for StampingRuntime {
            fn monotonic(&self) -> Duration {
                Duration::ZERO
            }
            fn sleep(&self, _duration: Duration) {}
            fn input_started(&self) {
                self.stamps.fetch_add(1, AtomicOrdering::SeqCst);
                fs::write(&self.marker, "stamped").unwrap();
            }
        }
        let directory = TestDirectory::new("admission-stamp");
        let herdr = directory.path().join("herdr");
        fs::write(
            &herdr,
            r#"#!/bin/sh
dir=$(dirname "$0")
printf '%s %s %s\n' "$1" "$2" "$3" >> "$dir/calls"
if [ "$1" = pane ] && [ "$2" = get ]; then
  printf '{"result":{"pane":{"pane_id":"%s","workspace_id":"w1","cwd":"/tmp","agent":"no-such-harness","agent_status":"idle"}}}\n' "$3"
  exit 0
fi
if [ "$1" = agent ] && [ "$2" = prompt ]; then
  if [ -e "$dir/stamped" ]; then echo stamped >> "$dir/calls"; else echo unstamped >> "$dir/calls"; fi
  exit 0
fi
exit 2
"#,
        )
        .unwrap();
        fs::set_permissions(&herdr, fs::Permissions::from_mode(0o755)).unwrap();
        let client = HerdrClient::with_executable("direct", &herdr).unwrap();
        let runtime = StampingRuntime {
            marker: directory.path().join("stamped"),
            stamps: AtomicU64::new(0),
        };
        let unique = TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        let refused = format!("w3029-{}-{unique}-refused", std::process::id());
        let admitted = format!("w3029-{}-{unique}-admitted", std::process::id());
        let refused_dir = crate::pane_admission::pane_dir(&refused);
        fs::create_dir_all(refused_dir.parent().expect("pane parent")).unwrap();
        fs::write(&refused_dir, "a file where the pane directory belongs").unwrap();
        let refusal = client.submit_with_runtime(&refused, "hello", &runtime);
        let stamps_after_refusal = runtime.stamps.load(AtomicOrdering::SeqCst);
        let calls_after_refusal = fs::read_to_string(directory.path().join("calls")).unwrap();
        let admitted_dir = crate::pane_admission::pane_dir(&admitted);
        let delivery = client.submit_with_runtime(&admitted, "hello", &runtime);
        let calls = fs::read_to_string(directory.path().join("calls")).unwrap();
        let _ = fs::remove_file(&refused_dir);
        let _ = fs::remove_dir_all(&admitted_dir);
        let error = refusal.expect_err("a file leaf refuses admission");
        assert_eq!(error.kind(), AdapterErrorKind::NotStaged, "{error}");
        assert!(error.to_string().contains("nothing was typed"), "{error}");
        assert_eq!(stamps_after_refusal, 0, "a refusal stamps no typing");
        assert!(
            !calls_after_refusal.contains("agent prompt"),
            "{calls_after_refusal}"
        );
        assert_eq!(delivery.unwrap(), Submission::Unconfirmed);
        assert_eq!(runtime.stamps.load(AtomicOrdering::SeqCst), 1);
        assert!(
            calls.contains("stamped\n") && !calls.contains("unstamped"),
            "the stamp precedes the prompt command: {calls}"
        );
    }

    #[test]
    fn a_stranded_prompts_flush_is_never_refused_for_its_text() {
        // #2804 review S1: a prompt an older build left stranded may hold a control character
        // it typed raw (it refused only ESC and NUL). The flush types nothing, so it must not
        // be filed as "nothing was typed" while that text sits in the editor.
        let directory = TestDirectory::new("stranded-bel");
        prepare(directory.path()).unwrap();
        fs::write(
            directory.path().join("inbox/old.json"),
            json!({
                "id": "old", "text": "ring \u{7} bell", "typed_as": "ring \u{7} bell",
                "queued_at": 100.0, "delivery_attempts": 0, "stranded_at": 150.0,
                "stranded_passes": 1, "delivery_state": "pending",
                "delivery_error": "stranded_prompt: pane w1:p1: prompt is still staged"
            })
            .to_string(),
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert!(
            !directory.path().join("failed/old.json").exists(),
            "{result:?}"
        );
    }

    #[test]
    fn under_a_small_attempt_budget_a_spent_head_still_holds_the_prompts_behind_it() {
        // #2804 review S2: a drain whose per-call budget is below the queue's bound never types
        // a later prompt ahead of a pending one that already has attempts.
        let directory = TestDirectory::new("small-budget-order");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "spent", 100.0, "tried once", 1);
        write_item_2804(&directory, "g1", 200.0, "the prompt behind it", 0);
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                max_attempts: 1,
                ..quick_2804()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(result.delivered.is_empty(), "{result:?}");
        assert!(fake.runs().is_empty(), "{:?}", fake.runs());
        assert_eq!(result.pending, ["g1", "spent"], "{result:?}");
        assert_eq!(result.blocked_id.as_deref(), Some("spent"), "{result:?}");
    }

    #[test]
    fn the_text_rule_note_names_the_queue_message_and_is_added_once() {
        let shown = with_shown_note("a\u{1b}b", Some("m-1"));
        assert_eq!(
            shown,
            format!(
                "{}\n[agentctl: 1 control or direction character shown as {} escapes; the exact \
                 text is kept with queue message m-1]",
                r"a\u{1b}b", r"\u{..}"
            )
        );
        // Already shown: unchanged, no second note.
        assert_eq!(with_shown_note(&shown, Some("m-1")), shown);
        assert!(matches!(
            with_shown_note("plain", Some("m-1")),
            Cow::Borrowed("plain")
        ));
        assert_eq!(with_shown_note("one\r\ntwo", None), "one\ntwo");
        assert!(enqueue_refusal("ok \u{1b}", false, Some(MAX_TYPED_PROMPT_BYTES)).is_none());
        assert!(enqueue_refusal("\u{85}\u{2028}", false, None)
            .is_some_and(|refusal| refusal.contains("blank")));
    }

    #[test]
    fn the_drain_names_the_prompt_a_stranded_paste_holds_it_at() {
        // #2804 S5: a prompt left unsent in the editor stops every pass; the drain names it so
        // watch can report it by id and age.
        let directory = TestDirectory::new("stranded-named");
        let agent = GenericTuiAgent {
            inner: FakeAgent::new(&["idle"]),
            tui: crate::unknown_harness::fake::FakeTui::new(),
        };
        enqueue(
            directory.path(),
            "please run the gate and report back",
            Some("first"),
        )
        .unwrap();
        enqueue(
            directory.path(),
            "and then write the handoff",
            Some("second"),
        )
        .unwrap();
        agent.tui.state().drop_enters = 100;
        for pass in 1..=2 {
            let result = drain_with_runtime(
                &agent,
                &target(),
                directory.path(),
                quick_2804(),
                &FakeRuntime::default(),
            )
            .unwrap();
            assert_eq!(
                result.blocked_id.as_deref(),
                Some("first"),
                "pass {pass}: {result:?}"
            );
            let record = read_private_json(&directory.path().join("inbox/first.json")).unwrap();
            assert_eq!(record["stranded_passes"], pass, "{record}");
        }
    }

    // #2804 agentctl-queue-undeliverable-head-blocks: one prompt with control characters, or one
    // that can never be typed, never holds the prompts behind it.

    /// Write a pending item as another writer would (a raw text, no rule applied).
    fn write_item_2804(
        directory: &TestDirectory,
        name: &str,
        queued_at: f64,
        text: &str,
        attempts: u64,
    ) {
        fs::write(
            directory.path().join(format!("inbox/{name}.json")),
            json!({"id": name, "text": text, "queued_at": queued_at, "delivery_attempts": attempts})
                .to_string(),
        )
        .unwrap();
    }

    fn quick_2804() -> DrainOptions {
        DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        }
    }

    #[test]
    fn pacing_holds_an_update_never_the_owner_or_the_failed_digest() {
        // #3131 drain level: receipts, sender, spend, and root all
        // come from a real queue and drain, not from the test calling
        // the reminder writer itself.
        let directory = TestDirectory::new("pacing-drain");
        let state = TestDirectory::new("pacing-drain-state");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        let owner_done = format!("chat-{}", "a".repeat(64));
        for (lane, id, document) in [
            (
                "processed",
                owner_done.as_str(),
                json!({"id": owner_done, "text": "earlier owner", "confirmed_at": now - 5.0}),
            ),
            (
                "processed",
                "agent-done",
                json!({"id": "agent-done", "text": "earlier agent", "confirmed_at": now - 5.0, "sender_agent": "lane"}),
            ),
            (
                "inbox",
                "update-1",
                json!({"id": "update-1", "text": "held update", "queued_at": now, "delivery_attempts": 0, "sender_agent": "lane"}),
            ),
            (
                "inbox",
                "failed-digest-1",
                json!({"id": "failed-digest-1", "text": "[agentctl failed-digest]\none failure", "queued_at": now, "delivery_attempts": 0, "failed_digest": true}),
            ),
            (
                "inbox",
                "console-1",
                json!({"id": "console-1", "text": "[from human@host-a via agentctl]\nplease now", "queued_at": now, "delivery_attempts": 0}),
            ),
        ] {
            fs::write(
                directory.path().join(format!("{lane}/{id}.json")),
                document.to_string(),
            )
            .unwrap();
        }
        let options = DrainOptions {
            pace_messages: true,
            pacing_budget: 1,
            pacing_state_dir: Some(Arc::from(state.path())),
            // The fake target's session_agent is codex, the harness.
            // Telemetry and reminders must name this lane instead.
            pacing_recipient: Some("wide-lane".to_owned()),
            ..quick_2804()
        };
        // The retry choice shares the judgment: the owner's prompt,
        // never the held update queued ahead of it.
        assert_eq!(
            pacing_retry_candidate(directory.path(), None, &options)
                .0
                .as_deref(),
            Some("console-1")
        );
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            options,
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(
            result.delivered.contains(&"console-1".to_owned()),
            "{result:?}"
        );
        assert!(
            result.delivered.contains(&"failed-digest-1".to_owned()),
            "{result:?}"
        );
        assert_eq!(result.pending, ["update-1"], "{result:?}");
        assert!(
            result
                .blocked
                .as_deref()
                .is_some_and(|why| why.contains("pacing held")),
            "{result:?}"
        );
        assert_eq!(result.blocked_id.as_deref(), Some("update-1"));
        // One owner receipt plus this delivery spends past a budget
        // of one; the agent receipt does not count.
        let reminder: Value = serde_json::from_str(
            fs::read_to_string(state.path().join("pacing-reminders.jsonl"))
                .unwrap_or_else(|_| panic!("no reminder: {result:?}"))
                .trim(),
        )
        .unwrap();
        assert_eq!(reminder["sender"], "human@host-a", "{reminder}");
        assert_eq!(reminder["recipient"], "wide-lane", "{reminder}");
        assert_eq!(reminder["spent"], 2, "{reminder}");
        assert!(!directory.path().join("pacing-reminders.jsonl").exists());
        // Additive telemetry identity lets a reader join a held
        // judgment to its receipt and measure the delay.
        let telemetry = crate::pacing::telemetry_rows(state.path());
        let held = telemetry
            .iter()
            .find(|row| row["message_id"] == "update-1")
            .expect("held judgment");
        assert_eq!(held["delayed"], true, "{held}");
        assert_eq!(held["recipient"], "wide-lane", "{held}");
        assert!(held["queued_at"].as_f64().is_some(), "{held}");
    }

    #[test]
    fn a_retry_that_delivers_the_owner_keeps_the_held_update_named() {
        // #3131 pass shape: the main drain can't type because the
        // pane isn't ready, the retry delivers the owner alone, and
        // the absorbed pass must not end quiet beside held work.
        let directory = TestDirectory::new("pacing-retry-pass");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        for (lane, id, document) in [
            (
                "processed",
                "done-1",
                json!({"id": "done-1", "text": "earlier", "confirmed_at": now - 5.0}),
            ),
            (
                "inbox",
                "update-1",
                json!({"id": "update-1", "text": "held update", "queued_at": now, "delivery_attempts": 0}),
            ),
            (
                "inbox",
                "console-1",
                json!({"id": "console-1", "text": "[from human@host-a via agentctl]\nplease now", "queued_at": now, "delivery_attempts": 0}),
            ),
        ] {
            fs::write(
                directory.path().join(format!("{lane}/{id}.json")),
                document.to_string(),
            )
            .unwrap();
        }
        let options = DrainOptions {
            pace_messages: true,
            ..quick_2804()
        };
        let busy = FakeAgent::new(&["working"]);
        let mut merged = drain_with_runtime(
            &busy,
            &target(),
            directory.path(),
            options.clone(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(merged.delivered.is_empty(), "{merged:?}");
        let (candidate, held) = pacing_retry_candidate(directory.path(), None, &options);
        assert_eq!(candidate.as_deref(), Some("console-1"));
        assert_eq!(held, ["update-1"]);
        let idle = FakeAgent::new(&["idle"]);
        let retry = drain_with_runtime_binding(
            &idle,
            &target(),
            directory.path(),
            options,
            &FakeRuntime::default(),
            false,
            candidate,
        )
        .unwrap();
        assert_eq!(retry.delivered, ["console-1"], "{retry:?}");
        merged.absorb(retry);
        restore_pacing_block(&mut merged, &held);
        assert_eq!(merged.pending, ["update-1"], "{merged:?}");
        assert_eq!(merged.outcome, QueueOutcome::Pending, "{merged:?}");
        assert!(
            merged
                .blocked
                .as_deref()
                .is_some_and(|why| why.contains("pacing held")),
            "{merged:?}"
        );
        assert_eq!(merged.blocked_id.as_deref(), Some("update-1"));
    }

    #[test]
    fn the_retry_chooses_a_stalled_stranded_prompt_before_the_owner() {
        // #3131 causal choice: without drain order the owner's
        // prompt wins this queue, and the retry would spend itself
        // behind a paste nothing can move past.
        let directory = TestDirectory::new("pacing-retry-stalled");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        for (id, document) in [
            (
                "console-1",
                json!({"id": "console-1", "text": "[from human@host-a via agentctl]\nplease now", "queued_at": now, "delivery_attempts": 0}),
            ),
            (
                "stalled-1",
                json!({"id": "stalled-1", "text": "staged paste", "queued_at": now + 1.0, "delivery_attempts": 0, "stranded_at": now, "delivery_error": "input_stalled: pane w1:p1 never drew it"}),
            ),
            (
                "update-1",
                json!({"id": "update-1", "text": "later update", "queued_at": now + 2.0, "delivery_attempts": 0}),
            ),
        ] {
            fs::write(
                directory.path().join(format!("inbox/{id}.json")),
                document.to_string(),
            )
            .unwrap();
        }
        let options = DrainOptions {
            pace_messages: true,
            ..quick_2804()
        };
        let (candidate, _) = pacing_retry_candidate(directory.path(), None, &options);
        assert_eq!(candidate.as_deref(), Some("stalled-1"));
    }

    #[test]
    fn owner_console_slash_accumulates_toward_the_budget() {
        // #3131: a processed owner-console slash command and a
        // pending one are two owner deliveries against a budget of
        // one, so the drain writes the reminder.
        let directory = TestDirectory::new("pacing-slash-budget");
        let state = TestDirectory::new("pacing-slash-state");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        let slash = |id: &str, text: &str| {
            json!({
                "id": id, "text": text, "raw": true, "queued_at": now,
                "delivery_attempts": 0,
                "raw_slash": {"sender": "human@host-a", "proof": "owner-console"}
            })
        };
        let mut done = slash("slash-done", "/compact");
        done["confirmed_at"] = json!(now - 5.0);
        fs::write(
            directory.path().join("processed/slash-done.json"),
            done.to_string(),
        )
        .unwrap();
        fs::create_dir_all(directory.path().join("inbox.v2")).unwrap();
        fs::write(
            directory.path().join("inbox.v2/slash-1.json"),
            slash("slash-1", "/clear").to_string(),
        )
        .unwrap();
        let options = DrainOptions {
            pace_messages: true,
            pacing_budget: 1,
            pacing_state_dir: Some(Arc::from(state.path())),
            pacing_recipient: Some("wide-lane".to_owned()),
            ..quick_2804()
        };
        assert!(pacing_owner(
            "slash-1",
            slash("slash-1", "/clear").as_object().unwrap()
        ));
        let busy = FakeAgent::new(&["working"]);
        let result = drain_with_runtime(
            &busy,
            &target(),
            directory.path(),
            options,
            &FakeRuntime::default(),
        )
        .unwrap();
        let reminder: Value = serde_json::from_str(
            fs::read_to_string(state.path().join("pacing-reminders.jsonl"))
                .unwrap_or_else(|_| panic!("no reminder: {result:?}"))
                .trim(),
        )
        .unwrap();
        assert_eq!(reminder["sender"], "human@host-a", "{reminder}");
        assert_eq!(reminder["spent"], 2, "{reminder}");
    }

    #[test]
    fn deadlines_order_below_tier3_and_aged_work_beats_fresh_blockers() {
        let directory = TestDirectory::new("pacing-order");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        for (id, document) in [
            (
                "status-1",
                json!({"id":"status-1","text":"s","queued_at":now,"pacing_tier":"status","pacing_owed_since":now-1790.0}),
            ),
            (
                "update-1",
                json!({"id":"update-1","text":"u","queued_at":now-540.0}),
            ),
            (
                "blocker-1",
                json!({"id":"blocker-1","text":"b","queued_at":now,"pacing_tier":"blocker","pacing_reason":"red"}),
            ),
            (
                "console-1",
                json!({"id":"console-1","text":"[from human@host-a via agentctl]\nplease","queued_at":now}),
            ),
        ] {
            fs::write(
                directory.path().join(format!("inbox/{id}.json")),
                document.to_string(),
            )
            .unwrap();
        }
        let paths: Vec<PathBuf> = ["blocker-1", "status-1", "console-1", "update-1"]
            .iter()
            .map(|id| directory.path().join(format!("inbox/{id}.json")))
            .collect();
        let ordered: Vec<String> = pacing_order(paths, agent_queue::pacing::Policy::default())
            .iter()
            .filter_map(|path| message_id_from_path(path).ok())
            .collect();
        assert_eq!(ordered, ["console-1", "status-1", "update-1", "blocker-1"]);
    }

    #[test]
    fn overdue_work_still_waits_out_its_spacing() {
        let directory = TestDirectory::new("pacing-flood");
        prepare(directory.path()).unwrap();
        let now = unix_seconds();
        fs::write(
            directory.path().join("processed/done.json"),
            json!({"id":"done","text":"x","confirmed_at":now-5.0}).to_string(),
        )
        .unwrap();
        for (id, document) in [
            (
                "update-1",
                json!({"id":"update-1","text":"u","queued_at":now-7200.0,"delivery_attempts":0}),
            ),
            (
                "blocker-1",
                json!({"id":"blocker-1","text":"b","queued_at":now-7200.0,"delivery_attempts":0,"pacing_tier":"blocker","pacing_reason":"red"}),
            ),
            (
                "status-1",
                json!({"id":"status-1","text":"s","queued_at":now,"delivery_attempts":0,"pacing_tier":"status","pacing_owed_since":now-7200.0}),
            ),
        ] {
            fs::write(
                directory.path().join(format!("inbox/{id}.json")),
                document.to_string(),
            )
            .unwrap();
        }
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                pace_messages: true,
                ..quick_2804()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(
            result.delivered.is_empty(),
            "overdue backlog flooded: {result:?}"
        );
        assert_eq!(result.pending.len(), 3);
    }

    #[test]
    fn pacing_without_a_registered_recipient_spaces_but_writes_no_rows() {
        // #3131: a library drain that can't name the registered
        // recipient still spaces the update, and a path-shaped name
        // gets the same treatment. Neither may leave telemetry or a
        // reminder a reader would have to guess at.
        for recipient in [None, Some("../worker".to_owned())] {
            let directory = TestDirectory::new("pacing-no-recipient");
            let state = TestDirectory::new("pacing-no-recipient-state");
            prepare(directory.path()).unwrap();
            let now = unix_seconds();
            for (lane, id, document) in [
                (
                    "processed",
                    "chat-done",
                    json!({"id": format!("chat-{}", "a".repeat(64)), "text": "owner", "confirmed_at": now - 5.0}),
                ),
                (
                    "inbox",
                    "update-1",
                    json!({"id": "update-1", "text": "held", "queued_at": now, "delivery_attempts": 0}),
                ),
                (
                    "inbox",
                    "console-1",
                    json!({"id": "console-1", "text": "[from human@host-a via agentctl]\nplease", "queued_at": now, "delivery_attempts": 0}),
                ),
            ] {
                fs::write(
                    directory.path().join(format!("{lane}/{id}.json")),
                    document.to_string(),
                )
                .unwrap();
            }
            let options = DrainOptions {
                pace_messages: true,
                pacing_budget: 0,
                pacing_state_dir: Some(Arc::from(state.path())),
                pacing_recipient: recipient,
                ..quick_2804()
            };
            let fake = FakeAgent::new(&["idle"]);
            let result = drain_with_runtime(
                &fake,
                &target(),
                directory.path(),
                options,
                &FakeRuntime::default(),
            )
            .unwrap();
            assert_eq!(result.pending, ["update-1"], "{result:?}");
            assert!(!state.path().join("pacing-telemetry").exists());
            assert!(!state.path().join("pacing-reminders.jsonl").exists());
        }
    }

    /// Whether `text` holds a control character other than a line feed or tab.
    fn has_raw_control_2804(text: &str) -> bool {
        text.chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    }

    const POISON_2804: &str = "\u{1b}[33mwarning:\u{1b}[0m test output\u{0}";

    fn poison_shown_2804(id: &str) -> String {
        format!(
            "{}\n[agentctl: 3 control or direction characters shown as {} escapes; the exact text \
             is kept with queue message {id}]",
            r"\u{1b}[33mwarning:\u{1b}[0m test output\u{0}", r"\u{..}"
        )
    }

    #[test]
    fn a_prompt_with_control_characters_is_delivered_shown_and_the_queue_behind_it_follows() {
        for harness in ["claude", "codex"] {
            let directory = TestDirectory::new(&format!("shown-{harness}"));
            prepare(directory.path()).unwrap();
            write_item_2804(&directory, "poison", 100.0, POISON_2804, 0);
            for (index, name) in ["g1", "g2", "g3"].into_iter().enumerate() {
                write_item_2804(
                    &directory,
                    name,
                    200.0 + index as f64,
                    &format!("good prompt {name}"),
                    0,
                );
            }
            let fake =
                FakeAgent::with_screen(crate::submission::fake::FakeScreen::new(harness, false));
            let result = drain_with_runtime(
                &fake,
                &target(),
                directory.path(),
                quick_2804(),
                &FakeRuntime::default(),
            )
            .unwrap();
            assert_eq!(
                result.delivered,
                ["poison", "g1", "g2", "g3"],
                "{harness}: {result:?}"
            );
            assert!(result.blocked.is_none(), "{harness}: {result:?}");
            let submitted = fake.screen.as_ref().unwrap().state().submitted.clone();
            assert_eq!(
                submitted.first(),
                Some(&poison_shown_2804("poison")),
                "{harness}"
            );
            assert!(
                submitted.iter().all(|typed| !has_raw_control_2804(typed)),
                "{submitted:?}"
            );
            let record =
                read_private_json(&directory.path().join("processed/poison.json")).unwrap();
            assert_eq!(record["text"], POISON_2804, "the exact text is kept");
            assert_eq!(record["typed_as"], poison_shown_2804("poison"));
        }
    }

    #[test]
    fn an_unknown_tui_gets_control_characters_shown_and_the_queue_follows() {
        let directory = TestDirectory::new("shown-unknown");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "poison", 100.0, POISON_2804, 0);
        write_item_2804(&directory, "g1", 200.0, "the prompt behind it", 0);
        let agent = GenericTuiAgent {
            inner: FakeAgent::new(&["idle"]),
            tui: crate::unknown_harness::fake::FakeTui::new(),
        };
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["poison", "g1"], "{result:?}");
        // The fake records each paste inside the bracketed-paste markers it was sent in.
        let typed: Vec<String> = agent
            .tui
            .state()
            .inputs
            .iter()
            .filter_map(|input| input.strip_prefix("paste:"))
            .map(|paste| {
                paste
                    .trim_start_matches("\u{1b}[200~")
                    .trim_end_matches("\u{1b}[201~")
                    .to_owned()
            })
            .collect();
        assert_eq!(
            typed,
            [
                poison_shown_2804("poison"),
                "the prompt behind it".to_owned()
            ]
        );
    }

    #[test]
    fn the_native_prompt_path_never_types_a_raw_control_character() {
        // The path slash commands and harnesses without a composer model take: Herdr's own
        // `agent prompt`, which nothing on it refused.
        let directory = TestDirectory::new("shown-native");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "poison", 100.0, POISON_2804, 0);
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["poison"], "{result:?}");
        assert_eq!(fake.runs(), [poison_shown_2804("poison")]);
    }

    #[test]
    fn a_blank_head_is_filed_and_the_prompts_behind_it_are_delivered_in_order() {
        let directory = TestDirectory::new("blank-head");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "blank", 100.0, "  \n\t  ", 0);
        for (index, name) in ["g1", "g2", "g3"].into_iter().enumerate() {
            write_item_2804(
                &directory,
                name,
                200.0 + index as f64,
                &format!("good prompt {name}"),
                0,
            );
        }
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["g1", "g2", "g3"], "{result:?}");
        assert_eq!(result.quarantined, ["blank"], "{result:?}");
        assert!(result.pending.is_empty(), "{result:?}");
        let sidecar = read_private_json(&directory.path().join("failed/blank.json.error")).unwrap();
        assert_eq!(sidecar["outcome"], "invalid_message");
        let error = sidecar["error"].as_str().unwrap();
        assert!(
            error.starts_with("undeliverable: the prompt text is blank"),
            "{error}"
        );
        let record = read_private_json(&directory.path().join("failed/blank.json")).unwrap();
        assert!(
            record.get("possibly_submitted").is_none(),
            "nothing was typed: {record}"
        );
        let screen = fake.screen.as_ref().unwrap().state();
        let typed: Vec<&String> = screen
            .submitted
            .iter()
            .chain(screen.queued.iter())
            .chain(screen.steered.iter())
            .collect();
        assert_eq!(
            typed,
            ["good prompt g1", "good prompt g2", "good prompt g3"]
        );
    }

    #[test]
    fn a_transport_refusal_of_the_text_files_the_prompt_and_the_queue_goes_on() {
        let directory = TestDirectory::new("refused-text");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "refused", 100.0, "REFUSE-ME please", 0);
        write_item_2804(&directory, "g1", 200.0, "the prompt behind it", 0);
        write_item_2804(&directory, "g2", 300.0, "and the next one", 0);
        let fake = FakeAgent::new(&["idle"]);
        fake.state.lock().unwrap().refuse_marker = Some("REFUSE-ME".to_owned());
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.quarantined, ["refused"], "{result:?}");
        assert_eq!(result.delivered, ["g1", "g2"], "{result:?}");
        assert_eq!(fake.runs(), ["the prompt behind it", "and the next one"]);
        let sidecar =
            read_private_json(&directory.path().join("failed/refused.json.error")).unwrap();
        assert_eq!(sidecar["outcome"], "invalid_message");
        assert!(!directory.path().join("inflight/refused.json").exists());
    }

    #[test]
    fn send_refuses_a_text_the_drain_could_never_type_and_stores_a_shown_text_with_its_original() {
        let directory = TestDirectory::new("enqueue-rule");
        let blank = enqueue(directory.path(), "  \n\t ", None)
            .unwrap_err()
            .to_string();
        assert!(blank.contains("blank"), "{blank}");
        assert!(blank.contains("nothing was queued"), "{blank}");
        // 30 000 bytes raw, six times that once its escapes are shown: over the limit.
        let big = enqueue(directory.path(), &"\u{1b}".repeat(30_000), None)
            .unwrap_err()
            .to_string();
        assert!(big.contains("over the"), "{big}");
        let inbox = directory.path().join("inbox");
        assert!(
            !inbox.exists() || fs::read_dir(&inbox).unwrap().count() == 0,
            "nothing was written"
        );
        enqueue(directory.path(), POISON_2804, Some("kept")).unwrap();
        let stored = read_private_json(&directory.path().join("inbox/kept.json")).unwrap();
        assert_eq!(stored["text"], poison_shown_2804("kept"));
        assert_eq!(stored["raw_text"], POISON_2804);
    }

    #[test]
    fn a_prompt_out_of_attempts_is_filed_and_the_queue_goes_on() {
        let directory = TestDirectory::new("out-of-attempts");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "spent", 100.0, "tried three times", 3);
        write_item_2804(&directory, "g1", 200.0, "the prompt behind it", 0);
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.quarantined, ["spent"], "{result:?}");
        assert_eq!(result.delivered, ["g1"], "{result:?}");
        let sidecar = read_private_json(&directory.path().join("failed/spent.json.error")).unwrap();
        assert_eq!(sidecar["outcome"], "possibly_submitted");
        let error = sidecar["error"].as_str().unwrap();
        assert!(
            error.starts_with("out_of_attempts: message spent reached the maximum"),
            "{error}"
        );
    }

    #[test]
    fn a_chat_request_with_control_characters_is_stored_shown_and_retimed_at_delivery() {
        let directory = TestDirectory::new("shown-retimed");
        let created = "2026-10-07T12:45:00Z";
        let text = format!(
            "[from owner via slack C1 · {}]\n\u{1b}[1mhello\u{1b}[0m",
            crate::prompt_time::deferred_field(created)
        );
        enqueue(directory.path(), &text, Some("chat-req")).unwrap();
        let stored = read_private_json(&directory.path().join("inbox/chat-req.json")).unwrap();
        let stored_text = stored["text"].as_str().unwrap();
        assert!(stored_text.contains("sent: 2026.10.07"), "{stored_text}");
        assert!(stored_text.contains(r"\u{1b}[1mhello"), "{stored_text}");
        assert!(!has_raw_control_2804(stored_text), "{stored_text:?}");
        assert_eq!(stored["sent_at"], created);
        let raw = stored["raw_text"].as_str().unwrap();
        assert!(
            raw.contains("\u{1b}[1mhello") && !raw.contains('\u{1}'),
            "{raw:?}"
        );
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["chat-req"], "{result:?}");
        let typed = fake.screen.as_ref().unwrap().state().submitted[0].clone();
        assert!(
            typed.contains("sent: 2026.10.07") && typed.contains("delivered"),
            "{typed}"
        );
        assert!(!has_raw_control_2804(&typed), "{typed:?}");
    }

    #[test]
    fn a_batch_shows_control_characters_and_never_holds_a_blank_member() {
        let directory = TestDirectory::new("batch-shown");
        prepare(directory.path()).unwrap();
        write_item_2804(
            &directory,
            "b1",
            100.0,
            "[from a via agentctl] first note",
            0,
        );
        write_item_2804(
            &directory,
            "b2",
            200.0,
            &format!("[from b via agentctl] {POISON_2804}"),
            0,
        );
        write_item_2804(&directory, "b3", 300.0, " \n ", 0);
        write_item_2804(
            &directory,
            "b4",
            400.0,
            "[from c via agentctl] last note",
            0,
        );
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.quarantined, ["b3"], "{result:?}");
        for id in ["b1", "b2", "b4"] {
            assert!(result.delivered.iter().any(|d| d == id), "{id}: {result:?}");
        }
        let screen = fake.screen.as_ref().unwrap().state();
        let typed: Vec<&String> = screen.queued.iter().chain(screen.steered.iter()).collect();
        assert!(
            typed.iter().any(|t| t.contains(r"\u{1b}[33mwarning:")),
            "{typed:?}"
        );
        assert!(typed.iter().all(|t| !has_raw_control_2804(t)), "{typed:?}");
    }

    #[test]
    fn a_near_limit_prompt_whose_opening_is_retimed_is_still_delivered() {
        // The size check is on the stored text; the few bytes a retimed opening adds never get a
        // prompt filed hours after it was accepted (#2804 S2).
        let directory = TestDirectory::new("near-limit");
        let header = format!(
            "[from owner via slack C1 · {}]\n",
            crate::prompt_time::deferred_field("2026-10-07T12:45:00Z")
        );
        let body = "x".repeat(MAX_TYPED_PROMPT_BYTES - header.len() - 64);
        enqueue(directory.path(), &format!("{header}{body}"), Some("big")).unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            quick_2804(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["big"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
    }

    use std::collections::{BTreeMap, VecDeque};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "herdr-agent-rust-{label}-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)
            ));
            fs::create_dir(&path).expect("create test directory");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
                .expect("set test directory mode");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct FakeState {
        /// Sessions a pane's foreground argv resumes, by pane (#947 test fake).
        foreground_sessions: BTreeMap<String, String>,
        /// What a read of the visible screen returns when the fake draws no composer.
        visible: Option<String>,
        infos: BTreeMap<String, AgentPaneInfo>,
        states: VecDeque<String>,
        last_state: String,
        runs: Vec<String>,
        waits: Vec<(String, String, u64)>,
        reads: Vec<String>,
        fail_run: bool,
        fail_pane_info: bool,
        /// Cancel this queue item (root, message ID, done flag) on the second
        /// pane check, while a drain waits on readiness (#1775 (c) test).
        cancel_on_check: Option<(PathBuf, String, Arc<AtomicBool>)>,
        /// Move this queue item from inbox/ to cancelled/ by hand (no
        /// tombstone) on the second pane check (#2022 test).
        hand_move_on_check: Option<(PathBuf, String, Arc<AtomicBool>)>,
        pane_checks: usize,
        fail_wait: bool,
        unwrapped_empty: bool,
        /// A receipt the submission returns after writing, instead of `Unconfirmed`.
        receipt: Option<crate::submission::SubmissionReceipt>,
        codex_ready: bool,
        /// An `unknown` Codex is ready when the fake screen shows its empty idle composer.
        codex_ready_from_screen: bool,
        readiness_checks: usize,
        misroute_submit: bool,
        /// Every submission is a probable (uncountermanded) misroute (#2875 test).
        probable_misroute_submit: bool,
        /// The submission is cancelled before it types anything.
        cancel_submit: bool,
        /// How long each screen-driven submission took on the runtime's clock.
        submit_spent: Vec<Duration>,
        verify_muse: bool,
        working_proves_printed: bool,
        /// How the fake harness transcript proves it took a prompt (#1882).
        transcript_proof: Option<String>,
        /// A text holding this marker is refused before anything is typed, as a transport
        /// refuses a text it can never type (#2804 test).
        refuse_marker: Option<String>,
        /// The pane's pinnable harness process, when a test sets one (#1596).
        process_pid: Option<u64>,
        /// Replace that process as soon as it has been pinned (#1596 pre-write swap).
        swap_process_after_pin: bool,
        /// Replace that process just before the next submission writes (#1596).
        process_pid_on_submit: Option<u64>,
        /// Report this session from the next submission on, as a slash clear does.
        session_on_submit: Option<String>,
        /// Draw this visible screen from the next submission on.
        visible_on_submit: Option<String>,
    }

    struct FakeAgent {
        panes: Vec<Pane>,
        workspace_label: String,
        state: Mutex<FakeState>,
        run_gate: Option<Arc<RunGate>>,
        cancel_after_run: Option<Arc<AtomicBool>>,
        screen: Option<crate::submission::fake::FakeScreen>,
    }

    impl FakeAgent {
        fn new(states: &[&str]) -> Self {
            let mut infos = BTreeMap::new();
            infos.insert("w1:p1".to_owned(), default_info("w1:p1", "session-1"));
            Self {
                panes: vec![Pane {
                    pane_id: "w1:p1".to_owned(),
                    tab_id: "w1:t1".to_owned(),
                    workspace_id: "w1".to_owned(),
                }],
                workspace_label: "acme".to_owned(),
                state: Mutex::new(FakeState {
                    infos,
                    states: states.iter().map(|state| (*state).to_owned()).collect(),
                    last_state: states.last().copied().unwrap_or("idle").to_owned(),
                    ..FakeState::default()
                }),
                run_gate: None,
                cancel_after_run: None,
                screen: None,
            }
        }

        /// [`Self::new`] serving only `pane_id`, for [`target_for`].
        fn with_pane(states: &[&str], pane_id: &str) -> Self {
            Self::new(states).on_pane(pane_id)
        }

        /// This fake serving only `pane_id` instead of the common pane.
        fn on_pane(mut self, pane_id: &str) -> Self {
            self.panes[0].pane_id = pane_id.to_owned();
            let mut state = self.state.lock().unwrap();
            let mut info = state.infos.remove("w1:p1").expect("default pane info");
            info.pane_id = pane_id.to_owned();
            state.infos.insert(pane_id.to_owned(), info);
            drop(state);
            self
        }

        fn with_screen(screen: crate::submission::fake::FakeScreen) -> Self {
            let mut fake = Self::new(&["idle"]);
            fake.screen = Some(screen);
            fake
        }

        fn with_run_gate(states: &[&str], run_gate: Arc<RunGate>) -> Self {
            let mut fake = Self::new(states);
            fake.run_gate = Some(run_gate);
            fake
        }

        fn with_cancel_after_run(states: &[&str], cancelled: Arc<AtomicBool>) -> Self {
            let mut fake = Self::new(states);
            fake.cancel_after_run = Some(cancelled);
            fake
        }

        fn with_duplicate_session() -> Self {
            let mut fake = Self::new(&["idle"]);
            fake.panes.push(Pane {
                pane_id: "w1:p2".to_owned(),
                tab_id: "w1:t1".to_owned(),
                workspace_id: "w1".to_owned(),
            });
            fake.state
                .lock()
                .expect("fake state")
                .infos
                .insert("w1:p2".to_owned(), default_info("w1:p2", "session-1"));
            fake
        }

        fn runs(&self) -> Vec<String> {
            self.state.lock().expect("fake state").runs.clone()
        }

        fn waits(&self) -> Vec<(String, String, u64)> {
            self.state.lock().expect("fake state").waits.clone()
        }
    }

    impl AgentApi for FakeAgent {
        fn harness_identity(
            &self,
            _pane_id: &str,
            _kind: &str,
        ) -> crate::error::Result<Option<CustomProcessIdentity>> {
            let mut state = self.state.lock().unwrap();
            let pinned = state.process_pid.map(fake_process);
            if pinned.is_some() && std::mem::take(&mut state.swap_process_after_pin) {
                state.process_pid = Some(999);
            }
            Ok(pinned)
        }

        fn verify_harness_identity(
            &self,
            _pane_id: &str,
            expected: &CustomProcessIdentity,
        ) -> crate::error::Result<bool> {
            Ok(self.state.lock().unwrap().process_pid == Some(expected.pid))
        }

        fn foreground_session(
            &self,
            pane_id: &str,
            _session_agent: &str,
        ) -> crate::error::Result<Option<String>> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .foreground_sessions
                .get(pane_id)
                .cloned())
        }

        fn verifies_muse_followups(&self) -> bool {
            self.state.lock().unwrap().verify_muse
        }

        fn working_wait_proves_printed(&self) -> bool {
            self.state.lock().unwrap().working_proves_printed
        }

        fn transcript_took_with_runtime(
            &self,
            _info: &AgentPaneInfo,
            _text: &str,
            _since: f64,
            _runtime: &dyn AgentRuntime,
        ) -> Option<String> {
            self.state.lock().unwrap().transcript_proof.clone()
        }

        fn codex_idle_ready_with_runtime(
            &self,
            _info: &AgentPaneInfo,
            _runtime: &dyn AgentRuntime,
        ) -> crate::error::Result<bool> {
            let mut state = self.state.lock().unwrap();
            state.readiness_checks += 1;
            if state.codex_ready_from_screen {
                let screen = self.screen.as_ref().expect("a fake screen").render();
                return Ok(crate::harness::codex::idle_composer(&screen));
            }
            Ok(state.codex_ready)
        }

        // As the production clients do: the composer the screen draws, and the drain's queue.
        fn recover_stale_draft_with_runtime(
            &self,
            pane_id: &str,
            runtime: &dyn AgentRuntime,
        ) -> crate::error::Result<Option<String>> {
            let (Some(screen), Some(queue)) = (&self.screen, runtime.typed_prompts_queue()) else {
                return Ok(None);
            };
            let harness = screen.state().harness;
            crate::submission::recover_typed_draft(screen, pane_id, harness, &queue, runtime)
        }

        fn panes(&self) -> crate::error::Result<Vec<Pane>> {
            Ok(self.panes.clone())
        }

        fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
            if self.state.lock().expect("fake state").fail_pane_info {
                return Err(AdapterError::unavailable(
                    "cannot invoke Herdr: control command was cancelled",
                ));
            }
            // A scripted mid-wait cancel (#1775 (c)): the drain has dropped
            // the queue lock for its readiness wait, so cancel sets the
            // prompt aside at once, as `agentctl cancel` did live.
            let scripted = {
                let mut state = self.state.lock().expect("fake state");
                state.pane_checks += 1;
                if state.pane_checks == 2 {
                    state.cancel_on_check.take()
                } else {
                    None
                }
            };
            if let Some((root, message_id, done)) = scripted {
                let _ = cancel(&root, &message_id, "no longer wanted");
                done.store(true, AtomicOrdering::SeqCst);
            }
            let hand_moved = {
                let mut state = self.state.lock().expect("fake state");
                if state.pane_checks == 2 {
                    state.hand_move_on_check.take()
                } else {
                    None
                }
            };
            if let Some((root, message_id, done)) = hand_moved {
                // A hand retirement (#2022): the file moves to cancelled/
                // with its state stamped, and no tombstone is written.
                let source = root.join("inbox").join(format!("{message_id}.json"));
                if let Ok(mut document) = load_message(&source) {
                    document.insert("delivery_state".to_owned(), json!("cancelled"));
                    document.insert("cancel_reason".to_owned(), json!("cancelled"));
                    document.insert("cancelled_at".to_owned(), json!(unix_seconds()));
                    let _ = atomic_json(&source, &Value::Object(document));
                }
                let cancelled = root.join("cancelled");
                let _ = std::fs::create_dir_all(&cancelled);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(
                        &cancelled,
                        std::fs::Permissions::from_mode(0o700),
                    );
                }
                let _ = std::fs::rename(source, cancelled.join(format!("{message_id}.json")));
                done.store(true, AtomicOrdering::SeqCst);
            }
            let mut state = self.state.lock().expect("fake state");
            let mut info = state
                .infos
                .get(pane_id)
                .cloned()
                .ok_or_else(|| AdapterError::unavailable("missing pane"))?;
            if let Some(next) = state.states.pop_front() {
                state.last_state = next;
            }
            info.status.clone_from(&state.last_state);
            Ok(info)
        }

        fn workspace_label(&self, _workspace_id: &str) -> crate::error::Result<String> {
            Ok(self.workspace_label.clone())
        }

        fn run(&self, _pane_id: &str, text: &str) -> crate::error::Result<()> {
            if let Some(gate) = &self.run_gate {
                gate.enter_and_wait();
            }
            let mut state = self.state.lock().expect("fake state");
            state.runs.push(text.to_owned());
            if let Some(cancelled) = &self.cancel_after_run {
                cancelled.store(true, AtomicOrdering::SeqCst);
            }
            if state.fail_run {
                Err(AdapterError::unavailable("connection vanished after write"))
            } else {
                Ok(())
            }
        }

        fn submit_with_runtime(
            &self,
            pane_id: &str,
            text: &str,
            runtime: &dyn AgentRuntime,
        ) -> crate::error::Result<Submission> {
            let refuse_marker = self.state.lock().expect("fake state").refuse_marker.clone();
            if let Some(marker) = refuse_marker.filter(|marker| text.contains(marker.as_str())) {
                return Ok(Submission::NotStaged(format!(
                    "undeliverable: the transport refuses {marker}; nothing was typed"
                )));
            }
            if self.state.lock().expect("fake state").misroute_submit {
                return Err(AdapterError::misroute_recovered(
                    "prompt reached the wrong program",
                ));
            }
            if self
                .state
                .lock()
                .expect("fake state")
                .probable_misroute_submit
            {
                return Err(AdapterError::probable_misroute(
                    "prompt for agent cannot be attributed: target does not show it, \
                     other panes {\"w1:p9\":\"fresh\"}; quarantined without a note",
                ));
            }
            if self.state.lock().expect("fake state").cancel_submit {
                return Err(AdapterError::cancelled("control command was cancelled"));
            }
            {
                // A swap between the claim-time check and the write (#1596): only the
                // process, session, or screen a test named changes, before anything is
                // recorded as written.
                let mut state = self.state.lock().expect("fake state");
                if let Some(pid) = state.process_pid_on_submit.take() {
                    state.process_pid = Some(pid);
                }
                if let Some(session) = state.session_on_submit.take() {
                    if let Some(info) = state.infos.get_mut(pane_id) {
                        info.session_value = Some(session);
                    }
                }
                if let Some(visible) = state.visible_on_submit.take() {
                    state.visible = Some(visible);
                }
            }
            match &self.screen {
                // Mirrors the production override: the composer is driven directly, for the
                // harness the screen draws.
                Some(screen) => {
                    // Read before the call: the screen's lock must not be held while it types.
                    let harness = screen.state().harness;
                    let started = runtime.monotonic();
                    let submission = crate::submission::submit_verified(
                        screen,
                        pane_id,
                        harness,
                        text,
                        // No late-paste grace under the locks, as in production (#884).
                        crate::submission::SubmitTimeouts {
                            stage: Duration::from_secs(3),
                            stage_grace: Duration::ZERO,
                            submit: Duration::from_secs(5),
                            ..crate::submission::SubmitTimeouts::default()
                        },
                        runtime,
                    );
                    let spent = runtime.monotonic().saturating_sub(started);
                    self.state
                        .lock()
                        .expect("fake state")
                        .submit_spent
                        .push(spent);
                    submission
                }
                None => {
                    self.run_with_runtime(pane_id, text, runtime)?;
                    let receipt = self.state.lock().expect("fake state").receipt.clone();
                    Ok(receipt.map_or(Submission::Unconfirmed, Submission::Verified))
                }
            }
        }

        fn wait_agent_status(
            &self,
            pane_id: &str,
            status: &str,
            timeout_ms: u64,
        ) -> crate::error::Result<()> {
            let mut state = self.state.lock().expect("fake state");
            state
                .waits
                .push((pane_id.to_owned(), status.to_owned(), timeout_ms));
            if state.fail_wait {
                Err(AdapterError::unavailable("no working transition"))
            } else {
                Ok(())
            }
        }

        fn read(
            &self,
            _pane_id: &str,
            source: &str,
            _lines: Option<usize>,
        ) -> crate::error::Result<String> {
            if source == "visible" {
                if let Some(screen) = &self.screen {
                    return crate::submission::PromptTerminal::read_screen(screen, _pane_id);
                }
            }
            let mut state = self.state.lock().expect("fake state");
            state.reads.push(source.to_owned());
            if let Some(visible) = state.visible.clone().filter(|_| source == "visible") {
                return Ok(visible);
            }
            if source == "recent-unwrapped" && state.unwrapped_empty {
                Ok(String::new())
            } else {
                Ok("agent transcript\n".to_owned())
            }
        }
    }

    #[derive(Default)]
    struct RunGate {
        state: Mutex<(usize, bool)>,
        changed: Condvar,
    }

    impl RunGate {
        fn enter_and_wait(&self) {
            let mut state = self.state.lock().expect("run gate");
            state.0 += 1;
            self.changed.notify_all();
            while !state.1 {
                state = self.changed.wait(state).expect("run gate wait");
            }
        }

        fn wait_for_entries(&self, expected: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self.state.lock().expect("run gate");
            while state.0 < expected {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (next, timed) = self
                    .changed
                    .wait_timeout(state, remaining)
                    .expect("run gate timed wait");
                state = next;
                if timed.timed_out() && state.0 < expected {
                    return false;
                }
            }
            true
        }

        fn release(&self) {
            let mut state = self.state.lock().expect("run gate");
            state.1 = true;
            self.changed.notify_all();
        }
    }

    #[derive(Default)]
    struct FakeRuntime {
        millis: AtomicU64,
    }

    impl AgentRuntime for FakeRuntime {
        fn monotonic(&self) -> Duration {
            Duration::from_millis(self.millis.load(AtomicOrdering::SeqCst))
        }

        fn sleep(&self, duration: Duration) {
            self.millis.fetch_add(
                u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                AtomicOrdering::SeqCst,
            );
            // Fake time costs no real time, so a lock poll through
            // this sleep would spin at full CPU and starve the very
            // holder it waits for; yield instead.
            std::thread::yield_now();
        }
    }

    struct CancelRuntime {
        cancel_after_checks: u64,
        checks: AtomicU64,
    }

    impl CancelRuntime {
        fn new(cancel_after_checks: u64) -> Self {
            Self {
                cancel_after_checks,
                checks: AtomicU64::new(0),
            }
        }
    }

    impl AgentRuntime for CancelRuntime {
        fn monotonic(&self) -> Duration {
            Duration::ZERO
        }

        fn sleep(&self, _duration: Duration) {
            // As in FakeRuntime: never spin a lock poll at full CPU.
            std::thread::yield_now();
        }

        fn cancelled(&self) -> bool {
            self.checks.fetch_add(1, AtomicOrdering::SeqCst) >= self.cancel_after_checks
        }

        fn delivery_wait_chunk(&self) -> Option<Duration> {
            Some(Duration::from_millis(1))
        }
    }

    struct CancellationFlagRuntime {
        cancelled: Arc<AtomicBool>,
    }

    impl AgentRuntime for CancellationFlagRuntime {
        fn monotonic(&self) -> Duration {
            Duration::ZERO
        }

        fn sleep(&self, _duration: Duration) {
            // As in FakeRuntime: never spin a lock poll at full CPU.
            std::thread::yield_now();
        }

        fn cancelled(&self) -> bool {
            self.cancelled.load(AtomicOrdering::SeqCst)
        }

        fn delivery_wait_chunk(&self) -> Option<Duration> {
            Some(Duration::from_millis(1))
        }
    }

    /// A fake clock that stops on a chosen sleep after the inflight
    /// item carries `paste_started_at`: at that point a submission has
    /// started and the drain has released the queue lock, so a test
    /// can take that lock itself before submission continues. With
    /// `recheck_only`, the chosen sleep is the delayed re-check after
    /// a verified submission instead of the first sleep of any kind.
    struct PasteGateRuntime {
        clock: FakeRuntime,
        root: PathBuf,
        gate: Arc<RunGate>,
        gated: AtomicBool,
        recheck_only: bool,
    }

    impl PasteGateRuntime {
        fn paste_started(&self) -> bool {
            let Ok(entries) = fs::read_dir(self.root.join("inflight")) else {
                return false;
            };
            entries.flatten().any(|entry| {
                fs::read_to_string(entry.path())
                    .is_ok_and(|document| document.contains("\"paste_started_at\""))
            })
        }
    }

    impl AgentRuntime for PasteGateRuntime {
        fn monotonic(&self) -> Duration {
            self.clock.monotonic()
        }

        fn sleep(&self, duration: Duration) {
            let chosen = !self.recheck_only || duration == crate::submission::RECHECK_DELAY;
            if chosen && !self.gated.load(AtomicOrdering::SeqCst) && self.paste_started() {
                self.gated.store(true, AtomicOrdering::SeqCst);
                self.gate.enter_and_wait();
            }
            self.clock.sleep(duration);
        }

        fn delivery_wait_chunk(&self) -> Option<Duration> {
            Some(Duration::from_millis(1))
        }

        fn second_enter_enabled(&self) -> bool {
            true
        }
    }

    #[derive(Default)]
    struct CancelOnSleep {
        cancelled: AtomicBool,
    }

    impl AgentRuntime for CancelOnSleep {
        fn monotonic(&self) -> Duration {
            Duration::ZERO
        }

        fn sleep(&self, _duration: Duration) {
            self.cancelled.store(true, AtomicOrdering::SeqCst);
        }

        fn cancelled(&self) -> bool {
            self.cancelled.load(AtomicOrdering::SeqCst)
        }
    }

    fn fake_process(pid: u64) -> CustomProcessIdentity {
        CustomProcessIdentity {
            version: 1,
            boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
            pid,
            starttime_ticks: pid,
            executable_device: 5,
            executable_inode: 6,
        }
    }

    fn default_info(pane_id: &str, session: &str) -> AgentPaneInfo {
        AgentPaneInfo {
            pane_id: pane_id.to_owned(),
            workspace_id: "w1".to_owned(),
            cwd: "/work/mtg".to_owned(),
            agent: Some("codex".to_owned()),
            status: "idle".to_owned(),
            session_agent: Some("codex".to_owned()),
            session_value: Some(session.to_owned()),
            scroll: None,
            terminal_id: None,
            tab_id: None,
            reported_status: None,
        }
    }

    fn target() -> Target {
        target_for("w1:p1")
    }

    /// [`target`] for a pane only this test uses. Every test in the
    /// process shares one target-lock root keyed by pane digest, so a
    /// test on the common `w1:p1` pane queues behind every other
    /// test's drain; a test whose runtime never really waits (a fake
    /// clock, a frozen cancelled one) then spins instead of waiting.
    /// A unique pane removes that contention by construction.
    fn target_for(pane_id: &str) -> Target {
        Target {
            pane_id: Some(pane_id.to_owned()),
            session_agent: Some("codex".to_owned()),
            session_value: Some("session-1".to_owned()),
            expected_agent: Some("codex".to_owned()),
            expected_workspace: Some("acme".to_owned()),
            expected_cwd: Some(PathBuf::from("/work/mtg")),
        }
    }

    #[test]
    fn queue_only_persists_the_prompt_and_returns_pending_without_typing() {
        let directory = TestDirectory::new("queue-only");
        let fake = FakeAgent::new(&["idle"]);
        let result = queue_identified_managed(
            &target(),
            directory.path(),
            "queued for later",
            None,
            None,
            Some("queue-only-1"),
            &EnqueueStamps::default(),
            SendKind::Ordinary,
        )
        .expect("queue");
        assert_eq!(result.outcome, QueueOutcome::Pending);
        assert_eq!(result.message_id, "queue-only-1");
        assert_eq!(result.pending, ["queue-only-1"]);
        // Nothing was typed or run: the prompt sits durable in the inbox, and a
        // same-id resend answers its pending state, queueing no second copy (#2874).
        let inbox = directory.path().join("inbox").join("queue-only-1.json");
        assert!(inbox.is_file(), "prompt is durable in the queue");
        assert_eq!(read_json(&inbox).unwrap()["send_kind"], "ordinary");
        assert!(fake.state.lock().expect("fake state").runs.is_empty());
        let again = queue_identified_managed(
            &target(),
            directory.path(),
            "queued for later",
            None,
            None,
            Some("queue-only-1"),
            &EnqueueStamps::default(),
            SendKind::Ordinary,
        )
        .expect("same-id resend answers pending");
        assert_eq!(again.outcome, QueueOutcome::Pending);
        assert_eq!(again.pending, ["queue-only-1"]);
    }

    #[test]
    fn a_queued_prompt_is_typed_at_a_working_claudes_next_tool_boundary() {
        let directory = TestDirectory::new("queue-only-boundary");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        let queued = queue_identified_managed(
            &target,
            directory.path(),
            "queued while working",
            None,
            None,
            Some("queue-only-boundary-1"),
            &EnqueueStamps::default(),
            SendKind::Ordinary,
        )
        .expect("queue");
        assert_eq!(queued.outcome, QueueOutcome::Pending);
        assert!(
            fake.screen.as_ref().unwrap().state().pastes.is_empty(),
            "nothing typed while the prompt is only queued"
        );
        // The watcher's drain, delivering while working, types it at the boundary.
        let runtime = FakeRuntime::default();
        let result =
            drain_with_runtime(&fake, &target, directory.path(), while_working(), &runtime)
                .expect("drain");
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(result.delivered, ["queue-only-boundary-1"]);
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes.len(), 1);
        assert!(screen.pastes[0].contains("queued while working"));
    }

    #[test]
    fn resolved_pane_lock_digest_is_byte_for_byte_compatible() {
        assert_eq!(
            pane_lock_digest("w1:p1"),
            "a176b65b6a799f512519f02899c894b47e31ae17567009e92b90383974dcd38c"
        );
    }

    #[test]
    fn herdr_093_drain_uses_codex_readiness_only_for_unknown_and_preserves_native_states() {
        for (status, ready, delivered, checked) in [
            ("unknown", true, true, 1),
            ("unknown", false, false, 1),
            ("idle", false, true, 0),
            ("done", false, true, 0),
            ("working", true, false, 0),
            ("blocked", true, false, 0),
        ] {
            let directory = TestDirectory::new("herdr093-ready");
            let fake = FakeAgent::new(&[status]);
            fake.state.lock().unwrap().codex_ready = ready;
            enqueue(directory.path(), "one prompt", Some("once")).unwrap();
            let result = drain_with_runtime(
                &fake,
                &target(),
                directory.path(),
                DrainOptions {
                    ready_timeout: Duration::ZERO,
                    ..DrainOptions::default()
                },
                &FakeRuntime::default(),
            )
            .unwrap();
            assert_eq!(result.delivered == ["once"], delivered, "{status}");
            assert_eq!(
                fake.state.lock().unwrap().readiness_checks,
                checked,
                "{status}"
            );
            if delivered {
                assert_eq!(fake.runs(), ["one prompt"]);
            } else {
                assert!(fake.runs().is_empty());
                let document =
                    read_private_json(&directory.path().join("inbox/once.json")).unwrap();
                assert_eq!(document["delivery_attempts"], 0);
                assert_eq!(document["delivery_state"], "pending");
            }
        }
    }

    /// Fake whose composer is unreadable on the first probe and recovered on
    /// the second: the drain must deliver exactly once, through the queue.
    struct RecoveringAgent {
        inner: FakeAgent,
        submit_calls: AtomicU64,
    }

    impl AgentApi for RecoveringAgent {
        fn panes(&self) -> crate::error::Result<Vec<Pane>> {
            self.inner.panes()
        }
        fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
            self.inner.pane_info(pane_id)
        }
        fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String> {
            self.inner.workspace_label(workspace_id)
        }
        fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
            self.inner.run(pane_id, text)
        }
        fn wait_agent_status(
            &self,
            pane_id: &str,
            status: &str,
            timeout_ms: u64,
        ) -> crate::error::Result<()> {
            self.inner.wait_agent_status(pane_id, status, timeout_ms)
        }
        fn read(
            &self,
            pane_id: &str,
            source: &str,
            lines: Option<usize>,
        ) -> crate::error::Result<String> {
            self.inner.read(pane_id, source, lines)
        }
        fn submit_with_runtime(
            &self,
            _pane_id: &str,
            _text: &str,
            _runtime: &dyn AgentRuntime,
        ) -> crate::error::Result<Submission> {
            if self.submit_calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                let reason = crate::submission::composer_unreadable_reason(
                    "w1:p1",
                    "codex",
                    "   \n\n",
                    Some(crate::submission::ComposerProbe {
                        working: true,
                        interactive_ready: true,
                        foreground_matches: true,
                        scroll_offset_from_bottom: Some(0),
                        harness_binary_replaced: false,
                    }),
                    Duration::from_secs(15),
                )
                .expect("blank working probe is unreadable");
                return Ok(Submission::NotStaged(reason));
            }
            Ok(Submission::Verified(crate::submission::SubmissionReceipt {
                key: "Enter",
                key_presses: 1,
                elapsed: Duration::ZERO,
                evidence: "prompt text appeared above the composer".to_owned(),
                printed: true,
                settled: true,
                queued: false,
            }))
        }
    }

    /// An agent whose prompts go through the generic rules into a fake minimal TUI (#850
    /// unknown-harness-mode).
    struct GenericTuiAgent {
        inner: FakeAgent,
        tui: crate::unknown_harness::fake::FakeTui,
    }

    impl AgentApi for GenericTuiAgent {
        fn panes(&self) -> crate::error::Result<Vec<Pane>> {
            self.inner.panes()
        }
        fn pane_info(&self, pane_id: &str) -> crate::error::Result<AgentPaneInfo> {
            self.inner.pane_info(pane_id)
        }
        fn workspace_label(&self, workspace_id: &str) -> crate::error::Result<String> {
            self.inner.workspace_label(workspace_id)
        }
        fn run(&self, pane_id: &str, text: &str) -> crate::error::Result<()> {
            self.inner.run(pane_id, text)
        }
        fn wait_agent_status(
            &self,
            pane_id: &str,
            status: &str,
            timeout_ms: u64,
        ) -> crate::error::Result<()> {
            self.inner.wait_agent_status(pane_id, status, timeout_ms)
        }
        fn read(
            &self,
            pane_id: &str,
            source: &str,
            lines: Option<usize>,
        ) -> crate::error::Result<String> {
            self.inner.read(pane_id, source, lines)
        }
        fn submit_with_runtime(
            &self,
            pane_id: &str,
            text: &str,
            runtime: &dyn AgentRuntime,
        ) -> crate::error::Result<Submission> {
            crate::unknown_harness::submit(
                &self.tui,
                pane_id,
                text,
                crate::unknown_harness::timeouts(),
                runtime,
            )
        }
    }

    #[test]
    fn a_stranded_prompt_stays_pending_and_is_flushed_on_the_next_pass_without_retyping() {
        let directory = TestDirectory::new("stranded-pending");
        let agent = GenericTuiAgent {
            inner: FakeAgent::new(&["idle"]),
            tui: crate::unknown_harness::fake::FakeTui::new(),
        };
        let first = "please run the gate and report the commit back to me";
        let second = "and then write the handoff file for the coordinator";
        enqueue(directory.path(), first, Some("first")).unwrap();
        enqueue(directory.path(), second, Some("second")).unwrap();
        let options = || DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        };
        // Pass 1: the TUI drops every Enter. The prompt is stranded, never quarantined.
        agent.tui.state().drop_enters = 100;
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Pending, "{result:?}");
        assert!(
            result.quarantined.is_empty(),
            "never possibly_submitted: {result:?}"
        );
        assert!(result.delivered.is_empty());
        let blocked = result.blocked.expect("a blocked reason");
        assert!(
            crate::unknown_harness::is_stranded_prompt(&blocked),
            "{blocked}"
        );
        let document = read_private_json(&directory.path().join("inbox/first.json")).unwrap();
        assert_eq!(document["delivery_state"], "pending");
        assert!(document["stranded_at"].is_f64(), "{document}");
        assert_eq!(document["stranded_passes"], 1);
        assert_eq!(document["typed_as"], first);
        assert!(document.get("possibly_submitted").is_none(), "{document}");
        // The queue behind it waits rather than typing on top of it.
        let typed: Vec<String> = agent.tui.state().inputs.clone();
        assert_eq!(
            typed.iter().filter(|i| i.starts_with("paste:")).count(),
            1,
            "{typed:?}"
        );

        // Pass 2: still dropping Enters. Still pending, still never re-typed.
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Pending, "{result:?}");
        let document = read_private_json(&directory.path().join("inbox/first.json")).unwrap();
        assert_eq!(document["stranded_passes"], 2);

        // Pass 3: the TUI takes Enter again. The stranded prompt leaves with Enter alone, and the
        // queue head moves on to the next prompt.
        agent.tui.state().drop_enters = 0;
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["first", "second"], "{result:?}");
        assert!(result.quarantined.is_empty());
        let state = agent.tui.state();
        assert_eq!(state.submitted, vec![first.to_owned(), second.to_owned()]);
        let pastes: Vec<&String> = state
            .inputs
            .iter()
            .filter(|i| i.starts_with("paste:"))
            .collect();
        assert_eq!(
            pastes.len(),
            2,
            "the stranded prompt was never typed again: {pastes:?}"
        );
    }

    /// #884 pane-lock-held-on-unobserved-paste: a paste Claude never draws is reported stranded
    /// within the short in-lock stage, so the drain lets go of every lock in seconds, not after
    /// the five-minute late-paste window. The next pass submits the paste once it shows, with
    /// Enter alone, and never types it again.
    #[test]
    fn an_unobserved_paste_releases_the_locks_within_seconds_and_the_next_pass_submits_it() {
        let directory = TestDirectory::new("unobserved-paste");
        // A busy Claude: an empty composer on an idle pane is a paste that will never draw.
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().paste_visible_after_reads = u32::MAX;
        let fake = FakeAgent::with_screen(screen);
        let text = "the owner is waiting for this one";
        enqueue(directory.path(), text, Some("owner")).unwrap();
        let options = || DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        };
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Pending, "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert!(result.delivered.is_empty());
        // Only the submission runs under the pane's locks; waiting to take them is not holding.
        let held = fake.state.lock().expect("fake state").submit_spent.clone();
        assert!(
            matches!(held.as_slice(), [spent] if *spent <= Duration::from_secs(5)),
            "the locks were held for {held:?}"
        );
        let document = read_private_json(&directory.path().join("inbox/owner.json")).unwrap();
        assert_eq!(document["delivery_state"], "pending");
        assert!(document["stranded_at"].is_f64(), "{document}");
        assert!(document.get("possibly_submitted").is_none(), "{document}");

        // The paste shows up late. The next pass presses Enter on it and types nothing.
        fake.screen
            .as_ref()
            .unwrap()
            .state()
            .paste_visible_after_reads = 0;
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["owner"], "{result:?}");
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes, [text], "typed exactly once");
        assert_eq!(screen.queued, [text], "queued behind the running turn");
    }

    /// #884 item 4 (C): a paste that never showed in the whole late-paste window is
    /// lost, and it is never typed again. Below the bound the item stays pending
    /// without holding later inbox items; at the bound it is reported possibly
    /// submitted, still without a retype.
    #[test]
    fn a_lost_paste_is_never_retyped_and_later_items_still_deliver() {
        let directory = TestDirectory::new("lost-paste");
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        let first = "the prompt whose paste was lost";
        let second = "a later prompt in the same inbox";
        enqueue(directory.path(), first, Some("first")).unwrap();
        enqueue(directory.path(), second, Some("second")).unwrap();
        // An earlier pass typed `first` long ago; its paste never showed.
        let first_path = directory.path().join("inbox/first.json");
        let mut document = match read_private_json(&first_path).unwrap() {
            Value::Object(document) => document,
            other => panic!("queued prompt is not an object: {other}"),
        };
        document.insert("stranded_at".to_owned(), json!(unix_seconds() - 400.0));
        document.insert("typed_as".to_owned(), json!(first));
        atomic_json(&first_path, &Value::Object(document)).unwrap();
        let options = || DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        };
        let drain = |fake: &FakeAgent| {
            drain_with_runtime(
                fake,
                &target(),
                directory.path(),
                options(),
                &FakeRuntime::default(),
            )
            .unwrap()
        };

        // Pass 1: lost, stays pending, and the later item delivers in the same pass.
        let result = drain(&fake);
        assert_eq!(result.delivered, ["second"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        let document = read_private_json(&first_path).unwrap();
        assert_eq!(document["delivery_state"], "pending", "{document}");
        assert_eq!(document["stranded_passes"], 1, "{document}");
        assert!(document.get("possibly_submitted").is_none(), "{document}");
        assert_eq!(
            fake.screen.as_ref().unwrap().state().pastes,
            [second],
            "the lost prompt was never typed again"
        );

        // Pass 2: still below the bound, still pending, still never typed.
        let result = drain(&fake);
        assert!(result.quarantined.is_empty(), "{result:?}");
        let document = read_private_json(&first_path).unwrap();
        assert_eq!(document["stranded_passes"], 2, "{document}");

        // Pass 3: the bound. Possibly submitted at last, never retyped.
        let result = drain(&fake);
        assert_eq!(result.quarantined, ["first"], "{result:?}");
        assert!(
            directory.path().join("failed/first.json").is_file(),
            "the lost prompt is filed as possibly submitted"
        );
        assert_eq!(
            fake.screen.as_ref().unwrap().state().pastes,
            [second],
            "the lost prompt was never typed again"
        );
    }

    /// #884 item 4 (B): a prompt a busy Claude Code takes into its queued
    /// messages was delivered. The drain records it `queued`, never files it
    /// as possibly submitted.
    #[test]
    fn a_prompt_a_busy_claude_queues_is_delivered_and_marked_queued() {
        let directory = TestDirectory::new("busy-queued");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().queued.push("an earlier prompt".to_owned());
        screen.state().queued_hidden = true;
        let fake = FakeAgent::with_screen(screen);
        enqueue(directory.path(), "while you work", Some("midturn")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["midturn"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        let document = read_private_json(&directory.path().join("processed/midturn.json")).unwrap();
        assert_eq!(document["delivery_state"], "queued", "{document}");
        assert!(
            !directory.path().join("failed/midturn.json").exists(),
            "never filed as possibly submitted"
        );
    }

    /// #884 item 4 (D): on restart, an item a previous process may have typed
    /// whose paste still sits in the composer is flushed with a bare Enter —
    /// never retyped, never filed to failed/ unseen.
    #[test]
    fn a_restarted_drain_flushes_an_inflight_paste_still_in_the_composer() {
        let directory = TestDirectory::new("restart-flush");
        let text = "the prompt a stopped service left pasted";
        let screen = crate::submission::fake::FakeScreen::new("claude", false);
        screen.leave_draft(text);
        let fake = FakeAgent::with_screen(screen);
        enqueue(directory.path(), text, Some("restarted")).unwrap();
        // The previous process moved it to inflight and started its paste.
        let inbox_path = directory.path().join("inbox/restarted.json");
        let inflight_path = directory.path().join("inflight/restarted.json");
        fs::create_dir_all(directory.path().join("inflight")).unwrap();
        fs::rename(&inbox_path, &inflight_path).unwrap();
        let mut document = match read_private_json(&inflight_path).unwrap() {
            Value::Object(document) => document,
            other => panic!("queued prompt is not an object: {other}"),
        };
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
        document.insert("inflight_from".to_owned(), json!("inbox"));
        document.insert("possibly_submitted".to_owned(), json!(true));
        atomic_json(&inflight_path, &Value::Object(document)).unwrap();

        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["restarted"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert!(
            !directory.path().join("failed/restarted.json").exists(),
            "never filed as possibly submitted"
        );
        let screen = fake.screen.as_ref().unwrap().state();
        assert!(
            screen.pastes.is_empty(),
            "never retyped: {:?}",
            screen.pastes
        );
        assert_eq!(screen.keys, ["Enter"]);
        assert_eq!(screen.submitted, [text]);
    }

    /// #884 pane-lock-held-on-unobserved-paste: a sender cancelled before it typed anything (it
    /// gave up waiting behind another sender) left nothing in the pane, so its prompt stays
    /// pending and the next pass delivers it, never set aside as possibly submitted.
    #[test]
    fn a_delivery_cancelled_before_typing_stays_pending_and_is_retried() {
        let directory = TestDirectory::new("cancelled-before-typing");
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        fake.state.lock().expect("fake state").cancel_submit = true;
        enqueue(directory.path(), "retry me", Some("waiter")).unwrap();
        let options = || DrainOptions {
            ready_timeout: Duration::ZERO,
            ..DrainOptions::default()
        };
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Pending, "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert!(result.cancelled.is_empty(), "{result:?}");
        let document = read_private_json(&directory.path().join("inbox/waiter.json")).unwrap();
        assert_eq!(document["delivery_state"], "pending", "{document}");
        assert!(document.get("possibly_submitted").is_none(), "{document}");

        fake.state.lock().expect("fake state").cancel_submit = false;
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            options(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["waiter"], "{result:?}");
        assert_eq!(fake.screen.as_ref().unwrap().state().pastes, ["retry me"]);
    }

    #[test]
    fn composer_unreadable_stays_pending_with_its_reason_recorded() {
        let directory = TestDirectory::new("unreadable-pending");
        let screen = crate::submission::fake::FakeScreen::new("codex", true);
        {
            let mut state = screen.state();
            state.screen_override = Some("\u{1b}[0m   \n\n  \t \n".to_owned());
            state.probe = Some(crate::submission::ComposerProbe {
                working: true,
                interactive_ready: true,
                foreground_matches: true,
                scroll_offset_from_bottom: Some(0),
                harness_binary_replaced: false,
            });
        }
        let fake = FakeAgent::with_screen(screen);
        enqueue(directory.path(), "one prompt", Some("once")).unwrap();
        // max_attempts 1 leaves no re-probe budget in this drain.
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                max_attempts: 1,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        // Pending is the exit-75 outcome: safe to retry, never quarantined.
        assert_eq!(result.outcome, QueueOutcome::Pending);
        assert_eq!(result.pending, ["once"]);
        assert!(result.delivered.is_empty());
        assert!(result.quarantined.is_empty(), "never possibly_submitted");
        let blocked = result.blocked.expect("a blocked reason");
        assert!(
            crate::submission::is_composer_unreadable(&blocked),
            "{blocked}"
        );
        let document = read_private_json(&directory.path().join("inbox/once.json")).unwrap();
        assert_eq!(document["delivery_state"], "pending");
        let detail = document["delivery_error"].as_str().unwrap();
        assert!(
            crate::submission::is_composer_unreadable(detail),
            "{detail}"
        );
        assert!(detail.contains("ansi_blank=true"), "{detail}");
        assert!(detail.contains("scroll_offset_from_bottom=0"), "{detail}");
        assert!(document.get("possibly_submitted").is_none(), "{document}");
        // Status shows the pending count and the unreadable reason.
        let status = status(&fake, &target(), directory.path()).unwrap();
        assert_eq!(status.pending, ["once"]);
        assert_eq!(status.composer_unreadable.len(), 1);
        assert_eq!(status.composer_unreadable[0].message_id, "once");
        assert!(
            status.composer_unreadable[0]
                .delivery_error
                .contains("composer_unreadable"),
            "{}",
            status.composer_unreadable[0].delivery_error
        );
        // Nothing was typed into the blank grid.
        let screen = fake.screen.as_ref().expect("fake screen");
        assert!(screen.state().pastes.is_empty());
        assert!(screen.state().keys.is_empty());
    }

    #[test]
    fn drain_reprobes_an_unreadable_composer_and_delivers_once_it_recovers() {
        let directory = TestDirectory::new("unreadable-recovers");
        let agent = RecoveringAgent {
            inner: FakeAgent::new(&["idle"]),
            submit_calls: AtomicU64::new(0),
        };
        enqueue(directory.path(), "one prompt", Some("once")).unwrap();
        let runtime = FakeRuntime::default();
        let result = drain_with_runtime(
            &agent,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(result.delivered, ["once"]);
        assert!(result.quarantined.is_empty());
        assert_eq!(agent.submit_calls.load(AtomicOrdering::SeqCst), 2);
        // The first bounded backoff (15 s) ran before the recovering probe.
        assert!(runtime.monotonic() >= COMPOSER_RETRY_DELAYS[0]);
        // Exactly once: processed once, gone from the inbox, never failed.
        assert!(directory.path().join("processed/once.json").exists());
        assert!(!directory.path().join("inbox/once.json").exists());
        assert!(!directory.path().join("failed/once.json").exists());
    }

    #[test]
    fn a_working_muse_waits_unless_the_client_verifies_muse_followups() {
        // #505 agentctl-muse-followup: a raw Herdr client would fall back to the native prompt,
        // with no empty-editor proof, so it never types into a working Muse, even one whose
        // screen shows an empty editor below a running turn.
        let directory = TestDirectory::new("while-working-muse-raw");
        let fake = FakeAgent::new(&["working"]);
        {
            let mut state = fake.state.lock().unwrap();
            state.visible = Some(
                "◇ Thinking (3s · esc to interrupt)\n────────\n❯\n────────\n\
                 model · xhigh · /work · Launch overrides\n"
                    .to_owned(),
            );
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.agent = Some("muse".to_owned());
            info.session_agent = Some("muse".to_owned());
        }
        assert_eq!(
            crate::harness_tui::followup_tui(Some("muse"))
                .unwrap()
                .classify(fake.state.lock().unwrap().visible.as_deref().unwrap())
                .state,
            crate::harness_tui::State::Working
        );
        let mut target = target();
        target.expected_agent = Some("muse".to_owned());
        target.session_agent = Some("muse".to_owned());
        enqueue(directory.path(), "one prompt", Some("once")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(result.delivered.is_empty());
        assert_eq!(result.pending, ["once"]);
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn a_working_muse_takes_a_follow_up_from_a_verifying_direct_client() {
        // #697 send-muse-while-working: the record-free direct-pane clients
        // (HerdrClient, TmuxBackend) verify Muse follow-ups, so a busy adopted
        // Muse whose screen shows a running turn over an empty editor is typed
        // into instead of waiting out the ready timeout.
        let directory = TestDirectory::new("while-working-muse-direct");
        let fake = FakeAgent::new(&["working", "working", "working", "working"]);
        {
            let mut state = fake.state.lock().unwrap();
            state.verify_muse = true;
            state.visible = Some(
                "◇ Thinking (3s · esc to interrupt)\n────────\n❯\n────────\n\
                 model · xhigh · /work · Launch overrides\n"
                    .to_owned(),
            );
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.agent = Some("muse".to_owned());
            info.session_agent = Some("muse".to_owned());
        }
        let mut target = target();
        target.expected_agent = Some("muse".to_owned());
        target.session_agent = Some("muse".to_owned());
        enqueue(directory.path(), "one prompt", Some("once")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["once"]);
        assert!(!fake.runs().is_empty());
    }

    #[test]
    fn herdr_093_unknown_other_harness_never_uses_codex_readiness() {
        let directory = TestDirectory::new("herdr093-other");
        let fake = FakeAgent::new(&["unknown"]);
        {
            let mut state = fake.state.lock().unwrap();
            state.codex_ready = true;
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let mut target = target();
        target.expected_agent = Some("claude".to_owned());
        target.session_agent = Some("claude".to_owned());
        enqueue(directory.path(), "one prompt", Some("once")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(result.delivered.is_empty());
        assert!(fake.runs().is_empty());
        assert_eq!(fake.state.lock().unwrap().readiness_checks, 0);
    }

    #[test]
    fn session_resolution_refuses_ambiguity_and_contradictory_exact_pane() {
        let fake = FakeAgent::new(&["idle"]);
        let empty = Target {
            pane_id: Some(String::new()),
            ..Target::default()
        };
        let error = resolve_target(&fake, &empty).unwrap_err();
        assert!(error.to_string().contains("target needs"));

        let ambiguous = FakeAgent::with_duplicate_session();
        let error = resolve_target(&ambiguous, &target()).unwrap_err();
        assert!(error.to_string().contains("found 2"));

        let mut contradiction = target();
        contradiction.pane_id = Some("w1:p9".to_owned());
        let error = resolve_target(&fake, &contradiction).unwrap_err();
        assert!(error.to_string().contains("expected exact pane"));
    }

    #[test]
    fn session_resolution_uses_foreground_argv_when_no_session_is_reported() {
        // #947: a resumed Muse reports no session; its foreground argv
        // (`muse ... resume S`) is the only place the session is named.
        let fake = FakeAgent::new(&["idle"]);
        {
            let mut state = fake.state.lock().unwrap();
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.agent = Some("muse".to_owned());
            info.session_agent = None;
            info.session_value = None;
            state
                .foreground_sessions
                .insert("w1:p1".to_owned(), "session-1".to_owned());
        }
        let mut wanted = target();
        wanted.session_agent = Some("muse".to_owned());
        wanted.expected_agent = Some("muse".to_owned());
        assert_eq!(resolve_target(&fake, &wanted).unwrap().pane_id, "w1:p1");
        // A different resumed session still finds no pane.
        wanted.session_value = Some("other".to_owned());
        let error = resolve_target(&fake, &wanted).unwrap_err();
        assert!(error.to_string().contains("found 0"), "{error}");
        // A reported session stays authoritative over the argv-derived one.
        {
            let mut state = fake.state.lock().unwrap();
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.session_agent = Some("muse".to_owned());
            info.session_value = Some("reported".to_owned());
        }
        wanted.session_value = Some("session-1".to_owned());
        let error = resolve_target(&fake, &wanted).unwrap_err();
        assert!(error.to_string().contains("found 0"), "{error}");
    }

    #[test]
    fn deleted_pane_cwd_matches_only_its_recorded_directory() {
        // #2342 agentctl-deleted-cwd-pane-identity: the kernel suffix is
        // one exact, directional spelling, never a general comparison.
        fn resolve(
            fake: &FakeAgent,
            reported: &str,
            recorded: &Path,
        ) -> AgentResult<AgentPaneInfo> {
            fake.state
                .lock()
                .unwrap()
                .infos
                .get_mut("w1:p1")
                .unwrap()
                .cwd = reported.to_owned();
            let mut wanted = target();
            wanted.expected_cwd = Some(recorded.to_path_buf());
            resolve_target(fake, &wanted)
        }
        fn refusal(fake: &FakeAgent, reported: &str, recorded: &Path) -> String {
            resolve(fake, reported, recorded).unwrap_err().to_string()
        }

        let directory = TestDirectory::new("deleted-cwd");
        let base = fs::canonicalize(directory.path()).unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let work = base.join("work");
        fs::create_dir(&work).unwrap();
        fs::remove_dir(&work).unwrap();
        let deleted = format!("{} (deleted)", work.display());
        assert_eq!(resolve(&fake, &deleted, &work).unwrap().cwd, deleted);
        // Recreating the directory does not move the live process into it.
        fs::create_dir(&work).unwrap();
        assert_eq!(resolve(&fake, &deleted, &work).unwrap().cwd, deleted);
        assert!(refusal(
            &fake,
            &format!("{} (deleted)", base.join("other").display()),
            &work
        )
        .contains("cwd is"));

        let literal = PathBuf::from(&deleted);
        fs::create_dir(&literal).unwrap();
        assert!(refusal(&fake, &deleted, &work).contains("cwd is"));
        assert_eq!(resolve(&fake, &deleted, &literal).unwrap().cwd, deleted);
        let double = format!("{deleted} (deleted)");
        assert!(refusal(&fake, &double, &work).contains("cwd is"));
        fs::remove_dir(&literal).unwrap();
        // One level is stripped, so a deleted literal directory still matches.
        assert_eq!(resolve(&fake, &double, &literal).unwrap().cwd, double);
        symlink(base.join("missing-target"), &literal).unwrap();
        assert!(refusal(&fake, &deleted, &work).contains("cwd is"));
        fs::remove_file(&literal).unwrap();

        let plain = base.join("plain");
        fs::write(&plain, "not a directory\n").unwrap();
        let child = plain.join("child");
        // Only not-found proves the suffixed path absent; ENOTDIR fails closed.
        assert!(
            refusal(&fake, &format!("{} (deleted)", child.display()), &child).contains("cwd is")
        );
        assert!(refusal(&fake, &format!("{deleted} "), &work).contains("cwd is"));
        assert!(refusal(&fake, " (deleted)", Path::new(".")).contains("cwd is"));

        fs::remove_dir(&work).unwrap();
        fake.state
            .lock()
            .unwrap()
            .infos
            .get_mut("w1:p1")
            .unwrap()
            .cwd = deleted.clone();
        let mut wanted = target();
        wanted.expected_cwd = Some(work.clone());
        wanted.expected_workspace = Some("other".to_owned());
        assert!(resolve_target(&fake, &wanted)
            .unwrap_err()
            .to_string()
            .contains("workspace is"));
        fake.state
            .lock()
            .unwrap()
            .infos
            .get_mut("w1:p1")
            .unwrap()
            .agent = Some("claude".to_owned());
        assert!(refusal(&fake, &deleted, &work).contains("agent is"));
        {
            let mut state = fake.state.lock().unwrap();
            let info = state.infos.get_mut("w1:p1").unwrap();
            info.agent = Some("codex".to_owned());
            info.session_value = Some("other".to_owned());
        }
        assert!(refusal(&fake, &deleted, &work).contains("found 0"));
    }

    /// A runtime that keeps `FakeRuntime`'s clock and notes each prompt reported printed, with
    /// how many prompts the queue at `queue` had in `inflight` and `processed` at that moment.
    #[derive(Default)]
    struct PrintNotingRuntime {
        clock: FakeRuntime,
        printed: Mutex<Vec<String>>,
        queue: Option<PathBuf>,
        queue_when_printed: Mutex<Vec<(usize, usize)>>,
    }

    impl AgentRuntime for PrintNotingRuntime {
        fn monotonic(&self) -> Duration {
            self.clock.monotonic()
        }

        fn sleep(&self, duration: Duration) {
            self.clock.sleep(duration);
        }

        fn prompt_printed(&self, message_id: &str) {
            self.printed
                .lock()
                .expect("printed prompts")
                .push(message_id.to_owned());
            if let Some(queue) = &self.queue {
                let count = |name: &str| json_paths(&queue.join(name)).expect("queue files").len();
                self.queue_when_printed
                    .lock()
                    .expect("queue counts")
                    .push((count("inflight"), count("processed")));
            }
        }
    }

    #[test]
    fn a_prompt_too_large_to_type_is_refused_and_a_long_one_warned_about() {
        // #705 oversized-prompt: one Herdr call cannot carry an argument over 128 KiB, so
        // agentctl refuses over 120 KiB before queueing, and warns over 16 KiB, where every
        // harness shows the paste collapsed. Sizes are UTF-8 bytes.
        assert_eq!(prompt_size_check("short"), Ok(None));
        assert_eq!(prompt_size_check(&"x".repeat(LARGE_PROMPT_BYTES)), Ok(None));
        let warning = prompt_size_check(&"x".repeat(LARGE_PROMPT_BYTES + 1))
            .unwrap()
            .expect("warned");
        assert!(warning.starts_with("the prompt is 17 KiB;"), "{warning}");
        assert!(warning.contains("names the file"), "{warning}");
        assert!(prompt_size_check(&"x".repeat(MAX_TYPED_PROMPT_BYTES))
            .unwrap()
            .is_some());
        let refusal = prompt_size_check(&"x".repeat(MAX_TYPED_PROMPT_BYTES + 1)).unwrap_err();
        assert!(
            refusal.starts_with("the prompt is 122881 bytes, over the 122880-byte limit"),
            "{refusal}"
        );
        assert!(refusal.contains("nothing was queued"), "{refusal}");
        // Bytes, not characters: 41,000 three-byte characters are 123,000 bytes.
        assert!(prompt_size_check(&"€".repeat(41_000)).is_err());
    }

    #[test]
    fn an_unconfirmed_submission_counts_as_printed_only_when_the_working_wait_proves_it() {
        // #700 chat-receipt-idle-muse: an idle Muse takes an unconfirmed submission whose
        // `working` wait reads the prompt off the screen, so the drain reports it printed and a
        // chat request earns its receipt. A wait on Herdr's lifecycle state alone stays unproven.
        for proves in [true, false] {
            let directory = TestDirectory::new(&format!("working-proves-{proves}"));
            let fake = FakeAgent::new(&["idle"]);
            fake.state.lock().unwrap().working_proves_printed = proves;
            let runtime = PrintNotingRuntime::default();
            enqueue(directory.path(), "an owner request", Some("chat-proof")).unwrap();
            let result = drain_with_runtime(
                &fake,
                &target(),
                directory.path(),
                DrainOptions::default(),
                &runtime,
            )
            .unwrap();
            assert_eq!(result.delivered, ["chat-proof"], "{proves}: {result:?}");
            let printed = runtime.printed.lock().unwrap().clone();
            if proves {
                assert_eq!(printed, ["chat-proof"]);
            } else {
                assert!(printed.is_empty(), "{printed:?}");
            }
            // #2615 chat-receipt-reaction-missing: the processed record
            // itself carries the proof, or its absence, for a reader that
            // was not this drainer. This delivery drew no paste label and
            // no transcript proof, as an idle Muse delivery does not.
            let record =
                read_private_json(&directory.path().join("processed/chat-proof.json")).unwrap();
            assert!(record.get("paste_label").is_none(), "{record}");
            assert_eq!(
                record.get("verified_submission"),
                proves.then_some(&json!(true)),
                "{record}"
            );
            assert_eq!(verified_submission(directory.path(), "chat-proof"), proves);
        }
    }

    #[test]
    fn only_a_processed_record_with_proof_is_a_verified_submission() {
        // #2615 chat-receipt-reaction-missing: the new stamp and the two
        // proof fields older drainers already wrote count, in
        // `processed/` only; `Processed` alone, an empty or false field,
        // another phase, and another message's record prove nothing.
        let directory = TestDirectory::new("verified-submission");
        let root = directory.path();
        let file = |phase: &str, id: &str, fields: Value| {
            enqueue(root, "a prompt", Some(id)).unwrap();
            let queued = root.join(format!("inbox/{id}.json"));
            let mut document = load_message(&queued).unwrap();
            document.extend(fields.as_object().expect("fields").clone());
            atomic_json(&queued, &Value::Object(document)).unwrap();
            if phase != "inbox" {
                let destination = root.join(phase);
                fs::create_dir_all(&destination).unwrap();
                fs::rename(&queued, destination.join(format!("{id}.json"))).unwrap();
            }
        };
        file("processed", "stamped", json!({"verified_submission": true}));
        file(
            "processed",
            "transcript",
            json!({"transcript_proof": "accepted"}),
        );
        file(
            "processed",
            "label",
            json!({"paste_label": "[Pastedtext#3+4lines]"}),
        );
        file(
            "processed",
            "headless-started",
            json!({"started_at": 1.0, "confirmed_at": 1.0, "harness_input_id": "input-1"}),
        );
        file(
            "processed",
            "headless-recovered",
            json!({"confirmed_at": 1.0, "recovered": "transcript"}),
        );
        file("processed", "bare", json!({"confirmed_at": 1.0}));
        file(
            "processed",
            "empty",
            json!({"verified_submission": false, "transcript_proof": "", "paste_label": ""}),
        );
        file(
            "inbox",
            "stranded",
            json!({"verified_submission": true, "stranded_at": 1.0}),
        );
        file("failed", "failed", json!({"verified_submission": true}));
        file(
            "cancelled",
            "set-aside",
            json!({"verified_submission": true}),
        );
        file(
            "processed",
            "other",
            json!({"id": "stamped", "verified_submission": true}),
        );
        for (id, expected) in [
            ("stamped", true),
            ("transcript", true),
            ("label", true),
            ("headless-started", true),
            ("headless-recovered", true),
            ("bare", false),
            ("empty", false),
            ("stranded", false),
            ("failed", false),
            ("set-aside", false),
            ("other", false),
            ("absent", false),
            ("../stamped", false),
        ] {
            assert_eq!(verified_submission(root, id), expected, "{id}");
        }
    }

    #[test]
    fn a_drain_notes_a_prompt_only_when_the_pane_printed_it_after_the_submission_key() {
        let directory = TestDirectory::new("printed");
        let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("codex", false));
        let runtime = PrintNotingRuntime {
            queue: Some(directory.path().to_owned()),
            ..PrintNotingRuntime::default()
        };
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "print me",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            *runtime.printed.lock().expect("printed prompts"),
            [result.message_id]
        );
        // The note comes while the prompt is still in flight, before the queue records it as
        // processed, so a stop between the two does not lose it.
        assert_eq!(
            *runtime.queue_when_printed.lock().expect("queue counts"),
            [(1, 0)]
        );
        assert_eq!(
            json_paths(&directory.path().join("processed"))
                .unwrap()
                .len(),
            1
        );

        // Without a screen to read, only the working state confirms the delivery.
        let directory = TestDirectory::new("unprinted");
        let fake = FakeAgent::new(&["idle"]);
        let runtime = PrintNotingRuntime::default();
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "trust me",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.delivered, [result.message_id]);
        assert!(runtime.printed.lock().expect("printed prompts").is_empty());
    }

    #[test]
    fn a_drain_notes_a_prompt_the_agent_queued_behind_another_without_printing_it() {
        // A busy Claude already shows its running-turn marker and its queued-message marker for
        // an earlier prompt, and shows nothing of a prompt queued behind it, so the submission
        // has no printed evidence. The prompt still verifiably left the checked composer.
        let directory = TestDirectory::new("queued-unprinted");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().queued.push("an earlier prompt".to_owned());
        screen.state().queued_hidden = true;
        let fake = FakeAgent::with_screen(screen);
        let runtime = PrintNotingRuntime::default();
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "queued behind it",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.delivered, std::slice::from_ref(&result.message_id));
        assert_eq!(
            *runtime.printed.lock().expect("noted prompts"),
            [result.message_id]
        );
    }

    #[test]
    fn multiline_busy_then_idle_is_atomic_and_confirmed() {
        let directory = TestDirectory::new("multiline");
        let fake = FakeAgent::new(&["working", "working", "idle"]);
        let runtime = FakeRuntime::default();
        let text = "first line\nsecond line\nthird line";
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            text,
            DrainOptions {
                ready_timeout: Duration::from_secs(1),
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap();
        assert_eq!(fake.runs(), [text]);
        assert_eq!(
            fake.waits(),
            [("w1:p1".to_owned(), "working".to_owned(), 30_000)]
        );
        assert_eq!(result.delivered, [result.message_id]);
    }

    #[test]
    fn queue_delivers_through_a_dropped_submit_key_without_a_working_wait() {
        let directory = TestDirectory::new("dropped-key");
        let screen = crate::submission::fake::FakeScreen::new("codex", false);
        screen.state().drop_keys = 2;
        let fake = FakeAgent::with_screen(screen);
        let runtime = FakeRuntime::default();
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "survive a dropped key",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(result.delivered, [result.message_id]);
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes, ["survive a dropped key"]);
        assert_eq!(screen.keys, ["Enter", "Enter", "Enter"]);
        assert_eq!(screen.submitted, ["survive a dropped key"]);
        drop(screen);
        assert!(
            fake.runs().is_empty(),
            "the unverified primitive must not be used"
        );
        assert!(
            fake.waits().is_empty(),
            "screen proof replaces the working wait"
        );
    }

    /// #731 agentctl-paste-tail-flush: a burst of five multi-line messages
    /// to one pane arrives intact and in order, each typed once, with the
    /// burst pace (editor taken + minimum gap) between deliveries.
    #[test]
    fn a_burst_of_five_multiline_messages_arrives_intact_in_order() {
        let directory = TestDirectory::new("burst-five");
        prepare(directory.path()).unwrap();
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        {
            let mut state = fake.state.lock().expect("fake state");
            let info = state.infos.get_mut("w1:p1").expect("pane info");
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let target = Target {
            session_agent: Some("claude".to_owned()),
            expected_agent: Some("claude".to_owned()),
            ..target()
        };
        let mut texts = Vec::new();
        for n in 1..=5 {
            let text = format!(
                "[from lane-{n} via agentctl · reply: agentctl send lane-{n}]\nmessage {n} first line\nmessage {n} second line needs disposition"
            );
            texts.push(text.clone());
            let entry = json!({"id": format!("burst-{n}"), "text": text,
                               "queued_at": n, "delivery_attempts": 0});
            fs::write(
                directory.path().join(format!("inbox/burst-{n}.json")),
                serde_json::to_string(&entry).unwrap(),
            )
            .unwrap();
        }
        let runtime = FakeRuntime::default();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            ["burst-1", "burst-2", "burst-3", "burst-4", "burst-5"]
        );
        let screen = fake.screen.as_ref().unwrap().state();
        // The first starts a turn; the rest queue behind it, each intact.
        assert_eq!(screen.submitted, texts[..1], "first intact");
        assert_eq!(screen.queued, texts[1..], "rest intact and in order");
        // The pace waited at least the minimum gap between deliveries.
        assert!(
            runtime.millis.load(AtomicOrdering::SeqCst) >= (4 * BURST_MIN_GAP.as_millis()) as u64,
            "paced: {}ms",
            runtime.millis.load(AtomicOrdering::SeqCst)
        );
    }

    /// #720 agentctl-muse-stale-draft: a paste Claude Code never took, quarantined when its
    /// deadline passed with it still in the composer, is submitted by the next delivery, which
    /// tells it for agentctl's own by the numbered placeholder recorded when it was typed.
    #[test]
    fn a_paste_claude_left_unsent_past_its_deadline_is_submitted_by_the_next_delivery() {
        let directory = TestDirectory::new("claude-stale-paste");
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        {
            let mut state = fake.state.lock().expect("fake state");
            let info = state.infos.get_mut("w1:p1").expect("pane info");
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let target = Target {
            session_agent: Some("claude".to_owned()),
            expected_agent: Some("claude".to_owned()),
            ..target()
        };
        let screen = || fake.screen.as_ref().unwrap().state();
        screen().drop_submit_keys = true;
        let lane =
            "[from lane-a via agentctl · reply: agentctl send lane-a]\none\ntwo\nthree\nfour";
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            lane,
            DrainOptions::default(),
            &runtime,
        )
        .unwrap_err();
        assert!(error.to_string().contains("NOT submitted"), "{error}");
        assert!(error.to_string().contains("stranded_prompt:"), "{error}");
        // Stranded, not possibly-submitted: it stays pending, never failed.
        assert!(json_paths(&directory.path().join("failed"))
            .expect("failed records")
            .is_empty());
        assert!(screen().composer.contains("four"), "left in the composer");

        screen().drop_submit_keys = false;
        screen().keys.clear();
        let owner = "[from Ada via slack #team · sent: 2026.11.01:06:21 EST · reply: <r3>]\nhi";
        // The paste is submitted and starts a turn; this drain did not opt in to typing into a
        // working Claude Code, so the owner's prompt waits, untyped.
        let result = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            owner,
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        // The stranded lane paste is flushed with one Enter, and the
        // owner's prompt is typed behind the turn it started.
        assert_eq!(result.delivered.len(), 2);
        assert_eq!(screen().keys, ["Enter", "Enter"]);
        assert_eq!(screen().submitted, [lane]);
        assert_eq!(screen().queued, [owner]);
    }

    /// #804 live finding (coordinator pane): a drain that opted in to
    /// deliver-while-working recovers an agentctl draft, which starts a turn,
    /// and must still type the next prompt behind that turn. The pane did not
    /// read `working` when typing began, so the opt-in cannot be gated on the
    /// status sampled at that moment, or an always-working coordinator's mail
    /// parks forever.
    #[test]
    fn a_deliver_while_working_drain_queues_behind_the_turn_its_recovered_draft_started() {
        let directory = TestDirectory::new("claude-stale-paste-working-drain");
        let fake =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false));
        {
            let mut state = fake.state.lock().expect("fake state");
            let info = state.infos.get_mut("w1:p1").expect("pane info");
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let target = Target {
            session_agent: Some("claude".to_owned()),
            expected_agent: Some("claude".to_owned()),
            ..target()
        };
        let screen = || fake.screen.as_ref().unwrap().state();
        screen().drop_submit_keys = true;
        let lane =
            "[from lane-a via agentctl · reply: agentctl send lane-a]\none\ntwo\nthree\nfour";
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            lane,
            DrainOptions::default(),
            &runtime,
        )
        .unwrap_err();
        assert!(error.to_string().contains("NOT submitted"), "{error}");
        assert!(screen().composer.contains("four"), "left in the composer");

        screen().drop_submit_keys = false;
        screen().keys.clear();
        let owner = "[from Ada via slack #team · sent: 2026.11.01:06:21 EST · reply: <r3>]\nhi";
        // The draft is submitted and starts a turn; this drain opted in to
        // typing into a working Claude Code, so the owner's prompt is typed
        // and queued behind that turn instead of waiting for a later pass.
        let result = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            owner,
            DrainOptions {
                deliver_while_working: true,
                max_attempts: 1,
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(screen().submitted, [lane]);
        assert_eq!(screen().queued, [owner]);
    }

    /// An idle Codex reads `unknown`, never `staged`, and a composer holding a draft is not an
    /// idle Codex, so the readiness wait itself submits a draft agentctl typed.
    #[test]
    fn the_readiness_wait_submits_a_draft_agentctl_typed_that_an_idle_codex_holds() {
        use std::os::unix::fs::DirBuilderExt;
        let directory = TestDirectory::new("codex-stale-draft");
        let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("codex", false));
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "unknown".to_owned();
            state.codex_ready_from_screen = true;
        }
        let lane = "[from lane-a via agentctl · reply: agentctl send lane-a]\nbuild is green";
        // Quarantined when Codex never took its key; the prompt is still in the composer.
        let failed = directory.path().join("failed");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&failed)
            .unwrap();
        atomic_json(
            &failed.join("lane.json"),
            &json!({"id": "lane", "text": lane, "delivery_state": "failed",
                    "possibly_submitted": true, "inflight_at": 1.0}),
        )
        .unwrap();
        fake.screen.as_ref().unwrap().state().codex_instant_turns = true;
        fake.screen.as_ref().unwrap().leave_draft(lane);
        let owner = "[from Ada via slack #team · sent: 2026.11.01:06:21 EST · reply: <r3>]\nhi";
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            owner,
            DrainOptions {
                ready_timeout: Duration::from_secs(1),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, [result.message_id]);
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.submitted, [lane, owner]);
        assert_eq!(screen.keys, ["Enter", "Enter"]);
        drop(screen);
        let record = load_message(&failed.join("lane.json")).unwrap();
        assert!(record["draft_recovered_at"].is_number(), "{record:?}");
    }

    #[test]
    fn a_receipt_that_neither_printed_nor_settled_is_quarantined() {
        let directory = TestDirectory::new("unproven-receipt");
        let fake = FakeAgent::new(&["idle"]);
        fake.state.lock().expect("fake state").receipt =
            Some(crate::submission::SubmissionReceipt {
                key: "Enter",
                key_presses: 1,
                elapsed: Duration::from_millis(10),
                evidence: "the composer emptied".to_owned(),
                printed: false,
                settled: false,
                queued: false,
            });
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "a receipt proves nothing",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap_err();
        assert_eq!(
            error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{error}"
        );
        assert!(
            error.to_string().contains("neither printed nor settled"),
            "{error}"
        );
        assert_eq!(fake.runs(), ["a receipt proves nothing"]);
        assert_eq!(
            json_paths(&directory.path().join("failed")).unwrap().len(),
            1
        );
    }

    /// A plain fake pane with a terminal and a pinnable harness process (#1596).
    fn pinned_fake(pane: &str) -> FakeAgent {
        let fake = FakeAgent::with_pane(&["idle"], pane);
        let mut state = fake.state.lock().unwrap();
        state.infos.get_mut(pane).expect("pane info").terminal_id = Some(format!("term-{pane}"));
        state.process_pid = Some(300);
        drop(state);
        fake
    }

    fn printed_receipt() -> crate::submission::SubmissionReceipt {
        crate::submission::SubmissionReceipt {
            key: "Enter",
            key_presses: 1,
            elapsed: Duration::from_millis(10),
            evidence: "prompt text appeared above the composer".to_owned(),
            printed: true,
            settled: true,
            queued: false,
        }
    }

    fn plain_drain(fake: &FakeAgent, target: &Target, root: &Path) -> QueueResult {
        drain_with_runtime(
            fake,
            target,
            root,
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap()
    }

    #[test]
    fn a_plain_drain_whose_process_is_swapped_at_the_write_is_quarantined() {
        // #1596 readback-composer-raw-clients, Gap 2: the pane, terminal, and session
        // stay, only the harness process changes just before the write. Neither a
        // printed receipt nor a working transition from the replacement reports the
        // prompt delivered, and the copy now above the composer cannot rescue it.
        let text = "a prompt for the pinned process only";
        for (label, receipt) in [("printed", true), ("unconfirmed", false)] {
            let pane = format!("w1:p-1596-{label}");
            let directory = TestDirectory::new(&format!("plain-swap-{label}"));
            let fake = pinned_fake(&pane);
            {
                let mut state = fake.state.lock().unwrap();
                state.process_pid_on_submit = Some(999);
                state.visible = Some("• Earlier answer.\n» \n  ? for shortcuts\n".to_owned());
                state.visible_on_submit = Some(format!(
                    "• Earlier answer.\n› {text}\n» \n  ? for shortcuts\n"
                ));
                if receipt {
                    state.receipt = Some(printed_receipt());
                }
            }
            enqueue(directory.path(), text, Some("swapped")).unwrap();
            let result = plain_drain(&fake, &target_for(&pane), directory.path());
            assert_eq!(result.quarantined, ["swapped"], "{label}: {result:?}");
            assert!(result.delivered.is_empty(), "{label}: {result:?}");
            assert_eq!(
                fake.runs(),
                [text],
                "{label}: one wrong write, never a retry"
            );
            assert!(
                !directory.path().join("processed/swapped.json").exists(),
                "{label}"
            );
            let record = read_private_json(&directory.path().join("failed/swapped.json")).unwrap();
            assert_eq!(record["possibly_submitted"], true, "{label}: {record}");
            let detail = record["delivery_error"].as_str().unwrap_or_default();
            assert!(detail.contains("recipient changed"), "{label}: {detail}");
            assert!(
                detail.contains("pinned harness process"),
                "{label}: {detail}"
            );
            // The change is durable, and distinct from a probable misroute: the
            // prompt may have reached the original program before the swap, so
            // its reach is unproven, never proven-not.
            assert_eq!(record["recipient_changed"], true, "{label}: {record}");
            assert!(
                record.get("probable_misroute").is_none(),
                "{label}: {record}"
            );
            assert_eq!(record["reached_target"], "unproven", "{label}: {record}");
            // A second drain still finds the copy above the replacement's
            // composer. That pane-level sighting must not reclassify the
            // filing as verified delivery to the intended program.
            let again = plain_drain(&fake, &target_for(&pane), directory.path());
            assert!(again.delivered.is_empty(), "{label}: {again:?}");
            assert_eq!(fake.runs(), [text], "{label}: never typed again");
            assert!(
                directory.path().join("failed/swapped.json").is_file(),
                "{label}"
            );
            assert!(
                !directory.path().join("processed/swapped.json").exists(),
                "{label}"
            );
            let record = read_private_json(&directory.path().join("failed/swapped.json")).unwrap();
            assert!(
                record.get("verified_submission").is_none(),
                "{label}: {record}"
            );
        }
    }

    #[test]
    fn a_plain_batch_stranded_into_a_replacement_is_quarantined_never_flushed() {
        // #1596 review: a combined prompt whose paste the pane never draws is
        // a not-staged outcome that began typing, so the claim-time pin's
        // post-check must run for a batch exactly as for one prompt. Otherwise
        // every member stays pending as stranded and a later drain, pinning
        // the replacement now in the pane, flushes the paste into it.
        let pane = "w1:p-1596-batch-stranded";
        let directory = TestDirectory::new("plain-batch-stranded");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().paste_visible_after_reads = u32::MAX;
        let fake = FakeAgent::with_screen(screen).on_pane(pane);
        {
            let mut state = fake.state.lock().unwrap();
            state.states.clear();
            state.last_state = "working".to_owned();
            state.process_pid = Some(300);
            state.process_pid_on_submit = Some(999);
            let info = state.infos.get_mut(pane).expect("pane info");
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
            info.terminal_id = Some(format!("term-{pane}"));
        }
        let target = Target {
            session_agent: Some("claude".to_owned()),
            expected_agent: Some("claude".to_owned()),
            ..target_for(pane)
        };
        enqueue(
            directory.path(),
            "[from a via agentctl] first batched note",
            Some("batch-a"),
        )
        .unwrap();
        enqueue(
            directory.path(),
            "[from b via agentctl] second batched note",
            Some("batch-b"),
        )
        .unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.quarantined, ["batch-a", "batch-b"], "{result:?}");
        assert!(result.delivered.is_empty(), "{result:?}");
        assert!(result.pending.is_empty(), "{result:?}");
        for id in ["batch-a", "batch-b"] {
            let record =
                read_private_json(&directory.path().join(format!("failed/{id}.json"))).unwrap();
            assert_eq!(record["recipient_changed"], true, "{id}: {record}");
            assert!(record.get("probable_misroute").is_none(), "{id}: {record}");
            assert_eq!(record["reached_target"], "unproven", "{id}: {record}");
            assert!(record.get("stranded_at").is_none(), "{id}: {record}");
        }
        let (pastes, keys) = {
            let state = fake.screen.as_ref().unwrap().state();
            (state.pastes.clone(), state.keys.clone())
        };
        assert_eq!(pastes.len(), 1, "one combined paste: {pastes:?}");
        assert!(pastes[0].starts_with("2 queued messages:"), "{pastes:?}");
        // The paste draws late, in the replacement's composer. No member is
        // pending to flush, so the next drain presses no key on it.
        fake.screen
            .as_ref()
            .unwrap()
            .state()
            .paste_visible_after_reads = 0;
        let again = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(again.delivered.is_empty(), "{again:?}");
        let state = fake.screen.as_ref().unwrap().state();
        assert_eq!(state.pastes, pastes);
        assert_eq!(state.keys, keys, "the stranded paste was never flushed");
    }

    #[test]
    fn a_plain_swap_before_the_write_stays_pending_with_no_write() {
        // #1596: the process is replaced as soon as it is pinned, so the exact-pane
        // recheck just before submission refuses before anything is typed.
        let pane = "w1:p-1596-pre-write";
        let directory = TestDirectory::new("plain-pre-write");
        let fake = pinned_fake(pane);
        fake.state.lock().unwrap().swap_process_after_pin = true;
        enqueue(
            directory.path(),
            "never typed into a replacement",
            Some("held"),
        )
        .unwrap();
        let result = plain_drain(&fake, &target_for(pane), directory.path());
        assert_eq!(result.pending, ["held"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert!(fake.runs().is_empty(), "{:?}", fake.runs());
        assert!(directory.path().join("inbox/held.json").is_file());
        assert!(
            result
                .blocked
                .as_deref()
                .is_some_and(|detail| detail.contains("recipient changed")),
            "{result:?}"
        );
    }

    #[test]
    fn a_plain_pin_anchors_by_process_then_session_and_refuses_neither() {
        // #1596: a process anchor allows the session a slash clear changes in the
        // same process; a session anchor refuses a changed session after the write;
        // a pane with neither anchor is never typed into.
        let pane = "w1:p-1596-clear";
        let directory = TestDirectory::new("plain-clear");
        let fake = pinned_fake(pane);
        {
            let mut state = fake.state.lock().unwrap();
            state.session_on_submit = Some("session-2".to_owned());
            state.receipt = Some(printed_receipt());
        }
        enqueue(directory.path(), "/clear", Some("clear")).unwrap();
        let result = plain_drain(&fake, &target_for(pane), directory.path());
        assert_eq!(result.delivered, ["clear"], "{result:?}");

        let pane = "w1:p-1596-session";
        let directory = TestDirectory::new("plain-session");
        let fake = pinned_fake(pane);
        {
            let mut state = fake.state.lock().unwrap();
            state.process_pid = None;
            state.session_on_submit = Some("session-2".to_owned());
            state.receipt = Some(printed_receipt());
        }
        enqueue(
            directory.path(),
            "for the reported session",
            Some("session"),
        )
        .unwrap();
        let result = plain_drain(&fake, &target_for(pane), directory.path());
        assert_eq!(result.quarantined, ["session"], "{result:?}");
        assert!(result.delivered.is_empty(), "{result:?}");
        assert_eq!(fake.runs(), ["for the reported session"]);

        let pane = "w1:p-1596-unanchored";
        let directory = TestDirectory::new("plain-unanchored");
        let fake = pinned_fake(pane);
        {
            let mut state = fake.state.lock().unwrap();
            state.process_pid = None;
            let info = state.infos.get_mut(pane).expect("pane info");
            info.session_agent = None;
            info.session_value = None;
        }
        enqueue(directory.path(), "no anchor, no typing", Some("unanchored")).unwrap();
        let target = Target {
            pane_id: Some(pane.to_owned()),
            ..Target::default()
        };
        let result = plain_drain(&fake, &target, directory.path());
        assert_eq!(result.pending, ["unanchored"], "{result:?}");
        assert!(fake.runs().is_empty(), "{:?}", fake.runs());
        assert!(
            result
                .blocked
                .as_deref()
                .is_some_and(|detail| detail.contains("pins no harness process")),
            "{result:?}"
        );
    }

    #[test]
    fn a_stale_recipient_change_left_pending_never_poisons_the_next_attempt() {
        // #1596 review: a requeue now drops `recipient_changed`, but an older
        // one could leave it on a pending item. Each claim barrier must drop it
        // again, or this attempt's ordinary failure loses its later screen
        // rescue and its confirmed record never vouches for a draft or paste.
        let stale_pending = |root: &Path, id: &str, text: &str| {
            enqueue(root, text, Some(id)).unwrap();
            let queued = root.join(format!("inbox/{id}.json"));
            let mut document = load_message(&queued).unwrap();
            document.insert("recipient_changed".to_owned(), Value::Bool(true));
            document.insert("requeued_at".to_owned(), json!(1.0));
            document.insert("requeues".to_owned(), json!(1));
            atomic_json(&queued, &Value::Object(document)).unwrap();
        };

        let pane = "w1:p-1596-stale-single";
        let directory = TestDirectory::new("plain-stale-single");
        let fake = pinned_fake(pane);
        fake.state.lock().unwrap().receipt = Some(printed_receipt());
        stale_pending(
            directory.path(),
            "stale-single",
            "a normal attempt after an older requeue",
        );
        let result = plain_drain(&fake, &target_for(pane), directory.path());
        assert_eq!(result.delivered, ["stale-single"], "{result:?}");
        assert_eq!(fake.runs(), ["a normal attempt after an older requeue"]);
        let record =
            read_private_json(&directory.path().join("processed/stale-single.json")).unwrap();
        assert!(record.get("recipient_changed").is_none(), "{record}");

        let directory = TestDirectory::new("plain-stale-batch");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        stale_pending(
            directory.path(),
            "stale-batch-a",
            "[from a via agentctl] first normal note",
        );
        stale_pending(
            directory.path(),
            "stale-batch-b",
            "[from b via agentctl] second normal note",
        );
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            ["stale-batch-a", "stale-batch-b"],
            "{result:?}"
        );
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(
            screen.pastes.len(),
            1,
            "one combined paste: {:?}",
            screen.pastes
        );
        assert!(
            screen.pastes[0].starts_with("2 queued messages:"),
            "{:?}",
            screen.pastes
        );
        drop(screen);
        for id in ["stale-batch-a", "stale-batch-b"] {
            let record =
                read_private_json(&directory.path().join(format!("processed/{id}.json"))).unwrap();
            assert!(record.get("recipient_changed").is_none(), "{id}: {record}");
        }
    }

    #[test]
    fn queue_keeps_a_prompt_pending_when_nothing_was_typed() {
        let directory = TestDirectory::new("not-staged");
        let screen = crate::submission::fake::FakeScreen::new("codex", false);
        screen.state().composer = "an operator's draft".to_owned();
        let fake = FakeAgent::with_screen(screen);
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "wait your turn",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(error.to_string().contains("refusing to append"), "{error}");
        let pending = json_paths(&directory.path().join("inbox")).unwrap();
        assert_eq!(pending.len(), 1);
        let document = read_json(&pending[0]).unwrap();
        assert_eq!(document["delivery_state"], "pending");
        assert!(document.get("possibly_submitted").is_none(), "{document}");
        assert!(document.get("inflight_at").is_none(), "{document}");
        assert!(json_paths(&directory.path().join("inflight"))
            .unwrap()
            .is_empty());
        assert!(json_paths(&directory.path().join("failed"))
            .unwrap_or_default()
            .is_empty());
        assert!(fake.screen.as_ref().unwrap().state().pastes.is_empty());

        fake.screen.as_ref().unwrap().state().composer.clear();
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            fake.screen.as_ref().unwrap().state().submitted,
            ["wait your turn"]
        );
    }

    #[test]
    fn queue_keeps_a_prompt_left_staged_pending_not_possibly_submitted() {
        let directory = TestDirectory::new("left-staged");
        let screen = crate::submission::fake::FakeScreen::new("codex", false);
        screen.state().drop_keys = u32::MAX;
        let fake = FakeAgent::with_screen(screen);
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "stuck in the composer",
            DrainOptions::default(),
            &runtime,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(error.to_string().contains("NOT submitted"), "{error}");
        assert!(error.to_string().contains("stranded_prompt:"), "{error}");
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes.len(), 1, "never typed twice");
        assert_eq!(screen.composer, "stuck in the composer");
    }

    /// A Claude Code pane that Herdr reports `working`, drawn by `screen`, and its target.
    fn working_claude(screen: crate::submission::fake::FakeScreen) -> (FakeAgent, Target) {
        let fake = FakeAgent::with_screen(screen);
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "working".to_owned();
            let info = state.infos.get_mut("w1:p1").expect("pane info");
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let target = Target {
            session_agent: Some("claude".to_owned()),
            expected_agent: Some("claude".to_owned()),
            ..target()
        };
        (fake, target)
    }

    fn while_working() -> DrainOptions {
        DrainOptions {
            ready_timeout: Duration::ZERO,
            max_attempts: 1,
            deliver_while_working: true,
            ..DrainOptions::default()
        }
    }

    #[test]
    fn a_working_claude_is_typed_into_only_with_deliver_while_working() {
        let directory = TestDirectory::new("while-working");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "queue behind the turn",
            DrainOptions {
                deliver_while_working: false,
                ..while_working()
            },
            &runtime,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("did not become idle/done"),
            "{error}"
        );
        assert!(fake.screen.as_ref().unwrap().state().pastes.is_empty());

        let result =
            drain_with_runtime(&fake, &target, directory.path(), while_working(), &runtime)
                .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.queued, ["queue behind the turn"]);
        assert_eq!(screen.pastes.len(), 1);
        assert!(screen.composer.is_empty());
    }

    #[test]
    fn a_dropped_enter_in_a_working_claude_is_pressed_again() {
        let directory = TestDirectory::new("while-working-dropped");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().drop_keys = 2;
        let (fake, target) = working_claude(screen);
        let result = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "after two drops",
            while_working(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.keys, ["Enter", "Enter", "Enter"]);
        assert_eq!(screen.queued, ["after two drops"]);
        assert_eq!(screen.pastes.len(), 1, "never typed twice");
    }

    #[test]
    fn a_prompt_a_working_claude_never_accepts_stays_pending_and_is_taken_back() {
        let directory = TestDirectory::new("while-working-unaccepted");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().drop_submit_keys = true;
        let (fake, target) = working_claude(screen);
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "never accepted",
            while_working(),
            &runtime,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(
            error.to_string().contains("taken back out of the composer"),
            "{error}"
        );
        let pending = json_paths(&directory.path().join("inbox")).unwrap();
        assert_eq!(pending.len(), 1);
        let document = read_json(&pending[0]).unwrap();
        assert_eq!(document["delivery_state"], "pending");
        assert!(document.get("possibly_submitted").is_none(), "{document}");
        assert!(
            document
                .get("delivery_attempts")
                .is_none_or(|attempts| attempts == 0),
            "{document}"
        );
        assert!(json_paths(&directory.path().join("failed"))
            .unwrap_or_default()
            .is_empty());
        {
            let screen = fake.screen.as_ref().unwrap().state();
            assert!(screen.composer.is_empty(), "{:?}", screen.composer);
            assert!(screen.queued.is_empty());
        }

        // Once Claude Code accepts Enter again, the same prompt is typed once more and queued.
        fake.screen.as_ref().unwrap().state().drop_submit_keys = false;
        let result =
            drain_with_runtime(&fake, &target, directory.path(), while_working(), &runtime)
                .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            fake.screen.as_ref().unwrap().state().queued,
            ["never accepted"]
        );
    }

    #[test]
    fn idle_only_refuses_typing_into_a_working_codex() {
        let directory = TestDirectory::new("idle-only-codex");
        let screen = crate::submission::fake::FakeScreen::new("codex", true);
        let fake = FakeAgent::with_screen(screen);
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "working".to_owned();
        }
        let error = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "must wait for idle",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                max_attempts: 1,
                idle_only: true,
                deliver_while_working: true,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("did not become idle/done"),
            "{error}"
        );
        assert!(fake.screen.as_ref().unwrap().state().steered.is_empty());
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn ordinary_followups_pass_a_goal_a_working_pane_holds() {
        // #3180: a goal that only needs an idle pane held ordinary Codex
        // followups for thirty minutes. They pass it now, status names
        // the head-of-line block, and an idle-only drain still stops.
        let directory = TestDirectory::new("held-slash-pass");
        prepare(directory.path()).unwrap();
        write_item_2804(&directory, "goal-1", 1.0, "/goal finish this task", 0);
        write_item_2804(
            &directory,
            "followup-1",
            2.0,
            "meanwhile, check the logs",
            0,
        );
        let screen = crate::submission::fake::FakeScreen::new("codex", true);
        let fake = FakeAgent::with_screen(screen);
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "working".to_owned();
        }
        // Status names it from the live pane and queue order, before any
        // drain has recorded a reason, and never quotes the objective.
        let block = status(&fake, &target(), directory.path())
            .unwrap()
            .head_of_line_block
            .expect("head-of-line block");
        assert_eq!(block.message_id, "goal-1");
        assert_eq!(block.command, "/goal");
        assert_eq!(block.ordinary_behind, 1);
        assert!(block.reason.contains(HEAD_OF_LINE_SLASH_HELD), "{block:?}");
        assert!(!block.reason.contains("finish this task"), "{block:?}");
        // An idle-only drain passes nothing: its ordinary prompts need an
        // idle pane too.
        let held = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                idle_only: true,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert!(held.delivered.is_empty(), "{held:?}");
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["followup-1"], "{result:?}");
        assert_eq!(result.pending, ["goal-1"], "{result:?}");
        assert_eq!(result.blocked_id.as_deref(), Some("goal-1"));
        assert!(
            result
                .blocked
                .as_deref()
                .is_some_and(|why| why.contains(HEAD_OF_LINE_SLASH_HELD)),
            "{result:?}"
        );
        assert_eq!(
            fake.screen.as_ref().unwrap().state().steered,
            ["meanwhile, check the logs"]
        );
        // Nothing ordinary waits behind it any more, so status stops
        // calling it a head-of-line block.
        assert!(status(&fake, &target(), directory.path())
            .unwrap()
            .head_of_line_block
            .is_none());
    }

    #[test]
    fn working_codex_accepts_followups_and_operator_drafts_still_block() {
        let directory = TestDirectory::new("while-working-codex");
        let screen = crate::submission::fake::FakeScreen::new("codex", true);
        let fake = FakeAgent::with_screen(screen);
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "working".to_owned();
        }
        let result = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "codex receives a follow-up",
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            fake.screen.as_ref().unwrap().state().steered,
            ["codex receives a follow-up"]
        );
        enqueue(directory.path(), "second follow-up", Some("second")).unwrap();
        enqueue(directory.path(), "third follow-up", Some("third")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered.len(), 2);
        // Batching is off by default (#698 chat-requests-unbatched): each queued prompt is
        // its own steer.
        assert_eq!(
            fake.screen.as_ref().unwrap().state().steered,
            [
                "codex receives a follow-up",
                "second follow-up",
                "third follow-up"
            ]
        );

        let directory = TestDirectory::new("while-working-draft");
        let screen = crate::submission::fake::FakeScreen::new("claude", true);
        screen.state().composer = "an operator's draft".to_owned();
        let (fake, target) = working_claude(screen);
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "wait for the draft",
            while_working(),
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("refusing to append"), "{error}");
        assert_eq!(
            fake.screen.as_ref().unwrap().state().composer,
            "an operator's draft"
        );
    }

    /// [`while_working`] with the internal backlog batching of #697 send-muse-while-working on.
    fn while_working_batched() -> DrainOptions {
        DrainOptions {
            batch_working_backlog: true,
            ..while_working()
        }
    }

    /// A chat-bridge request's queue ID, `chat-<key>`.
    fn chat_request_id(fill: char) -> String {
        format!("chat-{}", fill.to_string().repeat(64))
    }

    /// Queues, oldest first: agent note a, an owner chat request, agent note b, owner console
    /// input, agent note c. Returns the chat request's ID.
    fn enqueue_owner_among_backlog(root: &Path) -> String {
        let chat = chat_request_id('a');
        enqueue(root, "[from a via agentctl] note a", Some("note-a")).unwrap();
        enqueue(root, "The owner asks: status?", Some(&chat)).unwrap();
        enqueue(root, "[from b via agentctl] note b", Some("note-b")).unwrap();
        enqueue(
            root,
            "[from human@host-a via agentctl]\nconsole note",
            Some("console"),
        )
        .unwrap();
        enqueue(root, "[from c via agentctl] note c", Some("note-c")).unwrap();
        chat
    }

    #[test]
    fn by_default_a_working_pane_gets_every_prompt_on_its_own_with_the_owner_first() {
        // #698 chat-requests-unbatched: batching is off by default, so every queued prompt is
        // typed individually, and the owner's prompts (the chat request and console input) go
        // ahead of the agent backlog that was queued before them.
        let directory = TestDirectory::new("working-unbatched");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        let chat = enqueue_owner_among_backlog(directory.path());
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            [chat.as_str(), "console", "note-a", "note-b", "note-c"],
            "{result:?}"
        );
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes.len(), 5);
        assert_eq!(
            screen.queued,
            [
                "The owner asks: status?",
                "[from human@host-a via agentctl]\nconsole note",
                "[from a via agentctl] note a",
                "[from b via agentctl] note b",
                "[from c via agentctl] note c",
            ]
        );
    }

    #[test]
    fn an_idle_pane_also_gets_the_owner_prompt_ahead_of_older_backlog() {
        // #698 chat-requests-unbatched: owner-first order holds whatever the pane's state. The
        // bridge's own reply reminder is not the owner's and keeps its place in the queue.
        let directory = TestDirectory::new("idle-owner-first");
        let fake = FakeAgent::new(&["idle"]);
        let chat = chat_request_id('b');
        let reminder = format!("chat-reminder-{}", "e".repeat(64));
        enqueue(directory.path(), "bridge reminder", Some(&reminder)).unwrap();
        enqueue(directory.path(), "older agent note", Some("older")).unwrap();
        enqueue(directory.path(), "owner request", Some(&chat)).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            [chat.as_str(), reminder.as_str(), "older"],
            "{result:?}"
        );
        assert_eq!(
            fake.runs(),
            ["owner request", "bridge reminder", "older agent note"]
        );
    }

    #[test]
    fn a_cancelled_before_typing_delivery_surfaces_as_a_digest_at_the_next_idle_drain() {
        // #903 queue-failed-digest (end to end): a delivery cancelled before
        // typing was parked in failed/ as possibly_submitted, silently. The
        // next idle drain types only the digest naming it — never the
        // original message again — and a second digest is not queued.
        let directory = TestDirectory::new("failed-digest-e2e");
        let root = directory.path();
        enqueue(root, "seed", Some("seed")).unwrap();
        // Simulate the cancelled delivery's durable record.
        let failed = root.join("failed");
        fs::create_dir_all(&failed).unwrap();
        fs::write(
            failed.join("lead-1.json"),
            serde_json::json!({
                "id": "lead-1",
                "text": "[from coordb via agentctl · reply: agentctl send coordb]\nland the parser fix today\nwith this second line",
                "queued_at": 100.0,
            })
            .to_string(),
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        fs::write(
            failed.join("lead-1.json.error"),
            serde_json::json!({
                "artifact": "lead-1.json",
                "outcome": "possibly_submitted",
                "error": "control command was cancelled",
                "failed_at": now,
            })
            .to_string(),
        )
        .unwrap();
        fs::remove_file(root.join("inbox/seed.json")).unwrap();

        let queued = crate::failed_digest::queue_digest(root)
            .unwrap()
            .expect("digest queued");
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, [queued.as_str()], "{result:?}");
        let runs = fake.runs();
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(
            runs[0].contains("may not have reached you: lead-1 coordb land the parser fix today"),
            "{runs:?}"
        );
        assert!(
            !runs[0].contains("with this second line"),
            "the original message is never re-delivered: {runs:?}"
        );
        assert!(
            crate::failed_digest::queue_digest(root).unwrap().is_none(),
            "once per entry"
        );
    }

    #[test]
    fn owner_first_covers_both_inboxes_and_a_one_item_drain_but_not_a_slash_command() {
        // #698 chat-requests-unbatched: an owner request in inbox.v2 still goes ahead of older
        // backlog in inbox, and a drain limited to one prompt types the owner's. An owner slash
        // command (a chat `/goal`) keeps its queue place, since it waits for an idle pane and
        // at the head would hold back backlog a working pane can take.
        let directory = TestDirectory::new("owner-first-lanes");
        let root = directory.path();
        let goal = chat_request_id('c');
        let chat = chat_request_id('d');
        enqueue(root, "/goal ship it", Some(&goal)).unwrap();
        enqueue(root, "older agent note", Some("older")).unwrap();
        enqueue_internal(
            root,
            "owner request, expiring",
            Some(&chat),
            true,
            Some(now_millis() + 3_600_000),
            false,
            None,
            &SystemRuntime::default(),
            &EnqueueStamps::default(),
            SendKind::OwnerPrompt,
        )
        .unwrap();
        assert!(root.join(format!("inbox.v2/{chat}.json")).exists());
        let fake = FakeAgent::new(&["idle"]);
        let one = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions {
                max_items: Some(1),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(one.delivered, [chat.as_str()], "{one:?}");
        let rest = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(rest.delivered, [goal.as_str(), "older"], "{rest:?}");
        assert_eq!(
            fake.runs(),
            [
                "owner request, expiring",
                "/goal ship it",
                "older agent note"
            ]
        );
    }

    #[test]
    fn a_raw_prompt_keeps_its_place_among_owner_prompts_and_is_never_batched() {
        // #1136 raw-message-bridge: a raw queue item holds the bare text and stays where it
        // was queued among the owner's prompts — even a slash command, which an ordinary
        // owner slash command does not — and no batch ever absorbs it.
        let directory = TestDirectory::new("raw-order");
        let root = directory.path();
        let first = chat_request_id('a');
        let raw = chat_request_id('b');
        let second = chat_request_id('c');
        enqueue(root, "first owner request", Some(&first)).unwrap();
        enqueue_internal(
            root,
            "/help",
            Some(&raw),
            true,
            None,
            true,
            None,
            &SystemRuntime::default(),
            &EnqueueStamps::default(),
            SendKind::Raw,
        )
        .unwrap();
        enqueue(root, "second owner request", Some(&second)).unwrap();
        let stored = read_json(&root.join(format!("inbox/{raw}.json"))).unwrap();
        assert_eq!(stored["raw"], true, "{stored}");
        assert_eq!(stored["text"], "/help", "{stored}");
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            [first.as_str(), raw.as_str(), second.as_str()],
            "{result:?}"
        );
        assert_eq!(
            fake.runs(),
            ["first owner request", "/help", "second owner request"]
        );

        // With backlog batching on into a working pane, a raw item ends the batch in front
        // of it and is never a member: the two notes combine, the raw text never joins them.
        let directory = TestDirectory::new("raw-batch");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        enqueue(
            directory.path(),
            "[from a via agentctl] first note",
            Some("batch-a"),
        )
        .unwrap();
        enqueue_internal(
            directory.path(),
            "bare raw words",
            Some("batch-raw"),
            true,
            None,
            true,
            None,
            &SystemRuntime::default(),
            &EnqueueStamps::default(),
            SendKind::Raw,
        )
        .unwrap();
        enqueue(
            directory.path(),
            "[from b via agentctl] second note",
            Some("batch-b"),
        )
        .unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        let screen = fake.screen.as_ref().unwrap().state();
        assert!(
            screen
                .queued
                .iter()
                .chain(screen.steered.iter())
                .all(|typed| !typed.contains("bare raw words") || typed == "bare raw words"),
            "queued={:?} steered={:?} delivered={:?}",
            screen.queued,
            screen.steered,
            result.delivered
        );
        assert!(
            !screen
                .queued
                .iter()
                .any(|typed| typed.contains("queued messages:")
                    && typed.contains("bare raw words")),
            "the raw text was combined: {:?}",
            screen.queued
        );
    }

    #[test]
    fn with_batching_on_owner_prompts_stay_out_of_the_batch_and_go_first() {
        // #698 chat-requests-unbatched: even with the internal batch option, a batch never
        // holds an owner prompt; each owner prompt is its own submission, so the bridge's
        // delivered mark is set by that submission alone, while one inflight item exists.
        let directory = TestDirectory::new("working-batch-owner");
        let fake = FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("codex", true));
        {
            let mut state = fake.state.lock().expect("fake state");
            state.states.clear();
            state.last_state = "working".to_owned();
        }
        let chat = enqueue_owner_among_backlog(directory.path());
        let runtime = PrintNotingRuntime {
            queue: Some(directory.path().to_owned()),
            ..PrintNotingRuntime::default()
        };
        let result = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            while_working_batched(),
            &runtime,
        )
        .unwrap();
        assert_eq!(
            result.delivered,
            [chat.as_str(), "console", "note-a", "note-b", "note-c"],
            "{result:?}"
        );
        assert_eq!(
            fake.screen.as_ref().unwrap().state().steered,
            [
                "The owner asks: status?".to_owned(),
                "[from human@host-a via agentctl]\nconsole note".to_owned(),
                "3 queued messages:\n\n[from a via agentctl] note a\n\n\
                 [from b via agentctl] note b\n\n[from c via agentctl] note c"
                    .to_owned(),
            ]
        );
        let printed = runtime.printed.lock().unwrap().clone();
        let when = runtime.queue_when_printed.lock().unwrap().clone();
        let position = printed
            .iter()
            .position(|id| *id == chat)
            .expect("the chat request is reported printed");
        assert_eq!(position, 0, "{printed:?}");
        assert_eq!(when[position], (1, 0), "{when:?}");
        // #2615 chat-receipt-reaction-missing: every member of the verified
        // batch, and each single owner prompt, keeps the proof in its own
        // processed record.
        for id in [chat.as_str(), "console", "note-a", "note-b", "note-c"] {
            assert!(verified_submission(directory.path(), id), "{id}");
        }
    }

    #[test]
    fn with_the_internal_option_a_working_pane_backlog_is_typed_as_one_combined_prompt() {
        // #697 send-muse-while-working, now behind the internal batch_working_backlog option
        // (#698 chat-requests-unbatched): queued prompts behind a running turn arrive as a
        // single batch with every sender text intact, not a burst of steers.
        let directory = TestDirectory::new("working-batch");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        enqueue(
            directory.path(),
            "[from a via agentctl] first note",
            Some("batch-a"),
        )
        .unwrap();
        enqueue(
            directory.path(),
            "[from b via agentctl] second note",
            Some("batch-b"),
        )
        .unwrap();
        enqueue(directory.path(), "/model", Some("batch-slash")).unwrap();
        let result = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.delivered, ["batch-a", "batch-b"], "{result:?}");
        assert_eq!(result.pending, ["batch-slash"], "{result:?}");
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.pastes.len(), 1);
        assert_eq!(
            screen.queued,
            ["2 queued messages:\n\n[from a via agentctl] first note\n\n[from b via agentctl] second note"]
        );
        assert_eq!(
            json_paths(&directory.path().join("processed"))
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn a_batched_misroute_is_counted_and_a_second_one_quarantines_every_member() {
        // #697 send-muse-while-working: a combined paste that reaches the wrong
        // program must count against every member like a single prompt does, or a
        // misrouting pane would receive the whole batch again on every drain.
        let directory = TestDirectory::new("working-batch-misroute");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        fake.state.lock().expect("fake state").misroute_submit = true;
        enqueue(directory.path(), "first astray", Some("astray-a")).unwrap();
        enqueue(directory.path(), "second astray", Some("astray-b")).unwrap();
        let runtime = FakeRuntime::default();
        let first = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &runtime,
        )
        .unwrap();
        assert_eq!(first.quarantined, Vec::<String>::new(), "{first:?}");
        assert_eq!(first.pending, ["astray-a", "astray-b"], "{first:?}");
        let pending = json_paths(&directory.path().join("inbox")).unwrap();
        assert_eq!(pending.len(), 2);
        for path in &pending {
            let document = read_json(path).unwrap();
            assert_eq!(
                document["misroutes"].as_array().unwrap().len(),
                1,
                "{document}"
            );
            assert_eq!(document["delivery_state"], "pending", "{document}");
        }
        let second = drain_with_runtime(
            &fake,
            &target,
            directory.path(),
            while_working_batched(),
            &runtime,
        )
        .unwrap();
        assert_eq!(second.quarantined, ["astray-a", "astray-b"], "{second:?}");
        let failed = json_paths(&directory.path().join("failed")).unwrap();
        assert_eq!(failed.len(), 2);
        for path in &failed {
            let document = read_json(path).unwrap();
            assert_eq!(
                document["misroutes"].as_array().unwrap().len(),
                2,
                "{document}"
            );
            assert_eq!(document["probable_misroute"], true, "{document}");
        }
        assert!(json_paths(&directory.path().join("inbox"))
            .unwrap_or_default()
            .is_empty());
    }

    #[test]
    fn a_priority_send_types_only_its_own_prompt_and_leaves_the_backlog() {
        // #697 send-muse-while-working: an urgent send jumps the queue instead of first
        // flushing everything queued ahead of it.
        let directory = TestDirectory::new("priority-send");
        let (fake, target) =
            working_claude(crate::submission::fake::FakeScreen::new("claude", true));
        enqueue(directory.path(), "older backlog one", Some("back-1")).unwrap();
        enqueue(directory.path(), "older backlog two", Some("back-2")).unwrap();
        let result = send_priority_managed(
            &fake,
            &target,
            directory.path(),
            "urgent: jump the queue",
            while_working(),
            Some("urgent-1"),
            &EnqueueStamps::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered, "{result:?}");
        assert_eq!(result.delivered, ["urgent-1"], "{result:?}");
        assert_eq!(result.pending, ["back-1", "back-2"], "{result:?}");
        let screen = fake.screen.as_ref().unwrap().state();
        assert_eq!(screen.queued, ["urgent: jump the queue"]);
        assert_eq!(
            json_paths(&directory.path().join("inbox")).unwrap().len(),
            2
        );
    }

    #[test]
    fn done_is_submit_safe_and_zero_working_timeout_still_waits_one_millisecond() {
        let directory = TestDirectory::new("done");
        let fake = FakeAgent::new(&["done"]);
        let result = send(
            &fake,
            &target(),
            directory.path(),
            "from done",
            DrainOptions {
                working_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(fake.runs(), ["from done"]);
        assert_eq!(fake.waits()[0].2, 1);
    }

    #[test]
    fn concurrent_senders_serialize_within_and_across_queue_roots() {
        for distinct_roots in [false, true] {
            let parent = TestDirectory::new(if distinct_roots {
                "distinct-roots"
            } else {
                "same-root"
            });
            let root_a = parent.path().join("queue-a");
            let root_b = if distinct_roots {
                parent.path().join("queue-b")
            } else {
                root_a.clone()
            };
            let gate = Arc::new(RunGate::default());
            let fake = Arc::new(FakeAgent::with_run_gate(&["idle"], gate.clone()));

            let first_fake = fake.clone();
            let first_target = target();
            let first = thread::spawn(move || {
                send(
                    first_fake.as_ref(),
                    &first_target,
                    &root_a,
                    "first",
                    DrainOptions::default(),
                )
            });
            // A wall budget would measure the host's scheduling, not the
            // serialization: under gate concurrency the first sender can
            // be starved well past a few seconds before it runs at all.
            assert!(gate.wait_for_entries(1, Duration::from_secs(60)));

            let second_fake = fake.clone();
            let second_target = target();
            let second = thread::spawn(move || {
                send(
                    second_fake.as_ref(),
                    &second_target,
                    &root_b,
                    "second",
                    DrainOptions::default(),
                )
            });
            assert!(
                !gate.wait_for_entries(2, Duration::from_millis(100)),
                "a second sender reached pane.run before the first released its lock"
            );
            assert!(fake.runs().is_empty());
            gate.release();
            first.join().expect("first sender").unwrap();
            second.join().expect("second sender").unwrap();
            assert_eq!(fake.runs(), ["first", "second"]);
        }
    }

    #[test]
    fn unit_test_target_locks_live_outside_the_host_wide_roots() {
        // Only the roots differ: the same pane digest a live agent or a real
        // agentctl binary locks on the host resolves to private files here, so
        // neither can stall these tests and these tests never touch the host locks.
        let hosts = [
            host_target_lock_root().expect("host target lock root"),
            legacy_host_target_lock_root(),
        ];
        let isolated = target_lock_paths("w1:p1").expect("isolated target lock paths");
        for path in &isolated {
            for host in &hosts {
                assert!(!path.starts_with(host), "{}", path.display());
            }
            assert_eq!(
                path.file_name().and_then(|name| name.to_str()),
                Some(format!("{}.lock", pane_lock_digest("w1:p1")).as_str())
            );
        }
    }

    #[test]
    fn host_target_locks_live_in_account_state_not_a_cleaned_temporary_directory() {
        // The host's daily cleaner deletes files under these directories by modification
        // time, and a lock file is never written, so a held lock there was deleted once it
        // was four days old and a second sender locked a fresh file at the same path.
        let [host, legacy] = host_target_lock_roots().expect("host target lock roots");
        let home = crate::client::account_home().expect("account home");
        assert_eq!(host, home.join(".local/state/agentctl/target-locks"));
        for cleaned in ["/tmp", "/var/tmp", "/dev/shm"] {
            assert!(!host.starts_with(cleaned), "{}", host.display());
        }
        // Earlier editions keep the legacy name, so new editions must keep locking it too.
        assert_eq!(
            legacy,
            PathBuf::from(format!("/tmp/herdr-agent-target-locks-{}", unsafe {
                libc::getuid()
            }))
        );
    }

    #[test]
    fn a_relative_account_home_is_refused() {
        // Senders started in different directories would resolve a relative home to
        // different lock files and stop excluding each other.
        let error = target_lock_root_under(PathBuf::from("relative-home"))
            .expect_err("a relative home is refused");
        assert!(
            error.to_string().contains("not an absolute path"),
            "{error}"
        );
        assert_eq!(
            target_lock_root_under(PathBuf::from("/home/someone")).expect("absolute home"),
            PathBuf::from("/home/someone/.local/state/agentctl/target-locks")
        );
    }

    #[test]
    fn a_lock_file_unlinked_while_waited_on_is_not_held() {
        // The cleaner unlinks the file while this sender waits on it, and a sender that takes
        // only the /tmp file then locks a fresh file at the same path. Taking the lock on the
        // unlinked file would let both senders in; this sender must contend on the new file.
        let directory = TestDirectory::new("unlinked-target-lock");
        let path = directory.path().join("target.lock");
        let mut replacement: Option<File> = None;
        let mut waits = 0;
        let held = lock_current_file(&path, "test target lock", &mut |file, path| {
            waits += 1;
            if waits == 1 {
                fs::remove_file(path).expect("unlink waited-on lock");
                let other = open_private_lock(path, "replacement lock").expect("replacement");
                other
                    .lock_exclusive()
                    .expect("other sender holds the replacement");
                replacement = Some(other);
            } else {
                assert!(
                    FileExt::try_lock_exclusive(file).is_err(),
                    "the retry must open the file the other sender holds"
                );
                replacement = None;
            }
            FileExt::lock_exclusive(file).map_err(|error| io_error("lock", path, error))
        })
        .expect("lock the current file");
        assert_eq!(waits, 2);
        let current = fs::metadata(&path).expect("current lock file");
        let metadata = held.metadata().expect("held lock file");
        assert_eq!(
            (current.dev(), current.ino()),
            (metadata.dev(), metadata.ino())
        );
    }

    #[test]
    fn a_target_lock_refresh_only_touches_a_stale_mtime() {
        // #932: setting the time on every acquisition made each delivery attempt
        // a timestamp write; the cleaner works in days, so an hourly cadence
        // protects identically.
        let directory = TestDirectory::new("throttled-target-lock");
        let path = directory.path().join("fresh.lock");
        let age = |when: SystemTime| {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(0)
                .open(&path)
                .and_then(|file| file.set_modified(when))
                .expect("set lock file time");
        };
        age(SystemTime::now() - TARGET_LOCK_MTIME_REFRESH * 2);
        let held = lock_current_file(&path, "test target lock", &mut |file, path| {
            FileExt::lock_exclusive(file).map_err(|error| io_error("lock", path, error))
        })
        .expect("lock a stale file");
        let after_stale = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("mtime");
        assert!(
            SystemTime::now().duration_since(after_stale).expect("age") < Duration::from_secs(60),
            "a stale lock file was not refreshed on acquisition"
        );
        drop(held);
        let half_hour_ago = SystemTime::now() - Duration::from_secs(30 * 60);
        age(half_hour_ago);
        let _held = lock_current_file(&path, "test target lock", &mut |file, path| {
            FileExt::lock_exclusive(file).map_err(|error| io_error("lock", path, error))
        })
        .expect("lock a fresh file");
        let after_fresh = fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .expect("mtime");
        let drift = after_fresh
            .duration_since(half_hour_ago)
            .unwrap_or(Duration::ZERO);
        assert!(
            drift < Duration::from_secs(60),
            "a recently refreshed lock file was touched again: drift {drift:?}"
        );
    }

    #[test]
    fn lock_files_are_refreshed_only_when_the_marker_is_due() {
        let root = test_target_lock_root().join("refresh-when-due");
        let directory = root.join("legacy");
        fs::create_dir_all(&directory).expect("create test directory");
        let marker = root.join(LEGACY_REFRESH_MARKER);
        let lock_file = directory.join("idle.lock");
        let stale = SystemTime::now() - Duration::from_secs(5 * 24 * 60 * 60);
        let age = |path: &Path, when: SystemTime| {
            File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .and_then(|file| file.set_modified(when))
                .expect("set test file time");
        };
        let refreshed = || {
            fs::metadata(&lock_file)
                .and_then(|meta| meta.modified())
                .unwrap()
                > SystemTime::now() - Duration::from_secs(60)
        };
        let ages = [
            ("fresh", SystemTime::now(), false),
            ("due", SystemTime::now() - LEGACY_REFRESH_INTERVAL, true),
            (
                "future",
                SystemTime::now() + Duration::from_secs(24 * 60 * 60),
                true,
            ),
        ];
        for (case, marked, expected) in ages {
            age(&marker, marked);
            age(&lock_file, stale);
            refresh_lock_files_when_due(&marker, &directory);
            assert_eq!(refreshed(), expected, "marker {case}");
        }
        fs::remove_file(&marker).expect("remove marker");
        age(&lock_file, stale);
        refresh_lock_files_when_due(&marker, &directory);
        assert!(refreshed(), "missing marker");
        assert!(marker.exists(), "the refresh is recorded");
    }

    #[test]
    fn taking_a_target_lock_marks_every_lock_file_used() {
        // The cleaner deletes by modification time, and only a file it sees as four days old.
        // The cleaner also deletes a file a moment after examining it, and a target no one
        // sends to ages out, so every /tmp file is refreshed, not only this target's.
        let name = "marks-files-used";
        let mut paths = target_lock_paths(name).expect("target lock paths").to_vec();
        paths.push(target_lock_paths("an-idle-target").expect("idle target paths")[1].clone());
        let stale = SystemTime::now() - Duration::from_secs(5 * 24 * 60 * 60);
        for path in &paths {
            open_private_lock(path, "stale test lock")
                .expect("create lock file")
                .set_modified(stale)
                .expect("age lock file");
        }
        // No refresh recorded yet, as on a host's first new-edition delivery.
        let marker = paths[0].with_file_name(LEGACY_REFRESH_MARKER);
        let _ = fs::remove_file(&marker);
        let before = SystemTime::now() - Duration::from_secs(1);
        let lock = lock_target(name, "test target lock").expect("take target lock");
        // Every test in this process shares one lock root and its marker, and other tests take
        // target locks all the time. One of them can find the marker missing just after it is
        // removed above, write a fresh one, and only then start touching the directory; this lock
        // then sees the fresh marker and leaves the refresh to it. So the files are marked used by
        // whichever sender took the due refresh, and not necessarily before this call returns:
        // wait for it. Checking at once failed in 48% of rounds beside a thread taking target
        // locks; with the wait, none did, the longest taking 2 ms.
        let unmarked = || {
            paths
                .iter()
                .find(|path| fs::metadata(path).and_then(|meta| meta.modified()).unwrap() < before)
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while unmarked().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(path) = unmarked() {
            panic!("{} was not marked used", path.display());
        }
        drop(lock);
    }

    #[test]
    fn a_target_lock_waits_for_a_holder_of_either_root() {
        // A holder of the legacy file is an earlier edition; a holder of the account file
        // is a current one. A new sender must wait for both.
        let name = "either-root-holder";
        for held in 0..2 {
            let path = target_lock_paths(name).expect("target lock paths")[held].clone();
            let holder = open_private_lock(&path, "held test lock").expect("open holder");
            holder.lock_exclusive().expect("hold lock");
            let runtime = CancelOnSleep::default();
            let error = lock_target_with(name, "contended test lock", |file, path| {
                lock_exclusive_with_runtime(file, path, "test contention", &runtime)
            })
            .err()
            .expect("a held root blocks the sender");
            assert!(error.to_string().contains("cancelled"), "{error}");
            drop(holder);
            let lock = lock_target(name, "uncontended test lock").expect("released lock");
            drop(lock);
        }
    }

    #[test]
    fn two_agents_on_one_pane_contend_on_the_one_pane_keyed_lock() {
        // #1683 pane-lock-held-by-stuck-sender: the host-wide target lock
        // is keyed by the resolved pane, never by agent name or registry,
        // so two registries whose agents record the same pane (a chat
        // bridge's coordinator and the project's coordinator) serialise
        // on one lock file. Every caller passes the pane id it resolved;
        // the lock these two drains take is that one file.
        let pane = "w9:p9-1683-shared";
        let held = lock_target(pane, "first registry drain").expect("first takes the lock");
        let error = lock_target_within(pane, "second registry drain", Duration::from_millis(300))
            .err()
            .expect("the second registry waits on the same lock");
        assert!(
            error.to_string().contains("held by another sender"),
            "{error}"
        );
        drop(held);
        let _lock = lock_target_within(pane, "second registry drain", Duration::from_secs(5))
            .expect("the released lock is free");
        // A different pane is a different lock, named by its pane digest.
        assert_ne!(
            pane_lock_digest(pane),
            pane_lock_digest("w9:p10-1683-shared")
        );
        let paths = target_lock_paths(pane).expect("target lock paths");
        assert!(
            paths[0]
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&pane_lock_digest(pane)),
            "{paths:?}"
        );
    }

    #[test]
    fn explicit_send_reserves_ids_under_the_delivery_transition_lock() {
        let directory = TestDirectory::new("explicit-send-reservation");
        let fake = FakeAgent::new(&["idle"]);
        bind_queue(directory.path(), &target()).unwrap();
        let lock =
            open_private_lock(&directory.path().join(".delivery.lock"), "test lock").unwrap();
        FileExt::lock_exclusive(&lock).unwrap();
        std::thread::scope(|scope| {
            let (started, ready) = std::sync::mpsc::channel();
            let fake = &fake;
            let directory = &directory;
            let sender = scope.spawn(move || {
                started.send(()).unwrap();
                send_identified(
                    fake,
                    &target(),
                    directory.path(),
                    "task",
                    "same-id",
                    DrainOptions::default(),
                )
            });
            ready.recv().unwrap();
            // The locked delivery transaction advances the ID while another sender waits.
            std::thread::sleep(Duration::from_millis(100));
            assert!(!directory.path().join("inbox/same-id.json").exists());
            atomic_json(
                &directory.path().join("processed/same-id.json"),
                &json!({"id":"same-id","text":"prior task","queued_at":0,"delivery_attempts":1}),
            )
            .unwrap();
            FileExt::unlock(&lock).unwrap();
            // The reserved id advanced to delivered under the lock: the waiting send
            // answers that definite state and types nothing (#2874), where it once
            // refused the duplicate id without saying where the prompt ended.
            let answered = sender.join().unwrap().expect("answers delivered");
            assert_eq!(answered.delivered, ["same-id"], "{answered:?}");
        });
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn queue_rebind_is_idempotent_and_refuses_unrelated_identity() {
        let directory = TestDirectory::new("queue-rebind");
        let mut previous = target();
        previous.session_agent = None;
        previous.session_value = None;
        previous.expected_workspace = Some("old-label".to_owned());
        bind_queue(directory.path(), &previous).unwrap();
        let mut replacement = previous.clone();
        replacement.pane_id = Some("w2:p2".to_owned());
        replacement.expected_workspace = Some("new-label".to_owned());
        rebind_queue(directory.path(), &previous, &replacement).unwrap();
        rebind_queue(directory.path(), &previous, &replacement).unwrap();
        assert_eq!(
            read_private_json(&directory.path().join("target.json")).unwrap(),
            binding(&replacement).unwrap()
        );
        atomic_json(
            &directory.path().join("target.json"),
            &json!({
                "kind": "pane", "pane_id": "foreign", "expected_agent": "codex",
                "expected_workspace": null, "expected_cwd": "/work/mtg",
            }),
        )
        .unwrap();
        let error = rebind_queue(directory.path(), &previous, &replacement).unwrap_err();
        assert!(error.to_string().contains("refusing move"));
    }

    #[test]
    fn legacy_cli_workspace_pin_is_exact() {
        let directory = TestDirectory::new("legacy-workspace-pin");
        let mut pinned = target();
        pinned.expected_workspace = Some("legacy-project".to_owned());
        bind_queue(directory.path(), &pinned).unwrap();
        let mut unpinned = pinned;
        unpinned.expected_workspace = None;
        let error = validate_existing_binding(directory.path(), &unpinned, false).unwrap_err();
        assert!(error.to_string().contains("refusing different target"));
    }

    #[test]
    fn readiness_timeout_is_typed_pending_and_consumes_no_attempt() {
        let directory = TestDirectory::new("pending");
        let fake = FakeAgent::new(&["working"]);
        let error = send_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "poll artifact survives",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75);
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending));
        // Still queued: a later drain types it, so a resend under a new id would duplicate it
        // (#2874 agentctl-send-pending-no-recipient).
        assert!(error.still_queued());
        assert!(!error.safe_to_retry());
        let artifact = &error.undelivered().expect("pending details").artifact;
        let document = read_json(artifact).unwrap();
        assert_eq!(document["text"], "poll artifact survives");
        assert_eq!(document["delivery_attempts"], 0);
        assert!(json_paths(&directory.path().join("failed"))
            .unwrap()
            .is_empty());
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn cancellation_before_injection_leaves_prompt_safely_pending() {
        // A pane of its own (see `target_for`): on the shared pane
        // this send's frozen, always-cancelled runtime would spin
        // behind another test's drain holding the target lock.
        let directory = TestDirectory::new("cancel-before-injection");
        let fake = FakeAgent::with_pane(&["idle"], "w1:p-cancel-before");
        let error = send_with_runtime(
            &fake,
            &target_for("w1:p-cancel-before"),
            directory.path(),
            "do not inject",
            DrainOptions::default(),
            &CancelRuntime::new(0),
        )
        .expect_err("cancelled delivery remains pending");
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending));
        // Nothing typed, but the prompt is still queued: not safe to resend under a new id.
        assert!(error.still_queued(), "{error}");
        assert!(!error.safe_to_retry(), "{error}");
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn cancellation_behind_a_held_queue_lock_is_pending_not_a_delivery_error() {
        // A drain cancelled while it waits for the queue lock another
        // drain holds: the cancellation surfaces in the lock wait
        // instead of the readiness wait, and the outcome must still
        // be Pending — the prompt is durable in the queue and
        // nothing was typed — not an untyped delivery error that
        // reads as unsafe to retry.
        let directory = TestDirectory::new("cancel-behind-queue-lock");
        let root = directory.path();
        enqueue(root, "do not inject either", Some("held-back")).unwrap();
        let holder = open_private_lock(&root.join(".delivery.lock"), "held test lock").unwrap();
        holder.lock_exclusive().unwrap();
        let fake = FakeAgent::with_pane(&["idle"], "w1:p-cancel-locked");
        let error = drain_with_runtime(
            &fake,
            &target_for("w1:p-cancel-locked"),
            root,
            DrainOptions::default(),
            &CancelRuntime::new(0),
        )
        .expect_err("cancelled delivery remains pending");
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
        // Durable in the queue: still queued, so not safe to resend under a new id (#2874).
        assert!(error.still_queued(), "{error}");
        assert!(!error.safe_to_retry(), "{error}");
        assert!(fake.runs().is_empty());
        assert_eq!(
            pending_prompts(root).expect("pending").len(),
            1,
            "the prompt stays durable in the queue"
        );
    }

    #[test]
    fn an_identified_send_gives_up_at_its_deadline_behind_a_held_queue_lock() {
        // #2036 agentctl-send-timeout-inotify-wait: the identified send's
        // enqueue waits for the queue lock through the send's deadline
        // runtime, so a lock held past the deadline ends the send at the
        // deadline (a zero deadline, so no real wait) with the prompt
        // named and not queued, instead of waiting for hours.
        let directory = TestDirectory::new("send-deadline-enqueue");
        let root = directory.path();
        enqueue(root, "holder prompt", Some("holder-1")).unwrap();
        let _held = agent_queue::queue::lock_delivery(
            root,
            queue_directory_identity(root).unwrap(),
            &agent_queue::fsio::Blocking,
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let error = send_identified_managed(
            &fake,
            &target_for("w1:p1"),
            root,
            "never queued",
            DrainOptions {
                deadline: Some(Duration::ZERO),
                ..DrainOptions::default()
            },
            "deadline-1",
            None,
            &EnqueueStamps::default(),
        )
        .expect_err("the send gives up at its deadline");
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
        assert!(
            error.to_string().contains("deadline-1"),
            "the give-up names the queue id: {error}"
        );
        assert_eq!(
            message_state(root, "deadline-1").unwrap(),
            None,
            "nothing was queued by the given-up send"
        );
        // Nothing queued and nothing typed: the one pending ending that is safe to resend
        // (#2874 agentctl-send-pending-no-recipient).
        assert!(!error.still_queued(), "{error}");
        assert!(error.safe_to_retry(), "{error}");
    }

    #[test]
    fn cancel_during_a_readiness_wait_stays_cancelled_and_is_not_written_back() {
        // #1775 (c): the watcher drain held the record in memory across a
        // long readiness wait; `agentctl cancel` moved it to cancelled/,
        // and the drain's write-back recreated it in inbox/ as pending.
        // The fake cancels on its second pane check — after the drain has
        // loaded the record and dropped the queue lock for its wait — and
        // the caller's runtime is cancelled at the same moment, as the
        // live caller's timeout cancelled it. No wall-clock waits.
        let directory = TestDirectory::new("cancel-during-readiness");
        let root = directory.path().to_path_buf();
        enqueue(&root, "cancel me while waiting", Some("cancel-race-1")).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let fake = FakeAgent::with_pane(&["working"], "w1:p-cancel-race");
        fake.state.lock().unwrap().cancel_on_check = Some((
            root.clone(),
            "cancel-race-1".to_owned(),
            Arc::clone(&cancelled),
        ));
        let result = drain_with_runtime(
            &fake,
            &target_for("w1:p-cancel-race"),
            &root,
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                ..DrainOptions::default()
            },
            &CancellationFlagRuntime { cancelled },
        )
        .expect("the drain completes");
        assert!(
            json_paths(&root.join("inbox")).unwrap().is_empty(),
            "the cancelled prompt is not written back into inbox/: {result:?}"
        );
        assert_eq!(
            message_state(&root, "cancel-race-1").unwrap(),
            Some(QueueMessageState::Cancelled),
            "the prompt stays cancelled, in exactly one phase"
        );
    }

    #[test]
    fn hand_moved_during_a_readiness_wait_stays_cancelled_and_is_not_written_back() {
        // #2022 agentctl-cancel-resurrection: as the #1775 (c) test, but
        // the prompt is retired by hand (moved to cancelled/, no
        // tombstone), as an operator's flush script moves it. The blocked
        // drain waking afterwards must not recreate it in inbox/.
        let directory = TestDirectory::new("hand-move-during-readiness");
        let root = directory.path().to_path_buf();
        enqueue(
            &root,
            "delivered by hand while waiting",
            Some("hand-move-1"),
        )
        .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let fake = FakeAgent::with_pane(&["working"], "w1:p-hand-move");
        fake.state.lock().unwrap().hand_move_on_check = Some((
            root.clone(),
            "hand-move-1".to_owned(),
            Arc::clone(&cancelled),
        ));
        let result = drain_with_runtime(
            &fake,
            &target_for("w1:p-hand-move"),
            &root,
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                ..DrainOptions::default()
            },
            &CancellationFlagRuntime { cancelled },
        )
        .expect("the drain completes");
        assert!(
            json_paths(&root.join("inbox")).unwrap().is_empty(),
            "the hand-moved prompt is not written back into inbox/: {result:?}"
        );
        assert_eq!(
            message_state(&root, "hand-move-1").unwrap(),
            Some(QueueMessageState::Cancelled)
        );
        assert!(fake.runs().is_empty(), "nothing was typed");
    }

    #[test]
    fn a_pending_copy_of_a_cancelled_prompt_is_set_aside_untyped() {
        // #2022: a prompt delivered by hand and moved to cancelled/ left
        // a copy in inbox/ (or a blocked writer recreated one). A drain
        // must set that copy aside, never type it as a duplicate.
        let directory = TestDirectory::new("cancelled-duplicate");
        let root = directory.path().to_path_buf();
        enqueue(&root, "already delivered by hand", Some("dup-1")).unwrap();
        let source = root.join("inbox/dup-1.json");
        let mut document = load_message(&source).unwrap();
        document.insert("delivery_state".to_owned(), json!("cancelled"));
        document.insert("cancel_reason".to_owned(), json!("cancelled"));
        atomic_json(&source, &Value::Object(document)).unwrap();
        let cancelled_dir = root.join("cancelled");
        std::fs::create_dir_all(&cancelled_dir).unwrap();
        std::fs::copy(&source, cancelled_dir.join("dup-1.json")).unwrap();
        // The pending copy again, as a resurrection would leave it.
        let mut pending = load_message(&source).unwrap();
        pending.insert("delivery_state".to_owned(), json!("pending"));
        atomic_json(&source, &Value::Object(pending)).unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target_for("w1:p1"),
            &root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .expect("the drain completes");
        assert!(
            fake.runs().is_empty(),
            "the duplicate was not typed: {result:?}"
        );
        assert!(json_paths(&root.join("inbox")).unwrap().is_empty());
        assert_eq!(
            message_state(&root, "dup-1").unwrap(),
            Some(QueueMessageState::Cancelled)
        );
    }

    #[test]
    fn an_occupied_composer_is_named_and_does_not_wait_out_the_ready_timeout() {
        // #1775 (a)+(b): a pane whose composer holds someone else's draft
        // must fail fast naming the composer, not wait out the readiness
        // timeout behind a lock-of-queue label.
        let directory = TestDirectory::new("composer-occupied");
        let fake = FakeAgent::with_pane(&["staged"], "w1:p-composer-occupied");
        let runtime = FakeRuntime::default();
        let error = send_with_runtime(
            &fake,
            &target_for("w1:p-composer-occupied"),
            directory.path(),
            "typed later",
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("composer occupied"),
            "the error names the composer wait: {error}"
        );
        assert!(
            !error.to_string().contains("waiting for a lock of queue"),
            "the composer wait is not blamed on a queue lock: {error}"
        );
        assert!(
            runtime.monotonic() < Duration::from_secs(60),
            "the wait is bounded, not the full ready timeout: {:?}",
            runtime.monotonic()
        );
    }

    #[test]
    fn a_herdr_failure_during_target_resolution_is_not_blamed_on_the_queue_lock() {
        // #1775 (b): Herdr's own cancellation surfaced through the drain's
        // lock-wait label although no process held the queue lock.
        let directory = TestDirectory::new("herdr-wait-labelled");
        let root = directory.path();
        enqueue(root, "waiting on herdr", Some("herdr-wait-1")).unwrap();
        let fake = FakeAgent::with_pane(&["idle"], "w1:p-herdr-wait");
        fake.state.lock().unwrap().fail_pane_info = true;
        let result = drain_with_runtime(
            &fake,
            &target_for("w1:p-herdr-wait"),
            root,
            DrainOptions::default(),
            &CancelRuntime::new(0),
        )
        .expect("the drain reports the wait as blocked, not as a lock wait");
        let blocked = result.blocked.expect("the wait is reported");
        assert!(
            blocked.contains("cannot invoke Herdr"),
            "the real wait is named: {blocked}"
        );
        assert!(
            !blocked.contains("waiting for a lock of queue"),
            "a Herdr wait is not a queue-lock wait: {blocked}"
        );
    }

    /// The drain's report of a lock wait, whether it came back as an error or as `blocked`.
    fn drain_report(outcome: AgentResult<QueueResult>) -> String {
        match outcome {
            Err(error) => error.to_string(),
            Ok(result) => result
                .blocked
                .clone()
                .unwrap_or_else(|| format!("no blocked report: {result:?}")),
        }
    }

    #[test]
    fn a_wait_for_the_panes_target_lock_is_named_as_that_lock_not_a_queue_lock() {
        // #2575 agentctl-lib-tests-parallel-flake: a drain cancelled, or out of its lock bound,
        // while another sender held the pane's host-wide target lock reported "a lock of queue
        // <path>", a queue lock nobody held. A pane no other test uses keeps this test's own holder
        // the only one. The holder is another thread: a lock the drain's own thread holds counts
        // as held by it (#1723), never as contended.
        let pane = "w1:p-target-lock-named-2575";
        let directory = TestDirectory::new("target-lock-named");
        let root = directory.path();
        enqueue(root, "waits for the pane", Some("target-held-1")).unwrap();
        let fake = FakeAgent::with_pane(&["idle"], pane);
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            // Dropped when this closure ends, by return or by a failed assertion's unwind, so the
            // holder lets go and the scope can join it: a red here fails, it never hangs.
            let release = release_tx;
            scope.spawn(move || {
                let _holder =
                    lock_target(pane, "another sender").expect("the holder takes the lock");
                held_tx.send(()).unwrap();
                let _ = release_rx.recv();
            });
            held_rx.recv().expect("the holder holds the pane's lock");

            // Cancelled while it waits: enough checks to reach the target-lock wait, which then
            // polls until the runtime says cancelled.
            let cancelled = drain_report(drain_with_runtime(
                &fake,
                &target_for(pane),
                root,
                DrainOptions::default(),
                &CancelRuntime::new(1_000),
            ));
            assert!(
                cancelled.contains("cancelled while waiting for the pane's host-wide target lock"),
                "the target-lock wait is named: {cancelled}"
            );
            assert!(
                !cancelled.contains("lock of queue"),
                "a target-lock wait is not a queue-lock wait: {cancelled}"
            );

            // Out of its lock bound: the same lock is named, and the text still marks it
            // retryable.
            let bounded = drain_report(drain_with_runtime(
                &fake,
                &target_for(pane),
                root,
                DrainOptions {
                    lock_timeout: Some(Duration::from_millis(50)),
                    ..DrainOptions::default()
                },
                &FakeRuntime::default(),
            ));
            assert!(
                bounded.contains("the pane's host-wide target lock stayed held for the drain's"),
                "the held lock is named: {bounded}"
            );
            assert!(!bounded.contains("lock of queue"), "{bounded}");
            assert!(pending_retryable(&bounded), "still retryable: {bounded}");
            drop(release);
        });
        assert!(fake.runs().is_empty(), "nothing was typed");
        assert_eq!(
            message_state(root, "target-held-1").unwrap(),
            Some(QueueMessageState::Pending)
        );
    }

    #[test]
    fn pending_reasons_classify_for_the_interrupt_allowlist() {
        // #2683 delta MUST C: only a busy/not-ready pane may be interrupted;
        // lock waits (including a drain yielding to a priority waiter) and
        // everything else must not fire Escape.
        assert_eq!(
            classify_pending(&format!("pane w1:p1 {NOT_READY} 10s; last status=working")),
            PendingReason::NotReady
        );
        assert_eq!(
            classify_pending(&format!(
                "a lock of queue /q {LOCK_BOUND_HELD} 5s lock bound"
            )),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(&format!(
                "agent \"w\" {} 484.8s send deadline",
                LOCKED_BY_ANOTHER_OPERATION
            )),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(YIELDING_TO_A_PRIORITY_WAITER),
            PendingReason::LockWait
        );
        // The wrapper outranks a cancelled-lock inner error, but it is
        // no readiness verdict: it is written only once the deadline
        // passed, and the cancelled lock wait may be that deadline's
        // own doing. The urgent-level test past its total pins the
        // safety argument — deadline expiry, not this classification.
        assert_eq!(
            classify_pending(&format!(
                "{DEADLINE_PASSED_WAITING_READY}; the prompt stays pending: \
                 cancelled while waiting for a lock of queue; nothing was typed"
            )),
            PendingReason::NotReady
        );
        assert_eq!(
            classify_pending(&format!(
                "{DEADLINE_PASSED_WAITING_READY}; the prompt stays pending: \
                 {CANCELLED_WAITING_TARGET_LOCK}"
            )),
            PendingReason::NotReady
        );
        // The wrapper around a held lock is still a lock wait (#2683 d8
        // MUST 1): the drain wraps the lock-bound error verbatim when its
        // deadline also passes, and a key cannot help that wait.
        assert_eq!(
            classify_pending(&format!(
                "{DEADLINE_PASSED_WAITING_READY}; the prompt stays pending: \
                 the pane's host-wide target lock {LOCK_BOUND_HELD} 1s lock bound; \
                 nothing was typed"
            )),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(&format!(
                "{DEADLINE_PASSED_WAITING_READY}: agent \"w\" \
                 {LOCKED_BY_ANOTHER_OPERATION} 1.0s send deadline"
            )),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(&format!(
                "{DEADLINE_PASSED_WAITING_READY}; {YIELDING_TO_A_PRIORITY_WAITER}"
            )),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(&format!("the drain's 0.001s {DRAIN_DEADLINE_PASSED}")),
            PendingReason::NotReady
        );
        // A wait the caller's own deadline cancelled before typing: a Herdr
        // or composer wait is a pane that was not ready; a lock wait is a
        // lock wait, which a key cannot help.
        assert_eq!(
            classify_pending(CANCELLED_WAITING_HERDR),
            PendingReason::NotReady
        );
        assert_eq!(
            classify_pending(CANCELLED_WAITING_COMPOSER),
            PendingReason::NotReady
        );
        assert_eq!(
            classify_pending(CANCELLED_WAITING_TARGET_LOCK),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending(CANCELLED_WAITING_QUEUE_LOCK),
            PendingReason::LockWait
        );
        assert_eq!(
            classify_pending("pane w1:p1 is blocked; answer it in the pane"),
            PendingReason::Other
        );
    }

    #[test]
    fn the_typing_gate_refuses_an_idle_pane_showing_an_approval() {
        // #2683 d8 MUST 2: an idle status alone never types. The gate
        // re-reads the screen under the locks, so an approval dialog on
        // an idle pane is refused as blocked, nothing typed. This fake
        // types through `run` with no submission baseline, so only the
        // gate can refuse here.
        let pane = "w1:p-gate-idle-approval";
        let directory = TestDirectory::new("gate-idle-approval");
        let fake = FakeAgent::with_pane(&["idle"], pane);
        fake.state.lock().unwrap().visible = Some(
            "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes\n"
                .to_owned(),
        );
        let error = send_with_runtime(
            &fake,
            &target_for(pane),
            directory.path(),
            "typed at the approval",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
        assert!(error.to_string().contains("is blocked"), "{error}");
        assert!(
            error.to_string().contains("approval prompt"),
            "the approval is named: {error}"
        );
        assert_eq!(
            classify_pending(&error.to_string()),
            PendingReason::Other,
            "a blocked pane is never an interrupt reason: {error}"
        );
        assert!(fake.runs().is_empty(), "nothing was typed");
        assert_eq!(
            message_state(directory.path(), &error.undelivered().unwrap().message_id).unwrap(),
            Some(QueueMessageState::Pending)
        );
    }

    #[test]
    fn the_typing_gate_refuses_a_working_pane_showing_an_approval() {
        // #2683 d8 MUST 2: a working Codex follow-up classifies the
        // screen it would type into; an approval dialog (which Codex
        // classifies as no form) is blocked, not a readiness timeout an
        // interrupt could act on.
        let pane = "w1:p-gate-working-approval";
        let directory = TestDirectory::new("gate-working-approval");
        let fake = FakeAgent::with_pane(&["working"], pane);
        fake.state.lock().unwrap().visible = Some(
            "Would you like to run the following command?\n  $ rm -rf target\n› 1. Yes\n"
                .to_owned(),
        );
        let error = send_with_runtime(
            &fake,
            &target_for(pane),
            directory.path(),
            "steer at the approval",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                deliver_while_working: true,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
        assert!(error.to_string().contains("is blocked"), "{error}");
        assert!(
            !error.to_string().contains(NOT_READY),
            "a decision pane is not a busy pane: {error}"
        );
        assert_eq!(classify_pending(&error.to_string()), PendingReason::Other);
        assert!(fake.runs().is_empty(), "nothing was typed");
    }

    #[test]
    fn the_typing_gate_refuses_an_opt_in_working_pane_showing_a_permission_prompt() {
        // #2683 d8 MUST 2: the opt-in working branch (Claude Code with
        // `deliver_while_working`) used to return ready unclassified. A
        // permission prompt there is now refused at the gate; a busy
        // non-decision Claude still steers (the while-working tests).
        let pane = "w1:p-gate-optin-permission";
        let directory = TestDirectory::new("gate-optin-permission");
        let fake = FakeAgent::with_pane(&["working"], pane);
        {
            let mut state = fake.state.lock().unwrap();
            state.visible = Some(
                "Bash command\n  rm -rf target\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n"
                    .to_owned(),
            );
            let info = state.infos.get_mut(pane).unwrap();
            info.agent = Some("claude".to_owned());
            info.session_agent = Some("claude".to_owned());
        }
        let mut target = target_for(pane);
        target.session_agent = Some("claude".to_owned());
        target.expected_agent = Some("claude".to_owned());
        let error = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "steer at the permission prompt",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                deliver_while_working: true,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert_eq!(error.outcome(), Some(QueueOutcome::Pending), "{error}");
        assert!(error.to_string().contains("is blocked"), "{error}");
        assert_eq!(classify_pending(&error.to_string()), PendingReason::Other);
        assert!(fake.runs().is_empty(), "nothing was typed");
    }

    /// A Claude Code pane in `status` whose transcript quotes dialog questions above its drawn
    /// input box: reply prose, and the changed-files rows a tool result draws for a file that
    /// another process wrote (#3474 false-approval-prompt).
    fn claude_quoting_dialogs(status: &str) -> (FakeAgent, Target) {
        let screen = crate::submission::fake::FakeScreen::new("claude", status == "working");
        screen.state().transcript = vec![
            "● The lane waits on design approval required before code.".to_owned(),
            "  ⎿  Created notes.txt +2".to_owned(),
            "       1 +Would you like to run the following command?".to_owned(),
            "       2 +Do you want to proceed?".to_owned(),
        ];
        let (fake, target) = working_claude(screen);
        fake.state.lock().expect("fake state").last_state = status.to_owned();
        (fake, target)
    }

    #[test]
    fn a_prompt_is_typed_into_an_idle_claude_whose_transcript_only_quotes_dialogs() {
        // The queue behind such a pane used to stay pending for as long as the rows stayed in
        // the bottom twelve, and a restart waits for an empty queue.
        let directory = TestDirectory::new("gate-quoting-idle");
        let (fake, target) = claude_quoting_dialogs("idle");
        let result = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "past the prose",
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            fake.screen.as_ref().unwrap().state().submitted,
            ["past the prose"]
        );
        assert!(json_paths(&directory.path().join("inbox"))
            .unwrap_or_default()
            .is_empty());
    }

    #[test]
    fn a_follow_up_is_typed_into_a_working_claude_whose_transcript_only_quotes_dialogs() {
        let directory = TestDirectory::new("gate-quoting-working");
        let (fake, target) = claude_quoting_dialogs("working");
        let (signature, _) = readiness_signature(&fake, &target, &while_working());
        assert!(
            signature.starts_with("working:")
                && signature != "working:decision"
                && !signature.contains("error"),
            "{signature}"
        );
        let result = send_with_runtime(
            &fake,
            &target,
            directory.path(),
            "steer past the rows",
            while_working(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(
            fake.screen.as_ref().unwrap().state().queued,
            ["steer past the rows"]
        );
        assert!(json_paths(&directory.path().join("inbox"))
            .unwrap_or_default()
            .is_empty());
    }

    #[test]
    fn the_typing_gate_passes_a_muse_pane_whose_last_reply_names_an_approval() {
        // The 2026-12-27 deadlock on the captured idle screen: the reply row says "approval
        // required", the idle editor is drawn below it, and the gate's own refusal for the
        // real approval form on the same pane is unchanged.
        let pane = "w1:p-gate-muse-prose";
        let fake = FakeAgent::with_pane(&["idle"], pane);
        let idle = include_str!("../testdata/muse-busy/muse-idle.txt").replace(
            "◆ Loop cancelled after tick 35 — it did not finish. ALPHA BETA GAMMA",
            "◆ The lane starts from the fifth revision, with design approval required before code.",
        );
        assert!(idle.contains("approval required before code"));
        {
            let mut state = fake.state.lock().unwrap();
            state.visible = Some(idle);
            let info = state.infos.get_mut(pane).unwrap();
            info.agent = Some("muse".to_owned());
            info.session_agent = Some("muse".to_owned());
        }
        let mut target = target_for(pane);
        target.session_agent = Some("muse".to_owned());
        target.expected_agent = Some("muse".to_owned());
        let info = resolve_target(&fake, &target).unwrap();
        let runtime = FakeRuntime::default();
        refuse_typing_into_blocked_screen(&fake, &info, &runtime).unwrap();
        assert!(!screen_blocks_typing(
            info.agent.as_deref(),
            fake.state.lock().unwrap().visible.as_deref().unwrap()
        ));

        fake.state.lock().unwrap().visible =
            Some(include_str!("../testdata/muse-busy/muse-approval.txt").to_owned());
        let error = refuse_typing_into_blocked_screen(&fake, &info, &runtime).unwrap_err();
        assert!(error.to_string().contains("is blocked"), "{error}");
        assert!(error.to_string().contains("approval prompt"), "{error}");
    }

    #[test]
    fn cancellation_after_injection_quarantines_unknown_outcome() {
        let directory = TestDirectory::new("cancel-after-injection");
        let cancelled = Arc::new(AtomicBool::new(false));
        let fake = FakeAgent::with_cancel_after_run(&["idle"], Arc::clone(&cancelled))
            .on_pane("w1:p-cancel-after");
        let error = send_with_runtime(
            &fake,
            &target_for("w1:p-cancel-after"),
            directory.path(),
            "inject once",
            DrainOptions::default(),
            &CancellationFlagRuntime { cancelled },
        )
        .expect_err("post-injection cancellation is uncertain");
        assert_eq!(error.outcome(), Some(QueueOutcome::PossiblySubmitted));
        assert_eq!(fake.runs(), vec!["inject once"]);
        assert_eq!(
            json_paths(&directory.path().join("failed"))
                .expect("failed artifacts")
                .len(),
            1
        );
    }

    /// Take a queue's delivery lock from outside its drain, once the
    /// drain has released it for typing.
    fn acquire_queue_lock(root: &Path) -> Option<agent_queue::fsio::HeldLock> {
        let lock_file = open_private_lock(&root.join(".delivery.lock"), "held test lock")
            .expect("open queue lock holder");
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match fs2::FileExt::try_lock_exclusive(&lock_file) {
                Ok(()) => return Some(agent_queue::fsio::HeldLock::new(lock_file)),
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => return None,
            }
        }
    }

    /// A send whose submission starts under the paste gate, letting
    /// this test hold the queue lock across the drain's commit retake.
    fn send_typed_then_fail_queue_lock_retake(
        label: &str,
        pane_id: &str,
    ) -> (TestDirectory, GenericTuiAgent, Target, AgentError) {
        let directory = TestDirectory::new(label);
        let root = directory.path().to_path_buf();
        let agent = GenericTuiAgent {
            inner: FakeAgent::with_pane(&["idle"], pane_id),
            tui: crate::unknown_harness::fake::FakeTui::new(),
        };
        // Enter takes the prompt without showing it submitted. The
        // first outcome is therefore unproven, and a later stranded
        // pass has no transcript evidence to call it delivered.
        agent.tui.state().swallow = true;
        let gate = Arc::new(RunGate::default());
        let runtime = PasteGateRuntime {
            clock: FakeRuntime::default(),
            root: root.clone(),
            gate: Arc::clone(&gate),
            gated: AtomicBool::new(false),
            recheck_only: false,
        };
        let target = target_for(pane_id);
        let result = std::thread::scope(|scope| {
            let sender = scope.spawn(|| {
                send_identified_with_runtime(
                    &agent,
                    &target,
                    &root,
                    "typed before the commit lock fails",
                    DrainOptions {
                        ready_timeout: Duration::ZERO,
                        lock_timeout: Some(Duration::from_millis(50)),
                        ..DrainOptions::default()
                    },
                    &runtime,
                    Some("typed-then-locked"),
                )
            });
            let entered = gate.wait_for_entries(1, Duration::from_secs(120));
            let mut holder = None;
            if entered {
                assert_eq!(
                    json_paths(&root.join("inflight")).expect("inflight").len(),
                    1,
                    "the gated submission's item is claimed"
                );
                holder = acquire_queue_lock(&root);
            }
            gate.release();
            let result = sender.join().expect("send thread");
            assert!(entered, "submission never reached its first input");
            assert!(holder.is_some(), "queue lock was not free during typing");
            drop(holder);
            result
        });
        (directory, agent, target, result.unwrap_err())
    }

    #[test]
    fn a_queue_lock_failure_after_typing_is_possibly_submitted_not_pending() {
        let (directory, agent, _target, error) = send_typed_then_fail_queue_lock_retake(
            "lock-failure-after-typing",
            "w1:p-lock-after-typing",
        );
        assert_eq!(
            error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{error}"
        );
        assert_eq!(error.exit_code(), EXIT_TIMEOUT, "{error}");
        assert_ne!(error.exit_code(), 75, "{error}");
        assert!(!error.safe_to_retry(), "{error}");
        let message = error.to_string();
        assert!(message.contains("may already have been typed"), "{message}");
        assert!(message.contains("must not be resent"), "{message}");
        assert!(!message.contains("nothing was typed"), "{message}");
        assert_eq!(
            agent
                .tui
                .state()
                .inputs
                .iter()
                .filter(|input| input.starts_with("paste:"))
                .count(),
            1
        );
        assert_eq!(
            message_state(directory.path(), "typed-then-locked").unwrap(),
            Some(QueueMessageState::Inflight)
        );
    }

    #[test]
    fn a_typed_prompt_whose_commit_lock_failed_is_quarantined_by_the_next_drain_without_retyping() {
        let (directory, agent, target, first_error) = send_typed_then_fail_queue_lock_retake(
            "typed-then-locked-next-drain",
            "w1:p-typed-then-locked",
        );
        assert_eq!(
            first_error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{first_error}"
        );
        assert_eq!(
            message_state(directory.path(), "typed-then-locked").unwrap(),
            Some(QueueMessageState::Inflight)
        );

        let result = drain_with_runtime(
            &agent,
            &target,
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(
            result.outcome,
            QueueOutcome::PossiblySubmitted,
            "{result:?}"
        );
        assert_eq!(result.quarantined, ["typed-then-locked"], "{result:?}");
        assert!(result.delivered.is_empty(), "{result:?}");
        assert_eq!(
            message_state(directory.path(), "typed-then-locked").unwrap(),
            Some(QueueMessageState::Failed)
        );
        let state = agent.tui.state();
        assert_eq!(
            state
                .inputs
                .iter()
                .filter(|input| input.starts_with("paste:"))
                .count(),
            1,
            "the next drain must not type the prompt again: {:?}",
            state.inputs
        );
    }

    struct ScreenTypedThenLocked {
        directory: TestDirectory,
        agent: FakeAgent,
        error: AgentError,
        submitted_at_gate: usize,
        keys_at_gate: usize,
    }

    /// A verified screen submission stopped by the paste gate after
    /// its first input (or, with `recheck_only`, during the delayed
    /// re-check), letting this test hold the queue lock across the
    /// rest of submission and the drain's commit retake.
    fn send_screen_typed_then_fail_queue_lock_retake(
        label: &str,
        pane_id: &str,
        recheck_only: bool,
        put_back_at_gate: bool,
    ) -> ScreenTypedThenLocked {
        let text = "typed before the commit lock fails";
        let directory = TestDirectory::new(label);
        let root = directory.path().to_path_buf();
        let agent =
            FakeAgent::with_screen(crate::submission::fake::FakeScreen::new("claude", false))
                .on_pane(pane_id);
        let gate = Arc::new(RunGate::default());
        let runtime = PasteGateRuntime {
            clock: FakeRuntime::default(),
            root: root.clone(),
            gate: Arc::clone(&gate),
            gated: AtomicBool::new(false),
            recheck_only,
        };
        let target = target_for(pane_id);
        let (error, submitted_at_gate, keys_at_gate) = std::thread::scope(|scope| {
            let sender = scope.spawn(|| {
                send_identified_with_runtime(
                    &agent,
                    &target,
                    &root,
                    text,
                    DrainOptions {
                        ready_timeout: Duration::ZERO,
                        lock_timeout: Some(Duration::from_millis(50)),
                        ..DrainOptions::default()
                    },
                    &runtime,
                    Some("typed-then-locked"),
                )
            });
            let entered = gate.wait_for_entries(1, Duration::from_secs(120));
            let (submitted_at_gate, keys_at_gate) = {
                let state = agent.screen.as_ref().expect("fake screen").state();
                (state.submitted.len(), state.keys.len())
            };
            let mut holder = None;
            if entered {
                assert_eq!(
                    json_paths(&root.join("inflight")).expect("inflight").len(),
                    1,
                    "the gated submission's item is claimed"
                );
                if put_back_at_gate {
                    agent
                        .screen
                        .as_ref()
                        .expect("fake screen")
                        .leave_draft(text);
                }
                holder = acquire_queue_lock(&root);
            }
            gate.release();
            let result = sender.join().expect("send thread");
            assert!(entered, "submission never reached its chosen sleep");
            assert!(holder.is_some(), "queue lock was not free during typing");
            drop(holder);
            (result.unwrap_err(), submitted_at_gate, keys_at_gate)
        });
        ScreenTypedThenLocked {
            directory,
            agent,
            error,
            submitted_at_gate,
            keys_at_gate,
        }
    }

    #[test]
    fn a_queue_lock_failure_after_the_second_enter_is_possibly_submitted_not_pending() {
        let outcome = send_screen_typed_then_fail_queue_lock_retake(
            "lock-failure-after-second-enter",
            "w1:p-lock-after-second-enter",
            false,
            false,
        );
        let error = &outcome.error;
        assert_eq!(
            error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{error}"
        );
        assert_eq!(error.exit_code(), EXIT_TIMEOUT, "{error}");
        assert!(!error.safe_to_retry(), "{error}");
        let inflight =
            json_paths(&outcome.directory.path().join("inflight")).expect("inflight artifacts");
        assert_eq!(inflight.len(), 1);
        let document = read_json(&inflight[0]).unwrap();
        assert!(
            document["second_enter_at"].as_f64().is_some(),
            "second Enter did not run before the retake: {document}"
        );
        let state = outcome.agent.screen.as_ref().expect("fake screen").state();
        assert_eq!(state.pastes.len(), 1);
        assert_eq!(state.submitted, ["typed before the commit lock fails"]);
        assert!(
            state.keys.len() > outcome.keys_at_gate,
            "no submission key followed the paste: {:?}",
            state.keys
        );
    }

    #[test]
    fn a_queue_lock_failure_after_the_delayed_recheck_is_possibly_submitted_not_pending() {
        let outcome = send_screen_typed_then_fail_queue_lock_retake(
            "lock-failure-after-recheck",
            "w1:p-lock-after-recheck",
            true,
            true,
        );
        let error = &outcome.error;
        assert_eq!(
            error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{error}"
        );
        assert_eq!(error.exit_code(), EXIT_TIMEOUT, "{error}");
        assert!(!error.safe_to_retry(), "{error}");
        assert_eq!(outcome.submitted_at_gate, 1);
        assert_eq!(outcome.keys_at_gate, 1);
        let state = outcome.agent.screen.as_ref().expect("fake screen").state();
        assert_eq!(
            state.pastes.len(),
            1,
            "the re-check must submit the put-back paste without typing it again: {:?}",
            state.pastes
        );
        // The first submission started a turn, so the re-check's key
        // queues the put-back prompt behind it instead of taking it
        // as a second submitted turn.
        assert_eq!(state.submitted, ["typed before the commit lock fails"]);
        assert_eq!(state.queued, ["typed before the commit lock fails"]);
        assert!(
            state.keys.len() > outcome.keys_at_gate,
            "the delayed re-check sent no key: {:?}",
            state.keys
        );
    }

    #[test]
    fn a_prompt_submitted_by_the_second_enter_is_delivered_not_quarantined_by_the_next_drain() {
        let outcome = send_screen_typed_then_fail_queue_lock_retake(
            "second-enter-next-drain",
            "w1:p-second-enter-next-drain",
            false,
            false,
        );
        assert_eq!(
            outcome.error.outcome(),
            Some(QueueOutcome::PossiblySubmitted),
            "{}",
            outcome.error
        );
        let inflight =
            json_paths(&outcome.directory.path().join("inflight")).expect("inflight artifacts");
        assert_eq!(inflight.len(), 1);
        let document = read_json(&inflight[0]).unwrap();
        assert!(
            document["second_enter_at"].as_f64().is_some(),
            "second Enter did not run before the retake: {document}"
        );

        let result = drain_with_runtime(
            &outcome.agent,
            &target_for("w1:p-second-enter-next-drain"),
            outcome.directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered, "{result:?}");
        assert_eq!(result.delivered, ["typed-then-locked"], "{result:?}");
        assert!(result.quarantined.is_empty(), "{result:?}");
        assert_eq!(
            message_state(outcome.directory.path(), "typed-then-locked").unwrap(),
            Some(QueueMessageState::Processed)
        );
        let state = outcome.agent.screen.as_ref().expect("fake screen").state();
        assert_eq!(
            state.pastes.len(),
            1,
            "the next drain must not type the prompt again: {:?}",
            state.pastes
        );
        assert_eq!(state.submitted, ["typed before the commit lock fails"]);
    }

    #[test]
    fn cancellation_bounds_binding_delivery_and_target_flock_contention() {
        let directory = TestDirectory::new("cancel-lock-contention");
        let lock_paths = [
            directory.path().join(".binding.lock"),
            directory.path().join(".delivery.lock"),
            target_lock_paths("cancel-lock-contention").expect("target lock paths")[0].clone(),
        ];
        for path in lock_paths {
            if let Some(parent) = path.parent() {
                create_private_directory(parent, "test lock parent", true, true)
                    .expect("lock parent");
            }
            let holder = open_private_lock(&path, "held test lock").expect("open holder");
            holder.lock_exclusive().expect("hold lock");
            let contender = open_private_lock(&path, "contended test lock").expect("contender");
            let runtime = CancelOnSleep::default();
            // The cancelled error is the verdict; how soon it arrives
            // is scheduling, which a loaded host decides.
            let error = lock_exclusive_with_runtime(&contender, &path, "test contention", &runtime)
                .expect_err("contention is cancelled");
            assert!(error.to_string().contains("cancelled"));
        }
    }

    /// A runtime that waits in fake time and runs `on_sleep` at its first sleep, as another
    /// process acting while a drain waits for readiness would.
    struct ActOnSleep {
        clock: FakeRuntime,
        on_sleep: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl AgentRuntime for ActOnSleep {
        fn monotonic(&self) -> Duration {
            self.clock.monotonic()
        }

        fn sleep(&self, duration: Duration) {
            if let Some(action) = self.on_sleep.lock().unwrap().take() {
                action();
            }
            self.clock.sleep(duration);
        }
    }

    #[test]
    fn an_expiring_prompt_goes_to_the_second_inbox_and_is_typed_in_queue_order() {
        let directory = TestDirectory::new("lanes-order");
        let root = directory.path();
        enqueue(root, "first, plain", Some("a-first")).unwrap();
        enqueue_internal(
            root,
            "second, expiring",
            Some("b-second"),
            true,
            Some(now_millis() + 3_600_000),
            false,
            None,
            &SystemRuntime::default(),
            &EnqueueStamps::default(),
            SendKind::Ordinary,
        )
        .unwrap();
        assert!(root.join("inbox.v2/b-second.json").exists());
        assert_eq!(queued_prompts(root).unwrap(), ["a-first", "b-second"]);
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(fake.runs(), ["first, plain", "second, expiring"]);
        assert_eq!(result.delivered, ["a-first", "b-second"]);
        assert!(result.cancelled.is_empty());
        assert_eq!(
            message_state(root, "b-second").unwrap(),
            Some(QueueMessageState::Processed)
        );
        let serialized = serde_json::to_value(&result).unwrap();
        assert!(serialized.get("cancelled").is_none(), "{serialized}");
    }

    #[test]
    fn expired_and_cancelled_prompts_are_set_aside_without_typing() {
        let directory = TestDirectory::new("lanes-set-aside");
        let root = directory.path();
        enqueue_internal(
            root,
            "stale hold",
            Some("hold"),
            true,
            Some(1),
            false,
            None,
            &SystemRuntime::default(),
            &EnqueueStamps::default(),
            SendKind::Ordinary,
        )
        .unwrap();
        enqueue(root, "withdrawn by a tombstone", Some("gone")).unwrap();
        enqueue(root, "still wanted", Some("kept")).unwrap();
        // A drain holds the queue while the tombstone is written, so the drain sets it aside.
        let held = open_private_lock(&root.join(".delivery.lock"), "held test lock").unwrap();
        held.lock_exclusive().unwrap();
        assert_eq!(
            cancel(root, "gone", "lifted").unwrap(),
            CancelOutcome::Pending
        );
        drop(held);
        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(fake.runs(), ["still wanted"]);
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        let mut cancelled = result.cancelled.clone();
        cancelled.sort();
        assert_eq!(cancelled, ["gone", "hold"]);
        let hold = read_json(&root.join("cancelled/hold.json")).unwrap();
        assert_eq!(hold["cancel_reason"], "expired");
        let gone = read_json(&root.join("cancelled/gone.json")).unwrap();
        assert_eq!(gone["cancel_reason"], "cancelled");
        assert_eq!(gone["cancel_detail"], "lifted");
        assert!(gone.get("possibly_submitted").is_none());

        // A send whose own prompt is set aside fails with the reason, and nothing is typed.
        let error = send_identified_with_runtime(
            &fake,
            &target(),
            root,
            "late",
            DrainOptions {
                not_after: Some(1),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
            Some("late"),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("set aside untyped (expired"),
            "{error}"
        );
        assert_eq!(fake.runs(), ["still wanted"]);
    }

    #[test]
    fn a_superseding_send_types_only_the_newest_copy() {
        // #1156 queue-supersede-key at the send/drain level: two queued copies
        // under one key, one unkeyed neighbour; the older copy is set aside
        // at enqueue and never typed.
        let directory = TestDirectory::new("lanes-supersede");
        let root = directory.path();
        let first = queue_identified_managed(
            &target(),
            root,
            "notice v1",
            None,
            Some("notice:worker"),
            Some("notice-1"),
            &EnqueueStamps::default(),
            SendKind::WatcherNotice,
        )
        .expect("queue first");
        assert!(first.superseded.is_empty());
        enqueue(root, "unrelated", Some("plain-1")).unwrap();
        let second = queue_identified_managed(
            &target(),
            root,
            "notice v2",
            None,
            Some("notice:worker"),
            Some("notice-2"),
            &EnqueueStamps::default(),
            SendKind::WatcherNotice,
        )
        .expect("queue second");
        assert_eq!(second.superseded, ["notice-1"]);
        assert!(root.join("inbox.v2/notice-2.json").exists());
        let replaced = read_json(&root.join("cancelled/notice-1.json")).unwrap();
        assert_eq!(replaced["cancel_reason"], "superseded");
        assert_eq!(replaced["superseded_by"], "notice-2");

        let fake = FakeAgent::new(&["idle"]);
        let result = drain_with_runtime(
            &fake,
            &target(),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Delivered);
        assert_eq!(fake.runs(), ["unrelated", "notice v2"]);
        assert!(!result.delivered.contains(&"notice-1".to_owned()));
    }

    #[test]
    fn a_tombstone_written_while_the_drain_waits_for_readiness_is_honoured() {
        let directory = TestDirectory::new("lanes-late-tombstone");
        let root = directory.path().to_path_buf();
        enqueue(&root, "cancelled while waiting", Some("waiting")).unwrap();
        // Codex takes follow-ups while working, so an unknown status is what makes it wait.
        let fake = FakeAgent::new(
            &["unknown"; 8]
                .into_iter()
                .chain(["idle"])
                .collect::<Vec<_>>(),
        );
        let tombstone_root = root.clone();
        let runtime = ActOnSleep {
            clock: FakeRuntime::default(),
            on_sleep: Mutex::new(Some(Box::new(move || {
                // Since #1480 the waiting drain holds no queue lock, so the
                // tombstone's writer sets the item aside itself at once.
                assert_eq!(
                    cancel(&tombstone_root, "waiting", "superseded").unwrap(),
                    CancelOutcome::SetAside
                );
            }))),
        };
        let result = drain_with_runtime(
            &fake,
            &target(),
            &root,
            DrainOptions {
                ready_timeout: Duration::from_secs(5),
                ..DrainOptions::default()
            },
            &runtime,
        )
        .unwrap();
        assert!(
            fake.runs().is_empty(),
            "the prompt was typed: {:?}; tombstone {}; sleeps left {}",
            fake.runs(),
            root.join("cancel/waiting.json").exists(),
            runtime.on_sleep.lock().unwrap().is_some()
        );
        assert_eq!(result.cancelled, ["waiting"]);
        assert_eq!(
            message_state(&root, "waiting").unwrap(),
            Some(QueueMessageState::Cancelled)
        );
    }

    #[test]
    fn a_bounded_drain_stops_at_its_item_limit_deadline_or_lock_timeout() {
        // A pane of its own (see `target_for`): the fake clock never
        // really waits, so on the shared pane the unbounded drains
        // below would spin behind another test's target lock.
        let pane = "w1:p-bounded-drain";
        let directory = TestDirectory::new("bounded-drain");
        let root = directory.path();
        for (id, text) in [("one", "first"), ("two", "second"), ("three", "third")] {
            enqueue(root, text, Some(id)).unwrap();
        }
        let fake = FakeAgent::with_pane(&["idle"], pane);
        let result = drain_with_runtime(
            &fake,
            &target_for(pane),
            root,
            DrainOptions {
                max_items: Some(1),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(fake.runs(), ["first"]);
        assert_eq!(result.outcome, QueueOutcome::Pending);
        assert!(result.blocked.as_deref().unwrap().contains("limit"));
        assert_eq!(result.pending, ["three", "two"]);

        let result = drain_with_runtime(
            &fake,
            &target_for(pane),
            root,
            DrainOptions {
                deadline: Some(Duration::ZERO),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(fake.runs(), ["first"], "nothing starts past the deadline");
        assert!(result.blocked.as_deref().unwrap().contains("deadline"));

        let holder = open_private_lock(&root.join(".delivery.lock"), "held test lock").unwrap();
        holder.lock_exclusive().unwrap();
        let error = drain_with_runtime(
            &fake,
            &target_for(pane),
            root,
            DrainOptions {
                lock_timeout: Some(Duration::from_millis(50)),
                ..DrainOptions::default()
            },
            &FakeRuntime::default(),
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(error.to_string().contains("lock bound"), "{error}");
        drop(holder);
        let result = drain_with_runtime(
            &fake,
            &target_for(pane),
            root,
            DrainOptions::default(),
            &FakeRuntime::default(),
        )
        .unwrap();
        assert_eq!(fake.runs(), ["first", "second", "third"]);
        assert_eq!(result.outcome, QueueOutcome::Delivered);
    }

    #[test]
    fn blocked_agent_is_pending_without_injection() {
        let directory = TestDirectory::new("blocked");
        let fake = FakeAgent::new(&["blocked"]);
        let error = send(
            &fake,
            &target(),
            directory.path(),
            "do not type",
            DrainOptions::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("agentctl prompts NAME"));
        assert!(error.to_string().contains("agentctl answer NAME"));
        assert!(matches!(error, AgentError::Pending(_)));
        assert!(fake.runs().is_empty());
    }

    #[test]
    fn paste_tracking_runtime_stamps_the_inflight_item_once() {
        let directory = TestDirectory::new("paste-tracking");
        let path = directory.path().join("item.json");
        let mut document = Map::new();
        document.insert("text".to_owned(), json!("prompt"));
        document.insert("paste_tracking".to_owned(), json!(true));
        atomic_json(&path, &Value::Object(document.clone())).unwrap();
        let runtime = SystemRuntime::default();
        let tracking = PasteTrackingRuntime {
            inner: &runtime,
            inflight_path: path.clone(),
            document: std::cell::RefCell::new(document),
            paste_label: std::cell::RefCell::new(None),
            stranded: false,
            working_timeout: None,
        };
        tracking.input_started();
        let stamped = load_message(&path).unwrap();
        let first = stamped["paste_started_at"].as_f64().expect("stamped");
        tracking.input_started();
        let restamped = load_message(&path).unwrap();
        assert_eq!(restamped["paste_started_at"].as_f64(), Some(first));
    }

    #[test]
    fn a_prompt_the_transcript_proves_taken_is_delivered_never_quarantined() {
        // #1882 agentctl-false-failed-deliveries: screen verification gave up
        // after typing (the run failed, or the working wait timed out), but
        // the harness transcript records the prompt as an accepted user turn.
        for failure in ["run", "wait"] {
            let directory = TestDirectory::new("transcript-proof");
            let fake = FakeAgent::new(&["idle"]);
            {
                let mut state = fake.state.lock().unwrap();
                state.fail_run = failure == "run";
                state.fail_wait = failure == "wait";
                state.transcript_proof =
                    Some("the fake transcript records the prompt as a user turn".to_owned());
            }
            let result = send(
                &fake,
                &target(),
                directory.path(),
                "only once",
                DrainOptions::default(),
            )
            .unwrap();
            assert_eq!(result.outcome, QueueOutcome::Delivered, "{failure}");
            assert_eq!(result.delivered.len(), 1, "{failure}");
            assert!(result.quarantined.is_empty(), "{failure}");
            // Typed exactly once: the proof never causes a retype.
            assert_eq!(fake.runs(), ["only once"], "{failure}");
            let processed = json_paths(&directory.path().join("processed")).unwrap();
            assert_eq!(processed.len(), 1, "{failure}");
            let document = read_json(&processed[0]).unwrap();
            assert_eq!(
                document["transcript_proof"],
                "the fake transcript records the prompt as a user turn",
                "{failure}"
            );
            assert_eq!(document["delivery_state"], "queued", "{failure}");
            assert_eq!(document["verified_submission"], true, "{failure}");
            assert!(
                json_paths(&directory.path().join("failed"))
                    .unwrap()
                    .is_empty(),
                "{failure}"
            );
        }
    }

    #[test]
    fn a_processed_record_carrying_transcript_proof_still_loads() {
        // Forward compatibility (#809/#813 via #1882): queue records are
        // free-form documents an older build reads by the keys it knows, so a
        // processed record carrying the newer `transcript_proof` key loads
        // unchanged for a reader that has never heard of it.
        let directory = TestDirectory::new("transcript-proof-compat");
        let path = directory.path().join("processed.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "id": "m1",
                "text": "hello",
                "delivery_state": "queued",
                "confirmed_at": 1.0,
                "transcript_proof": "the harness journal records the prompt accepted",
            })
            .to_string(),
        )
        .unwrap();
        let document = agent_queue::queue::load_message(&path).unwrap();
        assert_eq!(document["delivery_state"], "queued");
        assert_eq!(document["text"], "hello");
    }

    #[test]
    fn post_injection_failures_are_quarantined_once_as_possibly_submitted() {
        for failure in ["run", "wait"] {
            let directory = TestDirectory::new(failure);
            let fake = FakeAgent::new(&["idle"]);
            {
                let mut state = fake.state.lock().unwrap();
                state.fail_run = failure == "run";
                state.fail_wait = failure == "wait";
            }
            let error = send(
                &fake,
                &target(),
                directory.path(),
                "only once",
                DrainOptions::default(),
            )
            .unwrap_err();
            assert_eq!(error.exit_code(), 76);
            assert_eq!(error.outcome(), Some(QueueOutcome::PossiblySubmitted));
            assert!(!error.safe_to_retry());
            let artifact = &error.undelivered().expect("ambiguous details").artifact;
            let document = read_json(artifact).unwrap();
            assert_eq!(document["possibly_submitted"], true);
            assert_eq!(document["delivery_attempts"], 1);
            assert_eq!(fake.runs(), ["only once"]);
            assert!(json_paths(&directory.path().join("inflight"))
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn a_chat_prompt_waiting_in_the_queue_says_how_late_it_is_when_typed() {
        // Queued 30 seconds after its message was written, at 2026-10-07T12:45:00Z, and typed
        // an hour and twelve minutes after it, once the busy coordinator became ready.
        let directory = TestDirectory::new("retimed");
        crate::prompt_time::test_clock::set(1_791_377_130_000, -4 * 3_600, "EDT");
        let marked = crate::prompt_time::deferred("2026-10-07T12:45:00Z", "The user's request.");
        let identifier = enqueue(directory.path(), &marked, Some("chat-retimed")).unwrap();
        let queued = read_json(&directory.path().join(format!("inbox/{identifier}.json"))).unwrap();
        assert_eq!(
            queued["text"],
            "Sent 2026.10.07:08:45 EDT. The user's request."
        );
        assert_eq!(queued["sent_at"], "2026-10-07T12:45:00Z");
        crate::prompt_time::test_clock::set(1_791_381_420_000, -4 * 3_600, "EDT");
        let fake = FakeAgent::new(&["idle"]);
        let result = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(result.delivered, [identifier]);
        assert_eq!(
            fake.runs(),
            ["Sent 2026.10.07:08:45 EDT, delivered 1 h 12 min later. The user's request."]
        );
    }

    #[test]
    fn restart_quarantines_inflight_without_resubmission() {
        let directory = TestDirectory::new("restart");
        let identifier = enqueue(directory.path(), "at most once", Some("000000000007")).unwrap();
        fs::rename(
            directory.path().join("inbox/000000000007.json"),
            directory.path().join("inflight/000000000007.json"),
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(result.outcome, QueueOutcome::PossiblySubmitted);
        assert_eq!(result.quarantined, [identifier]);
        assert!(fake.runs().is_empty());
        assert!(directory
            .path()
            .join("failed/000000000007.json.error")
            .is_file());
    }

    #[test]
    fn malformed_fifo_head_preserves_raw_and_does_not_block_valid_prompt() {
        let directory = TestDirectory::new("malformed");
        prepare(directory.path()).unwrap();
        let raw = b"{not json\n";
        fs::write(directory.path().join("inbox/000000000001.json"), raw).unwrap();
        fs::write(
            directory.path().join("inbox/000000000002.json"),
            br#"{"id":[],"text":"invalid id"}
"#,
        )
        .unwrap();
        fs::write(
            directory.path().join("inbox/000000000003.json"),
            br#"{"id":"good","text":"deliver me"}
"#,
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(
            fs::read(directory.path().join("failed/000000000001.json")).unwrap(),
            raw
        );
        let metadata = read_json(&directory.path().join("failed/000000000001.json.error")).unwrap();
        assert_eq!(metadata["outcome"], "invalid_message");
        assert!(directory.path().join("failed/000000000002.json").is_file());
        assert_eq!(result.quarantined, ["000000000001", "000000000002"]);
        assert_eq!(result.delivered, ["good"]);
        assert_eq!(fake.runs(), ["deliver me"]);
    }

    #[test]
    fn queue_binding_refuses_a_different_session_without_moving_prompt() {
        let directory = TestDirectory::new("binding");
        let fake = FakeAgent::new(&["working"]);
        let first = send(
            &fake,
            &target(),
            directory.path(),
            "bound prompt",
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
        );
        assert!(matches!(first, Err(AgentError::Pending(_))));
        let mut different = target();
        different.session_value = Some("different".to_owned());
        let error =
            drain(&fake, &different, directory.path(), DrainOptions::default()).unwrap_err();
        assert!(error.to_string().contains("bound to"));
        let pending = json_paths(&directory.path().join("inbox")).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(fs::read_to_string(&pending[0])
            .unwrap()
            .contains("bound prompt"));
    }

    // #734 chat-status-disagreement: a terminated runtime ends every wait that polls it,
    // so a drain or send waiting on a lock or an idle state reports and releases its locks.
    #[test]
    fn a_terminated_system_runtime_cancels_its_waits() {
        let runtime = SystemRuntime::default();
        assert!(!runtime.cancelled());
        runtime.note_terminated();
        assert!(runtime.cancelled());
        let bounded = UntilRuntime::after(&runtime, Duration::from_secs(600));
        assert!(bounded.cancelled());
        // Another runtime is unaffected: termination is per-process only through the
        // installed handler, never through a neighbour's flag.
        assert!(
            !SystemRuntime::default().cancelled()
                || terminated_flag().load(std::sync::atomic::Ordering::Relaxed)
        );
    }

    #[test]
    fn status_is_read_only_and_read_falls_back_from_empty_unwrapped_source() {
        let parent = TestDirectory::new("status");
        let root = parent.path().join("absent");
        let fake = FakeAgent::new(&["idle"]);
        fake.state.lock().unwrap().unwrapped_empty = true;
        let snapshot = status(&fake, &target(), &root).unwrap();
        assert!(snapshot.pending.is_empty());
        assert!(snapshot.inflight.is_empty());
        assert!(snapshot.failed.is_empty());
        assert!(!root.exists());
        assert_eq!(read(&fake, &target(), 17).unwrap(), "agent transcript\n");
        assert_eq!(
            fake.state.lock().unwrap().reads,
            ["recent-unwrapped", "recent"]
        );
    }

    #[test]
    fn read_capture_reads_only_the_screen_of_a_pane_that_keeps_no_scrollback() {
        let scroll = |max_offset_from_bottom| crate::client::PaneScroll {
            offset_from_bottom: 0,
            max_offset_from_bottom,
            viewport_rows: 52,
        };
        // Herdr reports no scrollback for Claude Code, which redraws one screen in place. Some
        // for a program such as Codex that writes into the scrollback, and none from an older
        // Herdr, which leaves the reads as they were.
        for (reported, reads) in [
            (Some(scroll(0)), &["visible"][..]),
            (Some(scroll(120)), &["recent-unwrapped", "recent"][..]),
            (None, &["recent-unwrapped", "recent"][..]),
        ] {
            let fake = FakeAgent::new(&["idle"]);
            {
                let mut state = fake.state.lock().unwrap();
                state.unwrapped_empty = true;
                state.infos.get_mut("w1:p1").unwrap().scroll = reported;
            }
            assert_eq!(
                read_capture(&fake, &target(), 17).unwrap(),
                "agent transcript\n"
            );
            assert_eq!(fake.state.lock().unwrap().reads, reads, "{reported:?}");
            // The `agentctl read` command keeps reading recent rows, which a person may want.
            fake.state.lock().unwrap().reads.clear();
            read(&fake, &target(), 17).unwrap();
            assert_eq!(
                fake.state.lock().unwrap().reads,
                ["recent-unwrapped", "recent"]
            );
        }
    }

    // #1372 chat-stale-prompt-wedges-inbox: status names the oldest pending chat
    // prompt's age so other senders can cap their deferral instead of waiting
    // forever. queued_at is fixed text, so the age needs no wall clock.
    #[test]
    fn status_counts_an_inbox_v2_item_as_pending() {
        // #1775 (b): status said "nothing pending" while an item sat in a
        // pending lane; every lane a drain may type from counts.
        let directory = TestDirectory::new("status-v2-pending");
        prepare(directory.path()).unwrap();
        bind_queue(directory.path(), &target()).unwrap();
        queue_at(&directory, "note-1", "900", "agent note");
        let v2 = directory.path().join("inbox.v2");
        fs::create_dir_all(&v2).unwrap();
        fs::write(
            v2.join("note-2.json"),
            r#"{"id":"note-2","text":"later note","queued_at":950,"delivery_attempts":0}"#,
        )
        .unwrap();
        let fake = FakeAgent::new(&["working"]);
        let snapshot = status(&fake, &target(), directory.path()).unwrap();
        assert_eq!(snapshot.pending, ["note-1", "note-2"]);
    }

    #[test]
    fn status_reports_the_oldest_pending_chat_prompts_age() {
        let directory = TestDirectory::new("status-chat-age");
        prepare(directory.path()).unwrap();
        bind_queue(directory.path(), &target()).unwrap();
        let chat = chat_request_id('b');
        queue_at(&directory, "note-1", "900", "agent note");
        queue_at(&directory, &chat, "100", "owner asks");
        queue_at(&directory, &chat_request_id('c'), "500", "owner asks again");
        let fake = FakeAgent::new(&["working"]);
        let snapshot = status(&fake, &target(), directory.path()).unwrap();
        assert_eq!(snapshot.oldest_pending_chat_queued_at_millis, Some(100_000));
        let age = snapshot.oldest_pending_chat_age_seconds.expect("chat age");
        assert!(age >= 800, "age {age} must reach back to queued_at 100s");
        // #1479: the oldest pending prompt of any kind, here the same owner item.
        assert_eq!(snapshot.oldest_pending_queued_at_millis, Some(100_000));
        assert!(snapshot.oldest_pending_age_seconds.expect("age") >= 800);
    }

    #[test]
    fn status_reports_the_oldest_pending_age_for_agent_items_too() {
        // #1479: with no owner item waiting, the oldest agent item still ages.
        let directory = TestDirectory::new("status-any-age");
        prepare(directory.path()).unwrap();
        bind_queue(directory.path(), &target()).unwrap();
        queue_at(&directory, "note-1", "900", "newer note");
        queue_at(&directory, "note-0", "100", "oldest note");
        let fake = FakeAgent::new(&["working"]);
        let snapshot = status(&fake, &target(), directory.path()).unwrap();
        assert_eq!(snapshot.oldest_pending_chat_queued_at_millis, None);
        assert_eq!(snapshot.oldest_pending_queued_at_millis, Some(100_000));
        assert!(snapshot.oldest_pending_age_seconds.expect("age") >= 800);
    }

    #[test]
    fn status_rejects_unsafe_existing_queue_without_mutating_it() {
        let parent = TestDirectory::new("status-safety");
        let root = parent.path().join("queue");
        prepare(&root).unwrap();
        bind_queue(&root, &target()).unwrap();
        let fake = FakeAgent::new(&["idle"]);

        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let error = status(&fake, &target(), &root).unwrap_err();
        assert!(error.to_string().contains("not private"));
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o755
        );

        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(root.join("target.json"), fs::Permissions::from_mode(0o644)).unwrap();
        let error = status(&fake, &target(), &root).unwrap_err();
        assert!(error.to_string().contains("unsafe JSON artifact"));

        fs::set_permissions(root.join("target.json"), fs::Permissions::from_mode(0o600)).unwrap();
        let link = parent.path().join("queue-link");
        symlink(&root, &link).unwrap();
        let error = status(&fake, &target(), &link).unwrap_err();
        assert!(error.to_string().contains("unsafe queue directory"));
    }

    #[test]
    fn existing_python_subagent_message_shape_is_accepted() {
        let directory = TestDirectory::new("legacy");
        prepare(directory.path()).unwrap();
        fs::write(
            directory.path().join("inbox/000000000007.json"),
            br#"{"seq":7,"text":"legacy fifo","tui_delivery_attempts":0}
"#,
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let result = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(result.delivered, ["000000000007"]);
        assert_eq!(fake.runs(), ["legacy fifo"]);
        assert!(directory
            .path()
            .join("processed/000000000007.json")
            .is_file());
    }

    /// Writes one inbox entry as `enqueue` would, with the given `queued_at`.
    fn queue_at(directory: &TestDirectory, name: &str, queued_at: &str, text: &str) {
        fs::write(
            directory.path().join(format!("inbox/{name}.json")),
            format!(
                r#"{{"id":"{name}","text":"{text}","queued_at":{queued_at},"delivery_attempts":0}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn drain_types_the_inbox_in_queue_order_not_file_name_order() {
        // A chat request's file is named for its key, a hash, so names sort in no useful order.
        // Here they sort opposite to the queue times, and two entries share a time.
        let directory = TestDirectory::new("queue-order");
        prepare(directory.path()).unwrap();
        queue_at(&directory, "chat-d", "100.5", "first");
        queue_at(&directory, "chat-c", "200", "second");
        queue_at(&directory, "chat-a", "300", "third");
        queue_at(&directory, "chat-b", "300.0", "fourth");
        let fake = FakeAgent::new(&["idle"]);
        let result = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(fake.runs(), ["first", "second", "third", "fourth"]);
        assert_eq!(result.delivered, ["chat-d", "chat-c", "chat-a", "chat-b"]);
        assert!(result.pending.is_empty());
    }

    #[test]
    fn negative_zero_and_zero_are_one_queue_time() {
        // Python compares -0.0 and 0.0 as equal, so both editions order the two by name.
        let directory = TestDirectory::new("queue-order-zero");
        prepare(directory.path()).unwrap();
        queue_at(&directory, "chat-a", "0.0", "first");
        queue_at(&directory, "chat-b", "-0.0", "second");
        let fake = FakeAgent::new(&["idle"]);
        drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(fake.runs(), ["first", "second"]);
    }

    #[test]
    fn a_held_oldest_prompt_holds_newer_prompts_whose_names_sort_first() {
        let directory = TestDirectory::new("queue-order-held");
        prepare(directory.path()).unwrap();
        queue_at(&directory, "chat-zzz", "100", "oldest");
        queue_at(&directory, "chat-aaa", "200", "middle");
        queue_at(&directory, "chat-mmm", "300", "newest");
        let busy = FakeAgent::new(&["working"]);
        let held = drain(
            &busy,
            &target(),
            directory.path(),
            DrainOptions {
                ready_timeout: Duration::ZERO,
                ..DrainOptions::default()
            },
        )
        .unwrap();
        assert_eq!(held.outcome, QueueOutcome::Pending);
        assert!(held.delivered.is_empty());
        assert!(busy.runs().is_empty());
        let inbox = directory.path().join("inbox");
        let oldest = read_json(&inbox.join("chat-zzz.json")).unwrap();
        assert_eq!(oldest["delivery_state"], "pending");
        assert!(oldest.get("delivery_error").is_some());
        for name in ["chat-aaa", "chat-mmm"] {
            let entry = read_json(&inbox.join(format!("{name}.json"))).unwrap();
            assert!(entry.get("delivery_state").is_none(), "{name}: {entry}");
        }

        let idle = FakeAgent::new(&["idle"]);
        let result = drain(&idle, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(idle.runs(), ["oldest", "middle", "newest"]);
        assert_eq!(result.delivered, ["chat-zzz", "chat-aaa", "chat-mmm"]);
    }

    #[test]
    fn an_entry_without_a_numeric_queue_time_comes_before_every_timed_entry() {
        // The subagent message shape numbers its file names in sequence and records
        // `queued_at` as text, if at all, so it cannot be placed by time; nor can a `queued_at`
        // that is true or null. The timed entry is queued at time 0, so an untimed entry taken
        // as queued at time 0 would follow it by name.
        for (label, queued_at) in [
            ("absent", None),
            ("text", Some(r#""2026-10-03T10:00:00Z""#)),
            ("bool", Some("true")),
            ("null", Some("null")),
        ] {
            let directory = TestDirectory::new(&format!("queue-order-{label}"));
            prepare(directory.path()).unwrap();
            queue_at(&directory, "chat-a", "0", "timed");
            let untimed = match queued_at {
                Some(queued_at) => format!(r#"{{"text":"untimed","queued_at":{queued_at}}}"#),
                None => r#"{"seq":9,"text":"untimed","tui_delivery_attempts":0}"#.to_owned(),
            };
            fs::write(directory.path().join("inbox/chat-z.json"), untimed).unwrap();
            let fake = FakeAgent::new(&["idle"]);
            drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
            assert_eq!(fake.runs(), ["untimed", "timed"], "{label}");
        }
    }

    #[test]
    fn entries_without_a_numeric_queue_time_go_first_by_file_name() {
        let directory = TestDirectory::new("queue-order-untimed-names");
        prepare(directory.path()).unwrap();
        queue_at(&directory, "chat-a", "0", "timed");
        fs::write(
            directory.path().join("inbox/chat-y.json"),
            r#"{"text":"untimed y"}"#,
        )
        .unwrap();
        fs::write(
            directory.path().join("inbox/chat-z.json"),
            r#"{"text":"untimed z","queued_at":"2026-10-03T10:00:00Z"}"#,
        )
        .unwrap();
        let fake = FakeAgent::new(&["idle"]);
        drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap();
        assert_eq!(fake.runs(), ["untimed y", "untimed z", "timed"]);
    }

    #[test]
    fn message_ids_and_queue_files_cannot_escape_the_private_root() {
        let directory = TestDirectory::new("ids");
        for identifier in ["../escape", "/absolute", "bad space", "é", "", ".hidden"] {
            let error = enqueue(directory.path(), "message", Some(identifier)).unwrap_err();
            assert!(error.to_string().contains("message id must"));
        }
        let identifier = "a".repeat(256);
        assert!(enqueue(directory.path(), "message", Some(&identifier)).is_err());
        assert!(!directory.0.parent().unwrap().join("escape.json").exists());

        let accepted = enqueue(directory.path(), "message", Some("A.good_id-7")).unwrap();
        assert_eq!(accepted, "A.good_id-7");
        assert!(enqueue(directory.path(), "other", Some("A.good_id-7"))
            .unwrap_err()
            .to_string()
            .contains("already exists"));
    }

    #[test]
    fn exact_message_state_reconciles_without_directory_scan() {
        let directory = TestDirectory::new("message-state");
        enqueue(directory.path(), "task", Some("chat-request-1")).unwrap();
        assert_eq!(
            message_state(directory.path(), "chat-request-1").unwrap(),
            Some(QueueMessageState::Pending)
        );
        assert_eq!(message_state(directory.path(), "absent").unwrap(), None);

        let directories = QueueDirectories::new(directory.path());
        transition(
            &directories.inbox.join("chat-request-1.json"),
            &directories.processed.join("chat-request-1.json"),
        )
        .unwrap();
        assert_eq!(
            message_state(directory.path(), "chat-request-1").unwrap(),
            Some(QueueMessageState::Processed)
        );
    }

    #[test]
    fn a_withdrawn_prompt_is_never_typed_and_its_identifier_can_be_queued_again() {
        let directory = TestDirectory::new("withdraw");
        let runtime = FakeRuntime::default();
        assert!(
            !withdraw(directory.path(), "reminder-1", &runtime).unwrap(),
            "a queue that does not exist yet holds nothing to take back"
        );
        enqueue(directory.path(), "take me back", Some("reminder-1")).unwrap();
        assert!(withdraw(directory.path(), "reminder-1", &runtime).unwrap());
        assert_eq!(message_state(directory.path(), "reminder-1").unwrap(), None);
        assert!(!withdraw(directory.path(), "reminder-1", &runtime).unwrap());
        let fake = FakeAgent::new(&["idle"]);
        let drained = drain_with_runtime(
            &fake,
            &target(),
            directory.path(),
            DrainOptions::default(),
            &runtime,
        )
        .unwrap();
        assert!(drained.delivered.is_empty(), "{drained:?}");
        assert!(fake.state.lock().unwrap().runs.is_empty(), "nothing typed");

        // The identifier is free again, and a prompt the queue has typed is left as it is.
        let fake = FakeAgent::new(&["idle"]);
        send_identified_with_runtime(
            &fake,
            &target(),
            directory.path(),
            "queued again",
            DrainOptions::default(),
            &runtime,
            Some("reminder-1"),
        )
        .unwrap();
        assert!(!withdraw(directory.path(), "reminder-1", &runtime).unwrap());
        assert_eq!(
            message_state(directory.path(), "reminder-1").unwrap(),
            Some(QueueMessageState::Processed)
        );
        assert_eq!(fake.state.lock().unwrap().runs, ["queued again"]);
    }

    #[test]
    fn a_withdrawal_waits_while_a_drain_holds_the_delivery_lock_and_ends_when_cancelled() {
        let directory = TestDirectory::new("withdraw-locked");
        enqueue(directory.path(), "take me back", Some("reminder-2")).unwrap();
        let lock_path = directory.path().join(".delivery.lock");
        let holder = open_private_lock(&lock_path, "test delivery lock").unwrap();
        FileExt::lock_exclusive(&holder).unwrap();
        let error = withdraw(directory.path(), "reminder-2", &CancelRuntime::new(0)).unwrap_err();
        assert!(
            error.to_string().contains("cancelled while waiting"),
            "{error}"
        );
        assert_eq!(
            message_state(directory.path(), "reminder-2").unwrap(),
            Some(QueueMessageState::Pending),
            "a withdrawal that gave up left the prompt where it was"
        );
        let started = Instant::now();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            FileExt::unlock(&holder).unwrap();
        });
        assert!(withdraw(directory.path(), "reminder-2", &SystemRuntime::default()).unwrap());
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "the withdrawal waited for the lock"
        );
        release.join().unwrap();
        assert_eq!(message_state(directory.path(), "reminder-2").unwrap(), None);
    }

    /// A Claude Code pane that Herdr reports `idle`, drawn by `screen`, and its target.
    fn idle_claude(screen: crate::submission::fake::FakeScreen) -> (FakeAgent, Target) {
        let (fake, target) = working_claude(screen);
        fake.state.lock().expect("fake state").last_state = "idle".to_owned();
        (fake, target)
    }

    #[test]
    fn a_prompt_an_idle_agent_never_accepts_is_taken_back_only_when_its_sender_asks() {
        let options = DrainOptions {
            ready_timeout: Duration::ZERO,
            max_attempts: 1,
            ..DrainOptions::default()
        };
        let directory = TestDirectory::new("idle-unaccepted");
        let screen = crate::submission::fake::FakeScreen::new("claude", false);
        screen.state().drop_submit_keys = true;
        let (fake, target) = idle_claude(screen);
        let runtime = FakeRuntime::default();
        let asking = WithdrawUnacceptedRuntime::new(&runtime, "reminder-3");
        let error = send_identified_with_runtime(
            &fake,
            &target,
            directory.path(),
            "never accepted",
            options.clone(),
            &asking,
            Some("reminder-3"),
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(
            error.to_string().contains("taken back out of the composer"),
            "{error}"
        );
        assert_eq!(
            message_state(directory.path(), "reminder-3").unwrap(),
            Some(QueueMessageState::Pending)
        );
        assert!(fake.screen.as_ref().unwrap().state().composer.is_empty());

        // Another prompt typed through the same runtime is left staged, as without it.
        let directory = TestDirectory::new("idle-unaccepted-other");
        let screen = crate::submission::fake::FakeScreen::new("claude", false);
        screen.state().drop_submit_keys = true;
        let (fake, target) = idle_claude(screen);
        let error = send_identified_with_runtime(
            &fake,
            &target,
            directory.path(),
            "someone else's prompt",
            options,
            &asking,
            Some("request-1"),
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), 75, "{error}");
        assert!(error.to_string().contains("NOT submitted"), "{error}");
        assert_eq!(
            fake.screen.as_ref().unwrap().state().composer,
            "someone else's prompt"
        );
    }

    #[test]
    fn queue_directories_tighten_legacy_modes_but_reject_symlinks() {
        let parent = TestDirectory::new("directory-safety");
        let root = parent.path().join("queue");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        enqueue(&root, "legacy", Some("legacy")).unwrap();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for directory in QueueDirectories::new(&root).all() {
            assert_eq!(
                fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        let symlink_root = parent.path().join("queue-link");
        symlink(&root, &symlink_root).unwrap();
        let error = enqueue(&symlink_root, "unsafe", Some("unsafe")).unwrap_err();
        assert!(error.to_string().contains("unsafe queue directory"));
    }

    #[test]
    fn planted_delivery_lock_symlink_is_refused_without_touching_target() {
        let directory = TestDirectory::new("lock-symlink");
        enqueue(directory.path(), "queued", Some("queued")).unwrap();
        let victim = directory.path().join("victim");
        fs::write(&victim, b"unchanged").unwrap();
        fs::remove_file(directory.path().join(".delivery.lock")).unwrap();
        symlink(&victim, directory.path().join(".delivery.lock")).unwrap();
        let fake = FakeAgent::new(&["idle"]);
        let error = drain(&fake, &target(), directory.path(), DrainOptions::default()).unwrap_err();
        assert!(error.to_string().contains("queue delivery lock"));
        assert_eq!(fs::read(&victim).unwrap(), b"unchanged");
        assert!(fake.runs().is_empty());
    }

    fn queue_artifacts(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, path: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(path).expect("read fixture directory") {
                let path = entry.expect("fixture entry").path();
                if path.is_dir() {
                    visit(root, &path, files);
                } else {
                    files.insert(
                        path.strip_prefix(root).unwrap().to_owned(),
                        fs::read(&path).expect("read fixture artifact"),
                    );
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(root, root, &mut files);
        files
    }

    #[test]
    fn queue_waiter_refuses_archived_directory_or_replaced_lock() {
        struct OnLockWait<F> {
            clock: FakeRuntime,
            operation: Mutex<Option<F>>,
        }
        impl<F: FnOnce()> AgentRuntime for OnLockWait<F> {
            fn monotonic(&self) -> Duration {
                self.clock.monotonic()
            }

            fn sleep(&self, duration: Duration) {
                if let Some(operation) = self.operation.lock().expect("wait operation").take() {
                    operation();
                }
                self.clock.sleep(duration);
            }
        }

        for operation in ["enqueue", "drain", "drain-binding"] {
            for replacement in ["directory", "directory-reused-lock", "lock"] {
                let parent = TestDirectory::new("queue-generation-waiter");
                let active = parent.path().join("worker");
                let queue = active.join("queue");
                let archive = parent.path().join("archive/worker-old");
                create_private_directory(archive.parent().unwrap(), "test archive", false, false)
                    .unwrap();
                enqueue(&queue, "old pending prompt", Some("old")).unwrap();
                bind_queue(&queue, &target()).unwrap();
                fs::write(active.join("agent.json"), b"old lifetime\n").unwrap();
                for folder in ["inflight", "failed", "processed"] {
                    atomic_json(
                        &queue.join(folder).join("retained.json"),
                        &json!({"text": folder}),
                    )
                    .unwrap();
                }
                let lock_name = if operation == "drain-binding" {
                    ".binding.lock"
                } else {
                    ".delivery.lock"
                };
                let holder =
                    open_private_lock(&queue.join(lock_name), "test queue holder").unwrap();
                holder.lock_exclusive().unwrap();
                let attempted = AtomicBool::new(false);
                let expected = Mutex::new(BTreeMap::new());
                let runtime = OnLockWait {
                    clock: FakeRuntime::default(),
                    operation: Mutex::new(Some(|| {
                        attempted.store(true, AtomicOrdering::SeqCst);
                        if replacement == "lock" {
                            let path = queue.join(lock_name);
                            fs::rename(&path, queue.join(format!(".retired{lock_name}"))).unwrap();
                            drop(open_private_lock(&path, "replacement queue lock").unwrap());
                            expected
                                .lock()
                                .unwrap()
                                .insert(active.clone(), queue_artifacts(&active));
                        } else {
                            fs::rename(&active, &archive).unwrap();
                            enqueue(&queue, "new lifetime prompt", Some("new")).unwrap();
                            let mut next_target = target();
                            next_target.session_value = Some("session-2".to_owned());
                            bind_queue(&queue, &next_target).unwrap();
                            fs::write(active.join("agent.json"), b"new lifetime\n").unwrap();
                            if replacement == "directory-reused-lock" {
                                let path = queue.join(lock_name);
                                fs::rename(&path, queue.join(format!(".replacement{lock_name}")))
                                    .unwrap();
                                fs::hard_link(archive.join("queue").join(lock_name), &path)
                                    .unwrap();
                            }
                            let mut snapshots = expected.lock().unwrap();
                            snapshots.insert(archive.clone(), queue_artifacts(&archive));
                            snapshots.insert(active.clone(), queue_artifacts(&active));
                        }
                        FileExt::unlock(&holder).unwrap();
                    })),
                };
                let fake = FakeAgent::new(&["idle", "working", "idle"]);
                let result = if operation == "enqueue" {
                    enqueue_internal(
                        &queue,
                        "stale writer prompt",
                        Some("stale"),
                        true,
                        None,
                        false,
                        None,
                        &runtime,
                        &EnqueueStamps::default(),
                        SendKind::Ordinary,
                    )
                    .map(|_| ())
                } else {
                    drain_with_runtime(&fake, &target(), &queue, DrainOptions::default(), &runtime)
                        .map(|_| ())
                };
                let error = result.expect_err("a stale waiter must refuse the reused path");
                assert!(
                    attempted.load(AtomicOrdering::SeqCst),
                    "{operation}/{replacement}"
                );
                assert!(matches!(error, AgentError::Delivery(_)), "{error}");
                assert!(
                    error.to_string().contains("changed while waiting"),
                    "{error}"
                );
                assert!(fake.runs().is_empty());
                let snapshots = expected.lock().unwrap();
                assert!(!snapshots.is_empty());
                for (root, snapshot) in snapshots.iter() {
                    assert_eq!(
                        &queue_artifacts(root),
                        snapshot,
                        "{operation}/{replacement}"
                    );
                }
            }
        }
    }

    #[test]
    fn drain_keeps_queue_generation_from_binding_until_delivery() {
        let parent = TestDirectory::new("queue-generation-between-locks");
        let active = parent.path().join("worker");
        let candidate = parent.path().join("candidate");
        let archive = parent.path().join("old-worker");
        let queue = active.join("queue");
        enqueue(&queue, "old pending prompt", Some("old")).unwrap();
        let next_queue = candidate.join("queue");
        enqueue(&next_queue, "new pending prompt", Some("new")).unwrap();
        let mut next_target = target();
        next_target.session_value = Some("session-2".to_owned());
        bind_queue(&next_queue, &next_target).unwrap();
        let expected_new = queue_artifacts(&candidate);
        let swapped = Arc::new(AtomicBool::new(false));
        let noticed = Arc::clone(&swapped);
        let observed_queue = queue.clone();
        let observed_active = active.clone();
        let observed_archive = archive.clone();
        struct ClearSyncHook;
        impl Drop for ClearSyncHook {
            fn drop(&mut self) {
                DIRECTORY_SYNC_HOOK.with(|hook| *hook.borrow_mut() = None);
            }
        }
        let _clear_hook = ClearSyncHook;
        DIRECTORY_SYNC_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |path| {
                if path == observed_queue
                    && observed_queue.join("target.json").exists()
                    && !noticed.swap(true, AtomicOrdering::SeqCst)
                {
                    fs::rename(&observed_active, &observed_archive)?;
                    fs::rename(&candidate, &observed_active)?;
                }
                Ok(())
            }));
        });
        let fake = FakeAgent::new(&["idle", "working", "idle"]);
        let error = drain(&fake, &target(), &queue, DrainOptions::default()).unwrap_err();
        assert!(swapped.load(AtomicOrdering::SeqCst));
        assert!(
            error
                .to_string()
                .contains("queue directory changed while waiting"),
            "{error}"
        );
        assert!(fake.runs().is_empty());
        assert_eq!(queue_artifacts(&active), expected_new);
        let old = read_private_json(&archive.join("queue/inbox/old.json")).unwrap();
        assert_eq!(old["delivery_attempts"], 0);
    }

    #[test]
    fn invalid_json_domains_and_empty_text_are_quarantined() {
        for (name, payload) in [
            ("nan", r#"{"id":"bad","text":NaN}"#),
            (
                "bool-attempts",
                r#"{"id":"bad","text":"prompt","delivery_attempts":true}"#,
            ),
            ("empty", r#"{"id":"bad","text":""}"#),
        ] {
            let directory = TestDirectory::new(name);
            let directories = prepare(directory.path()).unwrap();
            fs::write(directories.inbox.join("bad.json"), payload).unwrap();
            let result = drain(
                &FakeAgent::new(&["idle"]),
                &target(),
                directory.path(),
                DrainOptions::default(),
            )
            .unwrap();
            assert_eq!(result.quarantined, ["bad"]);
        }
    }

    #[test]
    fn exhausted_head_is_pending_and_missing_target_mutates_nothing() {
        let directory = TestDirectory::new("exhausted");
        let directories = prepare(directory.path()).unwrap();
        fs::write(
            directories.inbox.join("exhausted.json"),
            r#"{"id":"exhausted","text":"keep me","delivery_attempts":1}"#,
        )
        .unwrap();
        let result = drain(
            &FakeAgent::new(&["idle"]),
            &target(),
            directory.path(),
            DrainOptions {
                max_attempts: 1,
                ..DrainOptions::default()
            },
        )
        .unwrap();
        assert_eq!(result.outcome, QueueOutcome::Pending);
        assert_eq!(result.pending, ["exhausted"]);
        assert!(result
            .blocked
            .as_deref()
            .is_some_and(|value| value.contains("maximum delivery-attempt")));

        let missing = directory.path().join("missing-target");
        let error = send(
            &FakeAgent::new(&["idle"]),
            &Target::default(),
            &missing,
            "do not strand",
            DrainOptions::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("target needs"));
        assert!(!missing.exists());
    }

    #[test]
    fn atomic_json_cleanup_removes_only_exact_secure_owned_temporaries() {
        let directory = TestDirectory::new("atomic-temp-cleanup");
        let qualifying = directory.path().join(".message.123.456");
        fs::write(&qualifying, b"partial").expect("write qualifying temporary");
        fs::set_permissions(&qualifying, fs::Permissions::from_mode(0o600))
            .expect("qualifying mode");
        let noncanonical = directory.path().join(".message.123.bad");
        fs::write(&noncanonical, b"preserve").expect("write noncanonical file");
        let non_utf8 = directory.path().join(std::ffi::OsString::from_vec(vec![
            b'.', b'm', b'e', b's', b's', b'a', b'g', b'e', b'.', 0xff, b'.', b'1',
        ]));
        fs::write(&non_utf8, b"preserve").expect("write non-UTF8 file");

        cleanup_atomic_json_temporaries(directory.path()).expect("clean qualifying temporary");
        assert!(!qualifying.exists());
        assert!(noncanonical.exists());
        assert!(non_utf8.exists());

        for label in ["symlink", "directory", "mode", "hardlink", "fifo"] {
            let unsafe_directory = TestDirectory::new(&format!("atomic-temp-{label}"));
            let path = unsafe_directory.path().join(".message.1.2");
            match label {
                "symlink" => {
                    let target = unsafe_directory.path().join("target");
                    fs::write(&target, b"target").expect("write symlink target");
                    symlink(&target, &path).expect("plant symlink");
                }
                "directory" => fs::create_dir(&path).expect("plant directory"),
                "mode" => {
                    fs::write(&path, b"wide").expect("plant wide file");
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))
                        .expect("wide mode");
                }
                "hardlink" => {
                    let source = unsafe_directory.path().join("source");
                    fs::write(&source, b"linked").expect("write hardlink source");
                    fs::set_permissions(&source, fs::Permissions::from_mode(0o600))
                        .expect("hardlink mode");
                    fs::hard_link(&source, &path).expect("plant hardlink");
                }
                "fifo" => {
                    let path_c = CString::new(path.as_os_str().as_bytes()).expect("FIFO path");
                    assert_eq!(unsafe { libc::mkfifo(path_c.as_ptr(), 0o600) }, 0);
                }
                _ => unreachable!(),
            }
            assert!(
                cleanup_atomic_json_temporaries(unsafe_directory.path()).is_err(),
                "unsafe canonical temporary {label} must be refused"
            );
            assert!(path.exists() || fs::symlink_metadata(&path).is_ok());
        }
    }
}
