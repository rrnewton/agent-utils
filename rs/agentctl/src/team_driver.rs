//! The deterministic per-team restore driver: it interprets the shared
//! `team_model` transition table until the team verifies healthy, hands
//! the remainder to its lead, or escalates to a human.
//!
//! State is its interface. It lives at
//! `<state>/agentctl/team-drivers/<key>/state.json`, schema
//! `agentctl-team-driver/v1`, beside `driver.lock` (the held flock) and
//! `alarm.json` (written only while escalation is undelivered). Readers
//! such as the topology peer adapter need only the top-level `state`
//! (uppercase state name), `incident`, and `held` fields; unknown fields
//! may be added within v1. State is persisted atomically before every
//! pending effect and after each completes, so a crash repeats at most
//! one idempotent effect.
//!
//! The driver and kick run only in the initial (host) PID namespace,
//! where systemd, privileged image mounts, and queue delivery work; a
//! future unit therefore starts on the host and creates its own scopes.
//! The record itself carries no worker PID fields. Any PID text quoted
//! inside `last_verify` is host evidence as the host tools reported it
//! and must never be compared with a namespace PID.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::agent::AgentError;
use crate::restore::{team_driver_dir, team_key, Host, RestoreEpoch};
use crate::team_model::{Abstract, Effect, Env, Mode, State};

/// Schema of the persisted driver record.
pub const DRIVER_STATE_SCHEMA: &str = "agentctl-team-driver/v1";
/// Schema of the `team kick` report wrapping that record.
pub const KICK_SCHEMA: &str = "agentctl-team-kick/v1";
/// Default seconds a sole coordinator acknowledgement may stay pending in
/// VERIFY before it counts as failed; the HANDOFF deadline shares it.
pub const DEFAULT_HANDOFF_TIMEOUT_SECONDS: u64 = 1800;
/// Bounded resident poll while a wake cannot be armed.
pub(crate) const RESIDENT_POLL_SECONDS: u64 = 5;
/// The one size bound for `state.json` and every `team act` request
/// file. Readers and writers share it, because a writer that didn't
/// know the loader's limit could replace a readable document with
/// one nobody could ever read back.
const DRIVER_DOCUMENT_LIMIT: usize = 1 << 20;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// One queued handoff to the team lead.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct HandoffRecord {
    /// Coordinator name the checklist was queued for.
    pub lead: String,
    /// Deterministic queue message ID.
    pub message_id: String,
    /// Failed check names quoted in the checklist.
    pub checks: Vec<String>,
    /// Unix seconds the queue accepted the checklist, once queued.
    pub sent_at: Option<f64>,
    /// Unix seconds at which HANDOFF expires into ESCALATE.
    pub deadline: Option<f64>,
}

/// Escalation bookkeeping for one incident.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct EscalationRecord {
    /// First successful route delivery, in Unix seconds.
    pub delivered_at: Option<f64>,
    /// Latest delivery attempt, in Unix seconds.
    pub last_attempt_at: Option<f64>,
    /// Earliest next attempt under backoff or the hourly reminder bound.
    pub next_attempt_at: Option<f64>,
    /// Latest delivered reminder after the first delivery.
    pub reminded_at: Option<f64>,
    /// The single resolved notice, once sent.
    pub resolved_at: Option<f64>,
}

/// The re-entry wake armed for the current concrete deadline.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct WakeRecord {
    /// Deadline the wake was armed for, in Unix seconds.
    pub deadline: Option<f64>,
    /// `armed` (timer will fire), `resident` (this process is waiting),
    /// or `none`.
    pub outcome: String,
    /// Transient timer unit when armed through systemd.
    pub unit: Option<String>,
}

/// Who asked for a `team act` request, proved from process ancestry
/// when an agent, never from an environment claim.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RequesterRecord {
    /// `agent` for a proved registered caller, else `other`.
    pub kind: String,
    /// Agent name, or the sender-header other label (`human@host`, ...).
    pub label: String,
    /// `proved` only when the CLI proved the caller from process
    /// ancestry at enqueue; anything else, including a hand-written
    /// request file or a terminal fallback label, is `claimed`.
    #[serde(default = "default_claimed")]
    pub proof: String,
}

fn default_claimed() -> String {
    "claimed".to_owned()
}

/// One allowlisted `team act` action. Typed end to end: no free-form
/// shell, unit, or argument string ever reaches an effect.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum TeamAction {
    /// Rebuild and return the current manifest; no effect.
    Facts,
    /// Revive one desired agent with a recorded native session.
    Revive {
        /// Registered agent to revive.
        agent: String,
    },
    /// Start one configured unit.
    StartUnit {
        /// Configured unit name.
        unit: String,
    },
    /// Reset-failed, then start, one configured unit.
    ResetUnit {
        /// Configured unit name.
        unit: String,
    },
    /// Drain one agent's queued prompts once its pane is at a prompt.
    Drain {
        /// Registered agent whose queue drains.
        agent: String,
    },
    /// Guarded process kill with every identity expectation required.
    KillPid {
        /// Process to signal.
        pid: u32,
        /// Expected command-line substring.
        expect_cmdline: String,
        /// Expected `/proc` start time, exactly as read.
        expect_start: String,
        /// Boot the expectations were read in.
        boot_id: String,
        /// Signal name or number; the effects layer supplies its default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
    /// Run the full verify and require the explicit YES judgement.
    DeclareDone,
    /// Escalate bounded operator text through the usual routes.
    Escalate {
        /// Operator text, at most 1000 chars.
        text: String,
    },
}

impl TeamAction {
    /// The closed action name used in receipts and details.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Facts => "facts",
            Self::Revive { .. } => "revive",
            Self::StartUnit { .. } => "start-unit",
            Self::ResetUnit { .. } => "reset-unit",
            Self::Drain { .. } => "drain",
            Self::KillPid { .. } => "kill-pid",
            Self::DeclareDone => "declare-done",
            Self::Escalate { .. } => "escalate",
        }
    }
}

/// Schema of one durable `team act` request file.
pub const ACT_REQUEST_SCHEMA: &str = "agentctl-team-act-request/v1";

/// The terminal half of a request file and its state-record mirror.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ActionReceipt {
    /// Terminal status: done, failed, refused, or unknown.
    pub status: String,
    /// One closed detail line.
    pub detail: String,
    /// Whole-verify result after the effect, when one ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_ok: Option<bool>,
    /// Explicit per-team YES judgement after the effect, when judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_yes: Option<bool>,
    /// Unix seconds execution began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    /// Unix seconds execution finished.
    pub finished_at: f64,
    /// Process exit the requesting CLI reports. The serde default
    /// only keeps a codeless receipt readable; the reader always
    /// recomputes the code from the status, so the default itself
    /// is never reported.
    #[serde(default)]
    pub exit_code: i32,
    /// Kernel name of the signalled process, for a kill-pid action
    /// (#2290). The evidence was always optional, so these fields
    /// stay within v1: an old `matched_cmdline` is ignored on load
    /// and dropped on the next rewrite, never surfaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_comm: Option<String>,
    /// SHA-256 of the argv the guarded kill verified, never the
    /// command line itself (#2290).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_cmdline_sha256: Option<String>,
    /// Start ticks the guarded kill verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_start: Option<u64>,
    /// Working directory the guarded kill verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_cwd: Option<String>,
    /// Guarded-kill log the performed kill was appended to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_log: Option<String>,
    /// Prompts settling orphan queue custody couldn't put back, for
    /// a revive action (#3437 replace-custody). The core saves the
    /// plan's set in the action and its request file before the
    /// effect runs and merges the revive's own structured reading
    /// after it, on an error as well as on success, so this receipt
    /// names the whole set after a driver crash too; absent when
    /// the queue went back whole, which keeps an untouched receipt
    /// as it was for older readers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_unrestored: Vec<String>,
    /// What a custody reading couldn't use, one exact sentence for
    /// each copy, list or record that let it down (#3437 review).
    /// It rides beside the ids, and it stands alone when no ids
    /// survived, since that's precisely when the warning that
    /// prompts may stand unnamed matters most.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_damage: Vec<String>,
    /// Prompts an abandonment invalidated, because only the dead
    /// candidate's copy held them (#3437 review). The plan saved
    /// that copy's set durably before the revive ran, so the
    /// retraction has to be durable too: every merge filters these
    /// ids back out, whichever document still names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_retracted: Vec<String>,
    /// Superseded switch or replace journals the revive retired, or
    /// a dry run reported for retirement (#3437 loser retirement). The
    /// rows travel beside the custody ids rather than inside them,
    /// because an empty loser set still retires. A real row
    /// survives a replacement and an error alike, since a mutation
    /// ahead of either still happened, while a dry-run row stands
    /// only where no real outcome answered for the lane. Absent
    /// when nothing retired, so an untouched
    /// receipt keeps the shape older readers already know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_switch_journals: Vec<crate::subagents::RetiredJournal>,
    /// Whether a real revive effect returned an outcome for this
    /// action's lane (#3437 loser retirement). The lane needs a
    /// statement of its own, because the rows can't make it: a real
    /// run that retired nothing — another route got there first, or
    /// standing custody proved it mustn't — is exactly the outcome
    /// an empty list would otherwise confuse with no outcome at
    /// all, and an empty loser that stood only on a plan leaves no
    /// ids behind to key on either. Once it's true, every merge
    /// keeps real rows alone for this request, so stale progress or
    /// an early poll can't fold the disproved plan back in. It says
    /// nothing about the status beside it: a revive error returns
    /// its structured outcome under `unknown`, and that outcome
    /// still answers for the lane. Absent where no real outcome
    /// landed — a dry run, a finish before the effect, a driver
    /// that died inside one, and every document written before
    /// this field — so those keep the shape older readers know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retirement_outcome_known: bool,
    /// The sentences naming those prompts, that damage and those
    /// retirements, as a restore row and a team-restart row carry
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// One create-only request under `actions/`, its terminal receipt
/// written back before the state record mirrors it. The files are the
/// durable idempotence ledger if an older writer ever rewrites state.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ActionRequestFile {
    /// Always [`ACT_REQUEST_SCHEMA`].
    pub schema: String,
    /// Incident the request is bound to.
    pub incident: String,
    /// Driver epoch as recorded in state at enqueue.
    pub epoch: Value,
    /// Caller-chosen idempotence slug, unique per incident.
    pub request_id: String,
    /// The typed action as canonical JSON.
    pub action: Value,
    /// SHA-256 of the canonical request fields.
    pub action_sha256: String,
    /// Validate and record only; run no effect.
    pub dry_run: bool,
    /// Who asked, proved from ancestry when an agent.
    pub requester: RequesterRecord,
    /// Unix seconds the request was enqueued.
    pub requested_at: f64,
    /// Prompts settling orphan queue custody couldn't put back, as
    /// the driver learns them (#3437 review): the plan's set before
    /// the revive runs, then the outcome's beside it. The request
    /// file is the ledger that survives a state rewrite, so the set
    /// belongs here as progress, not only in the state entry a
    /// marker-only reconcile would otherwise rebuild empty. It sits
    /// outside the request hash, which covers the request itself
    /// rather than what executing it found, and no warnings ride
    /// beside it, since the sentences are rebuilt from the lists
    /// whenever they're merged. Absent while the set is empty, so a
    /// request written before this field, and one whose queue went
    /// back whole, keep the shape older readers already know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_unrestored: Vec<String>,
    /// The damage half of that progress, on the same terms: a
    /// reading that named no ids because every copy let it down
    /// still leaves its sentences here, so a marker-only reconcile
    /// doesn't rebuild the action silent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_damage: Vec<String>,
    /// The retractions that progress learned, so the ids above —
    /// or an older progress write a failed one left standing —
    /// can't bring a dead candidate's prompts back on a merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_retracted: Vec<String>,
    /// The retirements that progress learned, on the same terms: a
    /// journal the revive really moved has to survive a state
    /// rewrite, since no later reading can rediscover a file that
    /// isn't where it stood, and a plan's dry rows stand here only
    /// until a newer plan or a real outcome replaces them. Like the
    /// lists above it sits outside the request hash, and no warning
    /// rides beside it, since the sentence is rebuilt on merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_switch_journals: Vec<crate::subagents::RetiredJournal>,
    /// That a real revive effect answered for this lane, as
    /// progress on the same terms: see
    /// [`ActionReceipt::retirement_outcome_known`]. Progress needs
    /// its own copy, because the outcome lands here while the
    /// action is still running and no receipt stands yet, and a
    /// marker-only reconcile has only this file to learn from that
    /// the dry-run rows beside it no longer stand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retirement_outcome_known: bool,
    /// Terminal receipt, written back before state mirrors it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ActionReceipt>,
}

/// One action's state-record mirror: enough to dedupe, resume, and
/// answer a poll without re-reading its request file.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ActionRecord {
    /// Caller-chosen idempotence slug, unique per incident.
    pub request_id: String,
    /// Incident the request is bound to.
    pub incident: String,
    /// Driver epoch it was bound to at enqueue.
    pub epoch: Value,
    /// The typed action as canonical JSON.
    pub action: Value,
    /// SHA-256 of the canonical request fields.
    pub action_sha256: String,
    /// Validate and record only; run no effect.
    pub dry_run: bool,
    /// Who asked, proved from ancestry when an agent.
    pub requester: RequesterRecord,
    /// queued, running, done, failed, refused, or unknown.
    pub status: String,
    /// Unix seconds the request was enqueued.
    pub requested_at: f64,
    /// Unix seconds execution began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    /// Unix seconds execution finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<f64>,
    /// One closed detail line for the current status.
    pub detail: String,
    /// Whole-verify result after the effect, when one ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_ok: Option<bool>,
    /// Explicit per-team YES judgement after the effect, when judged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_yes: Option<bool>,
    /// Process exit the requesting CLI reports when terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Kernel name of the signalled process, for a kill-pid action
    /// (#2290); an old `matched_cmdline` is ignored on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_comm: Option<String>,
    /// SHA-256 of the argv the guarded kill verified, never the
    /// command line itself (#2290).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_cmdline_sha256: Option<String>,
    /// Start ticks the guarded kill verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_start: Option<u64>,
    /// Working directory the guarded kill verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_cwd: Option<String>,
    /// Guarded-kill log the performed kill was appended to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_log: Option<String>,
    /// Prompts settling orphan queue custody couldn't put back, for
    /// a revive action that finished the lane (#3437); the receipt
    /// half is [`ActionReceipt::orphan_custody_unrestored`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_unrestored: Vec<String>,
    /// What a custody reading couldn't use; see
    /// [`ActionReceipt::orphan_custody_damage`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_damage: Vec<String>,
    /// Prompts an abandonment invalidated; see
    /// [`ActionReceipt::orphan_custody_retracted`]. No merge ever
    /// lets one of these back into the unrestored set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_custody_retracted: Vec<String>,
    /// Superseded journals the revive retired; see
    /// [`ActionReceipt::retired_switch_journals`]. No merge ever
    /// takes a real one back out, a replacement included, while a
    /// dry-run one stands only until a newer plan or a real
    /// outcome answers for the lane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired_switch_journals: Vec<crate::subagents::RetiredJournal>,
    /// That a real revive effect answered for this lane; see
    /// [`ActionReceipt::retirement_outcome_known`]. One action
    /// names one revive of one lane, and every document here is
    /// bound to that action by its incident, id and hash, so this
    /// flag is the whole merge key: no journal path, digest or
    /// prompt id has to survive for a later document to know the
    /// plan was answered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retirement_outcome_known: bool,
    /// The sentences naming those prompts, that damage and those
    /// retirements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What one performed guarded kill verified, for its receipt.
#[derive(Clone, Debug, PartialEq)]
pub struct KillEvidence {
    /// Kernel name of the signalled process (#2290).
    pub comm: String,
    /// SHA-256 of the verified argv, never the command line (#2290).
    pub cmdline_sha256: String,
    /// Start ticks that were verified.
    pub starttime: u64,
    /// Working directory that was verified.
    pub cwd: Option<String>,
    /// Kill log the performed kill was appended to.
    pub log_path: String,
}

/// One manifest build: the bounded document plus the raw verify report
/// it was projected from (declare-done is judged on the raw rows).
#[derive(Clone, Debug, PartialEq)]
pub struct ManifestOutcome {
    /// The bounded `agentctl-team-manifest/v1` document.
    pub manifest: Value,
    /// The raw `agentctl-team-verify/v1` report inside it.
    pub verify: Value,
}

/// The outcome one concrete action execution returns to the core.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionOutcome {
    /// `done`, `failed`, `refused`, or `unknown`.
    pub status: String,
    /// One closed detail line; no free-form effect output.
    pub detail: String,
    /// Escalation delivery bookkeeping for an escalate action.
    pub escalation: Option<EscalationOutcome>,
    /// Verified identity evidence for a performed kill-pid action.
    pub kill: Option<KillEvidence>,
    /// Prompts settling orphan queue custody couldn't put back, for
    /// a revive (#3437); empty for every other action. A revive
    /// error carries its structured set here beside the closed
    /// detail, rather than leaving the driver to name the plan's
    /// half alone. The core records the lists and the sentences
    /// naming them before it judges the status, so a verify-after that
    /// can't run doesn't lose them either.
    pub orphan_custody_unrestored: Vec<String>,
    /// What the revive's custody readings couldn't use, one exact
    /// sentence each (#3437 review); empty for every other action.
    /// The closed detail can't carry it, so it travels structured
    /// beside the ids, on an error as well as on success.
    pub orphan_custody_damage: Vec<String>,
    /// Prompts an abandonment invalidated (#3437 review). The core
    /// already saved the plan's union, the dead candidate's copy
    /// included, so only this list can take those prompts back out
    /// of state and keep the request file from returning them.
    pub orphan_custody_retracted: Vec<String>,
    /// Superseded journals the revive retired, on both arms
    /// (#3437 loser retirement); empty for every other action. An
    /// error carries them too, because a journal moved ahead of a
    /// refusal moved all the same, and the closed detail has no
    /// room to say so.
    pub retired_switch_journals: Vec<crate::subagents::RetiredJournal>,
    /// Whether the lane moved to another generation while the
    /// revive ran, so its answer names nothing (#3437 review). The
    /// outcome's own lists can't say that: an empty set is also a
    /// clean queue, and its retractions cover only a dead candidate,
    /// while the core already saved the whole dry-run union. This
    /// stays in memory, since the core turns it into persisted
    /// retractions for every id the action holds, and those are what
    /// a later merge of stale request-file progress has to obey.
    pub orphan_custody_replaced: bool,
    /// The custody a successful revive reported but didn't consume,
    /// in memory only (#3437 review). The token must never reach
    /// state, a request file, or a printed record, and this type
    /// has no serde, so it can't. The core hands the report back
    /// through [`DriverEffects::consume_saved_custody`] once the
    /// outcome is durable; an error never carries one, because an
    /// error consumes nothing.
    pub custody_report: Option<crate::subagents::ReportedOrphanCustody>,
}

fn done_outcome(detail: &str) -> ActionOutcome {
    ActionOutcome {
        status: "done".to_owned(),
        detail: detail.to_owned(),
        escalation: None,
        kill: None,
        orphan_custody_unrestored: Vec::new(),
        orphan_custody_damage: Vec::new(),
        orphan_custody_retracted: Vec::new(),
        retired_switch_journals: Vec::new(),
        orphan_custody_replaced: false,
        custody_report: None,
    }
}

/// The persisted driver record: model snapshot plus concrete deadlines
/// and receipts the abstract machine deliberately does not carry.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DriverRecord {
    /// Always [`DRIVER_STATE_SCHEMA`].
    pub schema: String,
    /// Canonical registry this record drives.
    pub registry: String,
    /// Per-team key naming this state directory and wake unit.
    pub team_key: String,
    /// Uppercase mirror of `abstract.driver`, the peer-facing field.
    pub state: String,
    /// Peer-facing process mode mirror of `abstract.mode`.
    pub mode: Mode,
    /// The latest verify held a deliberately pinned unit or bridge.
    pub held: bool,
    /// Incident for this epoch at this registry (12 hex).
    pub incident: String,
    /// Restore epoch as recorded in restore reports.
    pub epoch: Value,
    /// Kernel boot identity for this epoch.
    pub boot_id: String,
    /// Model snapshot the next step interprets.
    #[serde(rename = "abstract")]
    pub abstract_state: Abstract,
    /// Effects of the last transition awaiting completion, in order.
    pub pending_effects: Vec<Effect>,
    /// Unix seconds the current driver state was entered.
    pub entered_at: f64,
    /// Concrete deadline for VERIFY ack, HANDOFF, or ESCALATE waits.
    pub deadline: Option<f64>,
    /// Escalation attempts this incident (mirror of the snapshot).
    pub attempts: u8,
    /// Whole latest verify report, when one has run this incident.
    pub last_verify: Value,
    /// Current handoff receipt, once queued.
    pub handoff: Option<HandoffRecord>,
    /// Escalation receipts and schedule.
    pub escalation: EscalationRecord,
    /// Armed or resident wake for `deadline`.
    pub wake: WakeRecord,
    /// Latest effect or load error, for the next reader.
    pub last_error: Option<String>,
    /// The whole latest recovery manifest, once a `team act` validation
    /// or verify-after built one (bounded, token-free by construction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Value>,
    /// This incident's `team act` receipts, mirrored from the durable
    /// per-request files under `actions/`, beside any older entry
    /// whose terminal receipt never reached its bound request file.
    /// Those state-only entries stay because state holds their only
    /// custody copy, and there's no eviction policy for them yet, so
    /// this list can grow across incidents against the loader's
    /// bound.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ActionRecord>,
    /// Unix seconds this record was last written.
    pub updated_at: f64,
}

/// Uppercase peer-facing name of a model state.
pub fn state_name(state: State) -> &'static str {
    match state {
        State::Healthy => "HEALTHY",
        State::Detect => "DETECT",
        State::Restore => "RESTORE",
        State::Verify => "VERIFY",
        State::Handoff => "HANDOFF",
        State::Escalate => "ESCALATE",
    }
}

/// One incident id: first 12 hex of the SHA-256 of registry and boot,
/// NUL-separated. Manager identity is deliberately not an input: it can
/// be unreachable from a team PID namespace while the same boot's host
/// side reads it, and keying on it would give one outage two incidents
/// (and two possible escalations). The boot and manager are recorded as
/// fields (`boot_id`, `epoch`) beside the incident; epoch comparison and
/// NewEpoch resets still use the full epoch, while handoff message
/// identity adds its own epoch and checklist discriminators.
pub fn incident_id(registry: &Path, epoch: &RestoreEpoch) -> String {
    let canonical = std::fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update([0]);
    hasher.update(epoch.boot_id.as_bytes());
    format!("{:x}", hasher.finalize())[..12].to_owned()
}

/// Refuse driver and kick work from a descendant PID namespace, where
/// the user manager is unreachable and restore cannot create wrkslots
/// scopes or mount images. A half-restore there is worse than none: the
/// host-side driver (or its future unit) owns scope creation.
pub fn require_host_namespace(host: &dyn Host) -> Result<()> {
    if host.in_initial_pid_namespace() {
        Ok(())
    } else {
        Err(fail(
            "kick must run in the host namespace; the driver owns scope creation",
        ))
    }
}

impl DriverRecord {
    /// A fresh healthy record for one registry and epoch.
    pub fn new(registry: &Path, epoch: &RestoreEpoch, now: f64) -> Self {
        let canonical = std::fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
        let abstract_state = Abstract::initial(Env {
            missing: false,
            lead_up: true,
            route_ok: true,
            fixed: false,
        });
        Self {
            schema: DRIVER_STATE_SCHEMA.to_owned(),
            registry: canonical.display().to_string(),
            team_key: team_key(registry),
            state: state_name(abstract_state.driver).to_owned(),
            mode: abstract_state.mode,
            held: false,
            incident: incident_id(registry, epoch),
            epoch: epoch.as_json(),
            boot_id: epoch.boot_id.clone(),
            abstract_state,
            pending_effects: Vec::new(),
            entered_at: now,
            deadline: None,
            attempts: 0,
            last_verify: Value::Null,
            handoff: None,
            escalation: EscalationRecord::default(),
            wake: WakeRecord {
                outcome: "none".to_owned(),
                ..WakeRecord::default()
            },
            last_error: None,
            manifest: None,
            actions: Vec::new(),
            updated_at: now,
        }
    }

    /// Re-derive the peer-facing mirrors from the model snapshot.
    pub fn sync_mirrors(&mut self, now: f64) {
        self.state = state_name(self.abstract_state.driver).to_owned();
        self.mode = self.abstract_state.mode;
        self.attempts = self.abstract_state.attempts;
        self.updated_at = now;
    }

    fn validate(&self, registry: &Path) -> Result<()> {
        if self.schema != DRIVER_STATE_SCHEMA {
            return Err(fail(format!(
                "driver state schema must be {DRIVER_STATE_SCHEMA}"
            )));
        }
        let canonical = std::fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
        if self.registry != canonical.display().to_string() || self.team_key != team_key(registry) {
            return Err(fail("driver state belongs to a different registry"));
        }
        if self.state != state_name(self.abstract_state.driver)
            || self.mode != self.abstract_state.mode
        {
            return Err(fail(
                "driver state mirrors disagree with its model snapshot",
            ));
        }
        let recorded = RestoreEpoch::from_report(&serde_json::json!({
            "boot_id": self.boot_id,
            "epoch": self.epoch,
        }))
        .filter(|found| found.boot_id == self.boot_id)
        .ok_or_else(|| fail("driver state epoch is unreadable or for another boot"))?;
        if self.incident != incident_id(registry, &recorded) {
            return Err(fail("driver state incident does not match its epoch"));
        }
        // One entry per request, where a request is the whole
        // incident, id and stored-hash triple. Two entries sharing
        // an id under different hashes are legitimate — that's a
        // lost file's id reused by a different request, with the
        // finished entry keeping its custody beside the new one —
        // while an exact duplicate is corruption no merge can
        // judge: the driver could run it twice, or a queued copy
        // could overwrite a `done`. Refusing the record leaves
        // `team act` treating state as unreadable, so the request
        // file still answers, and the driver refuses it rather
        // than replacing it, as it does any damaged record.
        let mut seen = std::collections::HashSet::new();
        for action in &self.actions {
            let key = (
                action.incident.as_str(),
                action.request_id.as_str(),
                action.action_sha256.as_str(),
            );
            if !seen.insert(key) {
                return Err(fail(format!(
                    "driver state holds duplicate entries for request {} in incident {}",
                    action.request_id, action.incident
                )));
            }
        }
        Ok(())
    }
}

/// The state directory, state file, lock file, and alarm file for one team.
pub fn driver_paths(
    registry: &Path,
    state_dir: Option<&Path>,
) -> Result<(PathBuf, PathBuf, PathBuf)> {
    let directory = team_driver_dir(registry, state_dir)
        .ok_or_else(|| fail("cannot determine the agentctl state directory"))?;
    Ok((
        directory.join("state.json"),
        directory.join("driver.lock"),
        directory.join("alarm.json"),
    ))
}

/// Create the private per-team state directory when absent.
pub fn prepare_driver_dir(registry: &Path, state_dir: Option<&Path>) -> Result<PathBuf> {
    let directory = team_driver_dir(registry, state_dir)
        .ok_or_else(|| fail("cannot determine the agentctl state directory"))?;
    agent_queue::fsio::create_private_directory(
        &directory,
        "team driver state directory",
        true,
        true,
    )
    .map_err(|error| fail(error.to_string()))?;
    Ok(directory)
}

/// Whether nothing stands at `path`, proved rather than inferred
/// from one not-found (#3437 review). A dangling leaf and a dangling
/// collection above it both answer not found, so absence needs the
/// leaf gone and the first standing ancestor a real directory.
fn path_is_absent(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {}
        _ => return false,
    }
    for ancestor in path.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => return std::fs::metadata(ancestor).is_ok_and(|metadata| metadata.is_dir()),
            Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    true
}

/// Open `path` once without waiting, then judge its type through
/// that descriptor. Checking metadata before the open would only
/// move the race, and a plain open of a FIFO waits for a writer that
/// may never come — the request reader learned that first, and the
/// state loader shares the rule now, since a `state.json` somebody
/// replaced with a pipe shouldn't hang every kick either. Links
/// still follow, as they always have here, so a link to a regular
/// file works and a link to a FIFO or a directory simply isn't one.
/// Absence stays its own error kind, because the loader treats a
/// missing record differently from a damaged one.
fn open_regular_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// How many bytes `atomic_json` would write for `value`: the pretty
/// form, plus its final newline.
fn driver_document_len(value: &Value) -> Result<usize> {
    serde_json::to_string_pretty(value)
        .map(|text| text.len() + 1)
        .map_err(|error| fail(error.to_string()))
}

/// The named refusal for a document past [`DRIVER_DOCUMENT_LIMIT`],
/// or `None` when it fits. Writers ask before they write, so the
/// readable document already standing is what a refusal leaves
/// behind, rather than an oversized replacement for it.
fn oversize_driver_document(path: &Path, label: &str, value: &Value) -> Result<Option<AgentError>> {
    let len = driver_document_len(value)?;
    Ok((len > DRIVER_DOCUMENT_LIMIT).then(|| {
        fail(format!(
            "refusing to write {}: {len} bytes exceeds the \
             {DRIVER_DOCUMENT_LIMIT}-byte {label} limit",
            path.display()
        ))
    }))
}

/// Load the driver record when one exists; an unreadable or foreign
/// record is refused, never silently replaced.
pub fn load_record(directory: &Path, registry: &Path) -> Result<Option<DriverRecord>> {
    load_record_merging(directory, registry, &|_| true)
}

/// [`load_record`] for one poll key, merging only entries under
/// that incident and id (#3437 review). The record still parses and
/// validates whole, since unreadable state shouldn't look targeted
/// away, but a 250 ms poll doesn't open every entry's bound file to
/// answer for one request.
pub(crate) fn load_record_targeted(
    directory: &Path,
    registry: &Path,
    incident: &str,
    request_id: &str,
) -> Result<Option<DriverRecord>> {
    load_record_merging(directory, registry, &|action| {
        action.incident == incident && action.request_id == request_id
    })
}

fn load_record_merging(
    directory: &Path,
    registry: &Path,
    merge: &dyn Fn(&ActionRecord) -> bool,
) -> Result<Option<DriverRecord>> {
    let path = directory.join("state.json");
    let mut bytes = Vec::new();
    // One byte past the bound, so an oversized record is refused by
    // name rather than truncated into a baffling JSON error. The
    // bound itself stays, though it's the cost of keeping custody:
    // entries grow within an incident, a closeout now retains every
    // older entry whose receipt isn't durable in its bound request
    // file, and state-only custody has no eviction policy yet. A
    // loader can't invent that policy by dropping the only copy,
    // and `save_record` shares the bound now, so the driver can't
    // write the record that wedges its own next load; only a hand
    // edit or an older writer leaves one like this standing.
    // A pipe or a directory under the state's name refuses the same
    // way a damaged record does, rather than reading as no record
    // at all, which would let a fresh driver replace it silently.
    let read = open_regular_file(&path).and_then(|file| {
        file.take((DRIVER_DOCUMENT_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
    });
    match read {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(fail(format!("cannot read {}: {error}", path.display())));
        }
    }
    if bytes.len() > DRIVER_DOCUMENT_LIMIT {
        return Err(fail(format!(
            "{} exceeds the {DRIVER_DOCUMENT_LIMIT}-byte driver state limit",
            path.display()
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    let mut record: DriverRecord = serde_json::from_str(&text)
        .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
    record.validate(registry)?;
    // Every reader gets judged actions, not just the ones that
    // merge: the kick report prints a loaded record raw, so a
    // codeless terminal or a queued entry holding a stale code
    // reached the owner exactly as the damage left it. A closed
    // status still goes through the whole normalization, since its
    // exit isn't the only derived field — hand-damaged state could
    // quote a prompt its own retractions had taken back, beside
    // warnings naming a set that no longer stands, and asking only
    // for the exit left both of those printed as stored. None of
    // that reconciles the ledger, which load mustn't do: folding
    // unseen files or clearing markers from a reader would change
    // the already-running and started-unit kick paths. Each entry
    // state already holds does merge its own bound file first,
    // with the real marker state (#3437 review). That ordering is
    // what lets a bound `done` receipt answer a bogus or `unknown`
    // status before normalization could make `unknown` permanent,
    // and covering every entry is what stops the kick fast paths
    // printing queued work whose marker stands, or request fields
    // hand damage left in state beside a canonical file. The cost
    // is one bound-file read and one marker stat per state entry,
    // never a scan of the ledger's history, and a mismatched or
    // missing file still answers for nothing beyond its marker.
    for action in &mut record.actions {
        if merge(action) {
            let _bound = merge_bound_action_request(directory, action);
        }
        normalize_action(action);
    }
    Ok(Some(record))
}

/// Persist `record` atomically to its state directory. A record
/// past [`DRIVER_DOCUMENT_LIMIT`] is refused by name before
/// anything writes (#3437 review), so the readable state already
/// standing survives a closeout that would have crossed the bound,
/// rather than the driver wedging on state it wrote itself. Every
/// production caller propagates that error with `?`, which is what keeps the
/// refusal honest: a plan save stops the effect it was gating,
/// an outcome save leaves the carry unconsumed, and a closeout
/// leaves the old incident standing beside the receipts it did
/// land. Nothing here drops custody to make the record fit, since
/// state may hold its only copy and no eviction policy exists yet.
pub fn save_record(directory: &Path, record: &mut DriverRecord, now: f64) -> Result<()> {
    record.sync_mirrors(now);
    let path = directory.join("state.json");
    let value = serde_json::to_value(&record).map_err(|error| fail(error.to_string()))?;
    if let Some(error) = oversize_driver_document(&path, "driver state", &value)? {
        return Err(error);
    }
    crate::agent::atomic_json(&path, &value).map_err(|error| fail(error.to_string()))
}

/// Whether `request_id` can name one request file: a bounded slug, so
/// it is always one filename component and one poll key.
pub fn valid_request_id(request_id: &str) -> bool {
    !request_id.is_empty()
        && request_id.len() <= 128
        && !matches!(request_id, "." | "..")
        && request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Whether `incident` has the one shape [`incident_id`] mints:
/// twelve lowercase hex characters naming one request-file prefix.
pub fn valid_incident_id(incident: &str) -> bool {
    incident.len() == 12
        && incident
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Bounds on the free-form fields a typed action carries, checked at
/// enqueue and again at fold time so a hand-written request file cannot
/// smuggle an unbounded payload past the CLI.
fn validate_action_shape(action: &TeamAction) -> Result<()> {
    let bounded = |label: &str, value: &str, max: usize| {
        if value.is_empty() || value.chars().count() > max {
            return Err(fail(format!("{label} must be 1..={max} chars")));
        }
        Ok(())
    };
    match action {
        TeamAction::Facts | TeamAction::DeclareDone => Ok(()),
        TeamAction::Revive { agent } | TeamAction::Drain { agent } => {
            crate::subagents::name(agent).map(|_| ())
        }
        TeamAction::StartUnit { unit } | TeamAction::ResetUnit { unit } => {
            bounded("unit", unit, 256)
        }
        TeamAction::KillPid {
            pid,
            expect_cmdline,
            expect_start,
            boot_id,
            signal,
        } => {
            if *pid == 0 {
                return Err(fail("kill-pid pid must be non-zero"));
            }
            bounded("expect_cmdline", expect_cmdline, 256)?;
            bounded("expect_start", expect_start, 128)?;
            if expect_start.parse::<u64>().is_err() {
                return Err(fail("expect_start must be numeric clock ticks"));
            }
            bounded("boot_id", boot_id, 128)?;
            if let Some(signal) = signal {
                bounded("signal", signal, 32)?;
                if !matches!(
                    signal.as_str(),
                    "TERM" | "KILL" | "INT" | "HUP" | "QUIT" | "USR1" | "USR2" | "CONT"
                ) {
                    return Err(fail(
                        "signal must be one of TERM, KILL, INT, HUP, QUIT, USR1, USR2, CONT",
                    ));
                }
            }
            Ok(())
        }
        TeamAction::Escalate { text } => bounded("escalate text", text, 1000),
    }
}

fn action_sha256(
    incident: &str,
    epoch: &Value,
    request_id: &str,
    action: &Value,
    dry_run: bool,
    requester: &RequesterRecord,
) -> String {
    let document = serde_json::json!({
        "incident": incident,
        "epoch": epoch,
        "request_id": request_id,
        "action": action,
        "dry_run": dry_run,
        "requester": requester,
    });
    format!("{:x}", Sha256::digest(document.to_string().as_bytes()))
}

/// Build one validated request file document for [`enqueue_action`].
pub fn new_action_request(
    incident: &str,
    epoch: Value,
    request_id: &str,
    action: &TeamAction,
    dry_run: bool,
    requester: RequesterRecord,
    requested_at: f64,
) -> Result<ActionRequestFile> {
    if !valid_incident_id(incident) {
        return Err(fail("incident must be twelve lowercase hex characters"));
    }
    if !valid_request_id(request_id) {
        return Err(fail(
            "request id must be a bounded slug (letters, digits, '-', '_', '.')",
        ));
    }
    validate_action_shape(action)?;
    let action = serde_json::to_value(action).map_err(|error| fail(error.to_string()))?;
    let action_sha256 = action_sha256(incident, &epoch, request_id, &action, dry_run, &requester);
    Ok(ActionRequestFile {
        schema: ACT_REQUEST_SCHEMA.to_owned(),
        incident: incident.to_owned(),
        epoch,
        request_id: request_id.to_owned(),
        action,
        action_sha256,
        dry_run,
        requester,
        requested_at,
        orphan_custody_unrestored: Vec::new(),
        orphan_custody_damage: Vec::new(),
        orphan_custody_retracted: Vec::new(),
        retired_switch_journals: Vec::new(),
        retirement_outcome_known: false,
        receipt: None,
    })
}

fn actions_dir(directory: &Path) -> PathBuf {
    directory.join("actions")
}

fn action_request_path(directory: &Path, incident: &str, request_id: &str) -> PathBuf {
    actions_dir(directory).join(format!("{incident}-{request_id}.json"))
}

fn action_running_marker_path(directory: &Path, incident: &str, request_id: &str) -> PathBuf {
    actions_dir(directory).join(format!("{incident}-{request_id}.running"))
}

/// The request id a directory entry's name spells for `incident`,
/// when that name is canonical at all. Exactly one `.json` comes
/// off, so a genuine dotted id such as `a.json` still works: it
/// lives at `<incident>-a.json.json`, and stripping every suffix
/// would trade a hang for a narrower filename grammar than enqueue
/// accepts. Reconcile judges this before opening anything, since a
/// stray entry has no business deciding whether the driver blocks.
fn canonical_request_id(file_name: &std::ffi::OsStr, incident: &str) -> Option<String> {
    let request_id = file_name
        .to_str()?
        .strip_prefix(incident)?
        .strip_prefix('-')?
        .strip_suffix(".json")?;
    valid_request_id(request_id).then(|| request_id.to_owned())
}

/// The incident and request id a directory entry's name spells,
/// when that name is canonical for any incident at all. The
/// incident is twelve hex characters by construction, so it comes
/// off the front and the rest goes through
/// [`canonical_request_id`]'s own grammar; a fold that covers
/// older incidents still judges the name before opening anything.
fn canonical_request_name(file_name: &std::ffi::OsStr) -> Option<(String, String)> {
    let incident = file_name.to_str()?.get(..12)?;
    if !valid_incident_id(incident) {
        return None;
    }
    Some((
        incident.to_owned(),
        canonical_request_id(file_name, incident)?,
    ))
}

/// Whether a running marker stands at `path`. `Path::exists`
/// answers false for a dangling symlink, a link loop, or a
/// directory without search permission, and each of those is a
/// marker nobody can prove absent (#3437 review). Only `NotFound`
/// means absent here; any other error counts as standing, which
/// is the safe reading of evidence an effect may have started.
fn marker_stands(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Promote a queued entry whose running marker stands (#3437
/// review). The marker is evidence in its own right, so this runs
/// whether or not a bound request file could be read: gating it on
/// the file left queued work beside a marker and a missing,
/// unreadable or mismatched file to refuse as merely stale, which
/// claims an effect never fired when nobody knows that. Only a
/// queued entry moves, since a terminal receipt has already won
/// by the time a fold asks and nothing else is live work, and the
/// identity is validated before it names a path, because damaged
/// state shouldn't turn a request id into a path traversal.
fn promote_queued_if_marked(directory: &Path, action: &mut ActionRecord) {
    if action.status == "queued"
        && valid_incident_id(&action.incident)
        && valid_request_id(&action.request_id)
        && marker_stands(&action_running_marker_path(
            directory,
            &action.incident,
            &action.request_id,
        ))
    {
        action.status = "running".to_owned();
    }
}

/// What stands at a request path: nothing, a request, or something
/// nobody can use as one. Most readers want the last two folded
/// together, but a stale repeat must tell them apart (#3437
/// review), because an unreadable file may be a pending
/// replacement and blocks retained state from answering for its
/// id. Genuine absence doesn't, and neither does a readable file
/// that proves itself a different request.
enum ActionRequestRead {
    Absent,
    Unreadable,
    File(Box<ActionRequestFile>),
}

fn read_action_request_state(path: &Path) -> ActionRequestRead {
    // A canonical FIFO used to block reconcile, snapshots, both
    // writers, the enqueue-conflict check and the load
    // merge alike, so the reader shares the loader's nonblocking
    // regular-file open (#3437 review). The size bound is the
    // writers' bound too, and it's judged on one byte past it
    // rather than by truncation: a valid document padded with
    // whitespace used to read back however large the file had grown.
    let file = match open_regular_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return if path_is_absent(path) {
                ActionRequestRead::Absent
            } else {
                ActionRequestRead::Unreadable
            };
        }
        Err(_) => return ActionRequestRead::Unreadable,
    };
    let mut bytes = Vec::new();
    if file
        .take((DRIVER_DOCUMENT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > DRIVER_DOCUMENT_LIMIT
    {
        return ActionRequestRead::Unreadable;
    }
    match String::from_utf8(bytes)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .and_then(judge_action_request)
    {
        Some(file) => ActionRequestRead::File(Box::new(file)),
        None => ActionRequestRead::Unreadable,
    }
}

fn read_action_request(path: &Path) -> Option<ActionRequestFile> {
    // Anything the checked reading refuses simply isn't a request
    // here, where the caller has no older receipt to borrow.
    match read_action_request_state(path) {
        ActionRequestRead::File(file) => Some(*file),
        ActionRequestRead::Absent | ActionRequestRead::Unreadable => None,
    }
}

/// Judge one parsed request document as the reader judges it, or
/// answer nothing. Writers run their candidate through here before
/// they write, so the check they make can't drift from the one a
/// later read would apply.
fn judge_action_request(mut file: ActionRequestFile) -> Option<ActionRequestFile> {
    if file.schema != ACT_REQUEST_SCHEMA
        || !valid_incident_id(&file.incident)
        || !valid_request_id(&file.request_id)
        || file.action_sha256
            != action_sha256(
                &file.incident,
                &file.epoch,
                &file.request_id,
                &file.action,
                file.dry_run,
                &file.requester,
            )
    {
        return None;
    }
    serde_json::from_value::<TeamAction>(file.action.clone())
        .ok()
        .filter(|action| validate_action_shape(action).is_ok())?;
    // The receipt sits outside the request hash, so the hash proves
    // nothing about it. A receipt that isn't terminal proves no
    // finish — it mustn't answer a poll as one, and it mustn't clear
    // the running marker in reconcile — so it's dropped while the
    // file and its custody progress stand. A terminal receipt gets
    // its exit recomputed from its own status rather than trusted,
    // because dropping it over a bad code would be worse: its
    // writer already removed the marker, and a drain or kill would
    // look queued again.
    let receipt_exit = file.receipt.as_ref().and_then(|receipt| {
        is_terminal(&receipt.status).then(|| {
            terminal_exit_for(
                &receipt.status,
                &file.action,
                file.dry_run,
                receipt.verify_ok,
                receipt.explicit_yes,
            )
        })
    });
    match receipt_exit {
        Some(code) => {
            if let Some(receipt) = &mut file.receipt {
                receipt.exit_code = code;
            }
        }
        None => file.receipt = None,
    }
    Some(file)
}

/// What the request reader would make of a writer's candidate,
/// judged from the JSON the writer is about to put on disk rather
/// than from the struct behind it. The round trip is the point: a
/// timestamp JSON can't carry becomes `null` on the way out, and
/// only parsing it back shows that the file wouldn't read at all.
fn request_reads_back(value: &Value) -> Option<ActionRequestFile> {
    serde_json::from_value(value.clone())
        .ok()
        .and_then(judge_action_request)
}

/// The named refusal for a candidate the reader couldn't take back.
fn unreadable_request(path: &Path) -> AgentError {
    fail(format!(
        "refusing to write {}: the team act request reader couldn't read it back",
        path.display()
    ))
}

/// The canonical request file for exactly this request — incident,
/// id and stored hash all matching — or nothing. The hash is
/// compared as stored, never recomputed for a state entry: readers
/// demote a file's requester proof to claimed before copying it, so
/// a legitimate entry built from a proved caller won't re-hash to
/// its own stored value.
fn read_bound_action_request(
    directory: &Path,
    incident: &str,
    request_id: &str,
    action_sha256: &str,
) -> Option<ActionRequestFile> {
    if !valid_incident_id(incident) || !valid_request_id(request_id) {
        return None;
    }
    read_action_request(&action_request_path(directory, incident, request_id)).filter(|file| {
        file.incident == incident
            && file.request_id == request_id
            && file.action_sha256 == action_sha256
    })
}

/// Create one request file, or find the identical one already there.
/// The same request id naming a different action is a conflict, never
/// an overwrite.
pub fn enqueue_action(directory: &Path, request: &ActionRequestFile) -> Result<PathBuf> {
    let typed: TeamAction = serde_json::from_value(request.action.clone())
        .map_err(|error| fail(format!("invalid action: {error}")))?;
    validate_action_shape(&typed)?;
    if request.schema != ACT_REQUEST_SCHEMA
        || !valid_incident_id(&request.incident)
        || !valid_request_id(&request.request_id)
    {
        return Err(fail("invalid team act request"));
    }
    if request.action_sha256
        != action_sha256(
            &request.incident,
            &request.epoch,
            &request.request_id,
            &request.action,
            request.dry_run,
            &request.requester,
        )
    {
        return Err(fail("team act request hash does not match its fields"));
    }
    let dir = actions_dir(directory);
    agent_queue::fsio::create_private_directory(&dir, "team act requests", true, true)
        .map_err(|error| fail(error.to_string()))?;
    let path = action_request_path(directory, &request.incident, &request.request_id);
    let value = serde_json::to_value(request).map_err(|error| fail(error.to_string()))?;
    // The action's own fields are bounded, but the epoch and the
    // requester aren't, so a fresh request can cross the reader's
    // bound before any custody joins it. Creating it would leave
    // the caller polling a file no snapshot can see, so it's
    // refused by name here and the caller reports the refusal.
    if let Some(error) = oversize_driver_document(&path, "team act request", &value)? {
        return Err(error);
    }
    if request_reads_back(&value).is_none() {
        return Err(unreadable_request(&path));
    }
    match agent_queue::fsio::atomic_json_create(&path, &value) {
        Ok(()) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_action_request(&path)
                .ok_or_else(|| fail("existing team act request is unreadable"))?;
            if existing.action_sha256 == request.action_sha256
                && existing.incident == request.incident
                && existing.request_id == request.request_id
            {
                Ok(path)
            } else {
                Err(fail(format!(
                    "request id {} already names a different action for incident {}",
                    request.request_id, request.incident
                )))
            }
        }
        Err(error) => Err(fail(error.to_string())),
    }
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "refused" | "unknown")
}

/// Whether a status still owns its id. This isn't `!is_terminal`:
/// damage can leave a status that's neither, and such an entry
/// mustn't guard the id as though work were still in flight.
fn is_live(status: &str) -> bool {
    matches!(status, "queued" | "running")
}

/// The process exit a terminal status reports to its `team act`
/// caller: the kick mirror (0 healthy/delivered, 75 still pending,
/// 1 refused). Split from [`ActionRecord`] so a request file's
/// action can meet its receipt's status without a fake record.
fn terminal_exit_for(
    status: &str,
    action: &Value,
    dry_run: bool,
    verify_ok: Option<bool>,
    explicit_yes: Option<bool>,
) -> i32 {
    match status {
        "done" => {
            let name = action["action"].as_str().unwrap_or_default();
            if dry_run || matches!(name, "facts" | "escalate") {
                0
            } else if name == "declare-done" {
                if explicit_yes == Some(true) {
                    0
                } else {
                    1
                }
            } else if verify_ok == Some(true) {
                0
            } else {
                75
            }
        }
        _ => 1,
    }
}

fn terminal_exit_code(action: &ActionRecord) -> i32 {
    terminal_exit_for(
        &action.status,
        &action.action,
        action.dry_run,
        action.verify_ok,
        action.explicit_yes,
    )
}

/// The exit an action reports, derived from its status alone:
/// `Some` exactly when the status is terminal. The stored field is
/// only a cache of this value, and production always writes it
/// through the same rule, so recomputing is exact rather than a
/// guess — a codeless `done` answers its own report, `failed` at 0
/// stops being reportable, and a queued action holding a stale
/// code can't look finished. Callers judging terminal must ask
/// this, never the field.
pub(crate) fn terminal_exit(action: &ActionRecord) -> Option<i32> {
    is_terminal(&action.status).then(|| terminal_exit_code(action))
}

/// The one custody rule every driver document merges by, over the
/// three lists themselves so a request file's progress can share it
/// with a state entry. Damage and retractions union first, then the
/// retractions filter the ids that already stood and the ids
/// arriving alike, and only what's left unions in. That order is
/// the whole point (#3437 review): a plan saved a dead candidate's
/// prompts durably, so a later merge of that same progress mustn't
/// return them, while damage that named no ids at all still has to
/// survive. Lists already holding a duplicate come back deduped,
/// first order kept, since a hand-damaged document shouldn't make a
/// warning repeat itself.
fn merge_custody_lists(
    unrestored: &mut Vec<String>,
    damage: &mut Vec<String>,
    retracted: &mut Vec<String>,
    ids: &[String],
    new_damage: &[String],
    new_retracted: &[String],
) {
    let union = |held: &mut Vec<String>, arriving: &[String]| {
        let mut merged: Vec<String> = Vec::new();
        for item in held.drain(..).chain(arriving.iter().cloned()) {
            if !merged.contains(&item) {
                merged.push(item);
            }
        }
        *held = merged;
    };
    union(damage, new_damage);
    union(retracted, new_retracted);
    unrestored.retain(|id| !retracted.contains(id));
    let arriving: Vec<String> = ids
        .iter()
        .filter(|id| !retracted.contains(id))
        .cloned()
        .collect();
    union(unrestored, &arriving);
}

/// `rows` with every dry-run retirement gone, in place. A dry row
/// is one plan's judgement at the moment it ran, exactly as
/// restore treats it: nothing may carry it past a newer plan or a
/// real outcome, because neither a saved document nor a poll can
/// know whether another route retired the file, custody landed
/// beside it, or another journal took its path under a different
/// digest.
fn drop_planned_retirements(rows: &mut Vec<crate::subagents::RetiredJournal>) {
    rows.retain(|row| !row.dry_run);
}

/// Fold retirements into `held` on this action's terms. Where a
/// real outcome has answered for the lane, real rows alone may
/// stand — the ones already held and the ones arriving alike,
/// since a mutation an earlier attempt made still happened when a
/// rerun retires nothing, while no plan survives in either
/// direction. Without an outcome the rows merge by
/// `merge_retired`'s own identity rule, which is what a live plan
/// beside a real retirement needs.
fn merge_retired_for_action(
    held: &mut Vec<crate::subagents::RetiredJournal>,
    more: &[crate::subagents::RetiredJournal],
    outcome_known: bool,
) {
    if outcome_known {
        drop_planned_retirements(held);
        crate::subagents::merge_retired(
            held,
            &more
                .iter()
                .filter(|row| !row.dry_run)
                .cloned()
                .collect::<Vec<_>>(),
        );
    } else {
        crate::subagents::merge_retired(held, more);
    }
}

/// Fold one document's retirements into an action, with that
/// document's word on whether a real outcome answered for the
/// lane. The flag only ever moves one way — a document that never
/// saw the outcome can't take it back, however new its other
/// fields are — and it lands before the rows do, so the merge
/// already knows whether a dry-run row among them may stand. The
/// CLI's polling merge comes through here too, since a poll that
/// saw the plan early holds exactly the stale copy this guards.
pub(crate) fn fold_retired_into_action(
    action: &mut ActionRecord,
    rows: &[crate::subagents::RetiredJournal],
    outcome_known: bool,
) {
    action.retirement_outcome_known |= outcome_known;
    let known = action.retirement_outcome_known;
    merge_retired_for_action(&mut action.retired_switch_journals, rows, known);
}

/// Merge one custody reading into an action by
/// [`merge_custody_lists`], then rebuild its warnings from the whole
/// result: the sentence naming the prompts first, the damage
/// warning beside it or alone when no ids remain, and the
/// retirement note last, the order a revive row names them in.
/// Retirements aren't a parameter, because they're a mutation
/// record rather than a reading a later judgement supersedes: a
/// caller holding new ones folds them into the action with
/// [`fold_retired_into_action`] before calling this, and this
/// dedupes whatever stands — a real row still beating the dry-run
/// one for the same journal — before it derives the note, so a
/// hand-damaged document can't make the warning repeat a
/// retirement either. Where a real outcome has answered for the
/// lane, the dry-run rows go first, however they got here: the
/// flag is the action's own, so a caller that merged rows some
/// other way, or a document a hand edit left holding both, still
/// can't quote a plan the effect disproved. A real retirement is
/// never cleared here, which is what lets a replacement retract
/// every id and still report the journal it moved. Rebuilding whether
/// anything grew or not matters, because progress in a request file
/// carries no sentence of its own and a receipt's sentence names
/// only the receipt's half of a union. Every merge into an action —
/// state, progress, receipt, reconcile, snapshot, load and the CLI's
/// polling merge included — goes through here, while the file's own
/// progress shares the lists rule above, so no caller can keep a
/// subset's note or drop the damage half.
pub(crate) fn merge_custody_into_action(
    action: &mut ActionRecord,
    ids: &[String],
    damage: &[String],
    retracted: &[String],
) {
    merge_custody_lists(
        &mut action.orphan_custody_unrestored,
        &mut action.orphan_custody_damage,
        &mut action.orphan_custody_retracted,
        ids,
        damage,
        retracted,
    );
    let mut retired = Vec::new();
    merge_retired_for_action(
        &mut retired,
        &std::mem::take(&mut action.retired_switch_journals),
        action.retirement_outcome_known,
    );
    action.retired_switch_journals = retired;
    action.warnings = [
        crate::subagents::orphan_custody_note(&action.orphan_custody_unrestored),
        crate::subagents::custody_damage_warning(&action.orphan_custody_damage),
        crate::subagents::retirement_note(&action.retired_switch_journals),
    ]
    .into_iter()
    .flatten()
    .collect();
}

/// Bring the stored cache back to [`terminal_exit`].
fn normalize_action_exit(action: &mut ActionRecord) {
    action.exit_code = terminal_exit(action);
}

/// Judge an action's status, then its exit. A status outside the
/// closed set becomes `unknown` rather than refusing the whole
/// record, and the choice matters in both directions. Nobody can
/// prove whether the effect fired, so `unknown` is the only safe
/// reading — a drain or kill must never run again on a guess —
/// while its custody stays exactly where it stood. It's terminal,
/// so the entry stops owning its id and a different request can
/// reuse it; left alone it blocked that id forever, and refusing
/// the record would have blocked the whole team instead, since
/// the driver can't start past damaged state. An exact duplicate
/// still refuses the record, because no per-entry reading can
/// decide which copy is real.
fn normalize_action(action: &mut ActionRecord) {
    if !is_terminal(&action.status) && !is_live(&action.status) {
        action.status = "unknown".to_owned();
        action.detail = "unreadable action status in driver state".to_owned();
    }
    normalize_action_exit(action);
    // The custody lists go through their own rule too, even when no
    // other document merged in: a retracted id a hand edit left in
    // the unrestored set shouldn't be quoted, and the warnings are
    // derived rather than trusted as stored.
    merge_custody_into_action(action, &[], &[], &[]);
}

fn receipt_of(action: &ActionRecord) -> Option<ActionReceipt> {
    is_terminal(&action.status).then(|| ActionReceipt {
        status: action.status.clone(),
        detail: action.detail.clone(),
        verify_ok: action.verify_ok,
        explicit_yes: action.explicit_yes,
        started_at: action.started_at,
        finished_at: action.finished_at.unwrap_or(action.requested_at),
        exit_code: terminal_exit_code(action),
        matched_comm: action.matched_comm.clone(),
        matched_cmdline_sha256: action.matched_cmdline_sha256.clone(),
        matched_start: action.matched_start,
        matched_cwd: action.matched_cwd.clone(),
        kill_log: action.kill_log.clone(),
        orphan_custody_unrestored: action.orphan_custody_unrestored.clone(),
        orphan_custody_damage: action.orphan_custody_damage.clone(),
        orphan_custody_retracted: action.orphan_custody_retracted.clone(),
        retired_switch_journals: action.retired_switch_journals.clone(),
        retirement_outcome_known: action.retirement_outcome_known,
        warnings: action.warnings.clone(),
    })
}

/// Write an action's terminal receipt into its bound request file,
/// answering whether the ledger now holds it. `false` covers a
/// nonterminal action, a file that's missing, unreadable or another
/// request's, and a standing receipt whose status still disagrees
/// with the merged action, while a real write error still
/// propagates. The boolean is what a closeout prune has to ask
/// (#3437 review): treating an unbound file as plain success let
/// the prune destroy the only custody copy the closeout had just
/// saved to state. An ordinary finish discards it, since state
/// stays the authority there and nothing is about to drop the entry.
///
/// A union the reader couldn't take back is `false` too, and the
/// file and its marker both stand (#3437 review). Folding custody
/// and rebuilt warnings into a bound file that already sat near
/// [`DRIVER_DOCUMENT_LIMIT`] used to push it past the bound and
/// still answer `true`, which licensed a prune of the only readable
/// copy. The candidate is now measured and judged as the reader
/// would judge it before anything writes, and a write that does
/// land has to read back through the bound reader, receipt and
/// all, before it counts as the ledger holding anything. Erroring
/// instead would skip an ordinary finish's state save, which is
/// the copy that can still carry the outcome.
///
/// The file merges into a copy before anything writes, because the
/// receipt standing there may be one this action never saw. A kill
/// writes its `done` receipt and its evidence, dies before saving
/// state, and its file becomes unreadable before the next boot, so
/// that closeout quite correctly retains `unknown`; overwriting the
/// file once somebody repairs its permissions would then destroy
/// the only copy of what actually happened. Merging first lets that
/// receipt answer the `unknown` instead, with the custody from
/// every source beside it. A disagreement the merge couldn't settle
/// gets no winner at all here, since nothing in either document proves
/// which finish was real, and keeping both costs an entry while
/// picking one costs a receipt.
fn write_action_receipt(directory: &Path, action: &ActionRecord) -> Result<bool> {
    write_action_receipt_clearing(directory, action, true)
}

fn write_action_receipt_clearing(
    directory: &Path,
    action: &ActionRecord,
    clear_marker: bool,
) -> Result<bool> {
    if !valid_incident_id(&action.incident) || !valid_request_id(&action.request_id) {
        return Ok(false);
    }
    if receipt_of(action).is_none() {
        return Ok(false);
    }
    let path = action_request_path(directory, &action.incident, &action.request_id);
    // A canonical filename can hold another request's document, so
    // a mismatch is treated exactly as an unreadable file: nothing
    // is written and the marker stands. Erroring here would skip
    // the caller's state save and lose custody over a file that
    // isn't even this request's.
    let Some(mut file) = read_bound_action_request(
        directory,
        &action.incident,
        &action.request_id,
        &action.action_sha256,
    ) else {
        return Ok(false);
    };
    let mut merged = action.clone();
    let running_marker = marker_stands(&action_running_marker_path(
        directory,
        &action.incident,
        &action.request_id,
    ));
    merge_action_request(&mut merged, &file, running_marker);
    if file
        .receipt
        .as_ref()
        .is_some_and(|receipt| receipt.status != merged.status)
    {
        return Ok(false);
    }
    let Some(mut receipt) = receipt_of(&merged) else {
        return Ok(false);
    };
    // The ledger's own action decides the exit the reader will
    // recompute. A state entry can hold a hand-damaged action beside
    // the genuine stored hash, and deriving the code from that copy
    // would leave every repair reading back as a different receipt.
    receipt.exit_code = terminal_exit_for(
        &receipt.status,
        &file.action,
        file.dry_run,
        receipt.verify_ok,
        receipt.explicit_yes,
    );
    // The progress beside the receipt takes the same answer
    // (#3437 loser retirement). A progress write that failed after
    // the outcome save leaves the plan standing here, and writing
    // a clean receipt over it would leave one file quoting a
    // retirement its own receipt disproved, whatever reconcile
    // makes of the flag when it reads them together. Only the
    // retirements move: the ids and damage a union would duplicate
    // into progress stay where they stood, since the receipt
    // already holds them and the reader's bound is real.
    if merged.retirement_outcome_known {
        file.retirement_outcome_known = true;
        merge_retired_for_action(
            &mut file.retired_switch_journals,
            &merged.retired_switch_journals,
            true,
        );
    }
    file.receipt = Some(receipt.clone());
    let value = serde_json::to_value(&file).map_err(|error| fail(error.to_string()))?;
    let refusal = oversize_driver_document(&path, "team act request", &value)?.or_else(|| {
        (request_reads_back(&value).and_then(|read| read.receipt) != Some(receipt.clone()))
            .then(|| unreadable_request(&path))
    });
    if let Some(error) = refusal {
        eprintln!(
            "agentctl team driver: receipt for {} isn't in its request file, \
             so the state entry stays the copy that holds it: {error}",
            action.request_id
        );
        return Ok(false);
    }
    crate::agent::atomic_json(&path, &value).map_err(|error| fail(error.to_string()))?;
    // Proof, not optimism: only the bound reader handing this exact
    // receipt back says the ledger holds it, and only then may the
    // marker go. A file that changed under the write keeps both.
    if read_bound_action_request(
        directory,
        &action.incident,
        &action.request_id,
        &action.action_sha256,
    )
    .and_then(|read| read.receipt)
        != Some(receipt)
    {
        eprintln!(
            "agentctl team driver: receipt for {} didn't read back from {}, \
             so the state entry stays the copy that holds it",
            action.request_id,
            path.display()
        );
        return Ok(false);
    }
    if clear_marker {
        let _ = std::fs::remove_file(action_running_marker_path(
            directory,
            &action.incident,
            &action.request_id,
        ));
    }
    Ok(true)
}

/// Whether this exact request's terminal receipt is durable in its
/// bound request file, which is the only licence a closeout has to
/// prune the state entry. Identity is the whole triple — incident,
/// request id and stored hash — through the bound reader, so a
/// same-id file naming another request never answers for this one.
///
/// The bound file merges into the entry itself first, and that
/// ordering is the whole licence (#3437 review). An entry retained
/// because its file wouldn't read can reach a later boot holding
/// an inferred `unknown` beside a `done` receipt, and the file may
/// only have become readable after the last fold, so this check
/// asks for itself rather than trusting one. Merging here means
/// the entry the prune might keep already carries the receipt's status, evidence
/// and custody, and the receipt it might repair is the union rather
/// than the state half alone. A standing receipt that already
/// matches that union needs no write, since the bound reader has
/// just handed it back whole. Anything else gets one best-effort
/// repair through the writer, which merges the file it actually
/// found, refuses a standing disagreement, and counts the repair
/// only once the bound reader returns that exact receipt, so a
/// `false` retains both copies — an oversized union included. A
/// repair that can't land answers the same way instead of
/// erroring, since an unwritable `actions/` shouldn't newly wedge
/// the whole driver over work that's already terminal.
fn terminal_receipt_in_ledger(
    directory: &Path,
    action: &mut ActionRecord,
    other_live: bool,
) -> bool {
    let Some(file) = merge_bound_action_request(directory, action) else {
        return false;
    };
    let Some(receipt) = receipt_of(action) else {
        return false;
    };
    if file
        .receipt
        .as_ref()
        .is_some_and(|standing| standing.status != action.status)
    {
        return false;
    }
    // An exact receipt beside progress that still quotes the plan
    // its outcome disproved isn't exact enough: the writer below
    // scrubs that progress, and skipping it would prune the state
    // entry behind a file contradicting itself.
    let progress_quotes_a_plan = action.retirement_outcome_known
        && (!file.retirement_outcome_known
            || file.retired_switch_journals.iter().any(|row| row.dry_run));
    if file.receipt.as_ref() == Some(&receipt) && !progress_quotes_a_plan {
        // An already-exact receipt licenses the prune, so its
        // marker can go with it unless live work shares the id;
        // leaving it would fold the terminal file straight back in.
        if !other_live {
            let _ = std::fs::remove_file(action_running_marker_path(
                directory,
                &action.incident,
                &action.request_id,
            ));
        }
        return true;
    }
    write_action_receipt_clearing(directory, action, !other_live).unwrap_or(false)
}

/// Merge an action's custody into its request file, as the progress
/// the ledger keeps beside the running marker (#3437 review), by the
/// same rule a state entry merges: damage and retractions union in
/// and a retracted prompt leaves the file's set too. Retirements
/// are the one part the current action owns rather than unions
/// (#3437 loser retirement), because this writer runs only after
/// a fresh plan or a real outcome and a union would hand the file
/// back the very plan either of those just replaced. Real rows
/// still union from both sides, since a state rewrite may have
/// lost one only the file remembers, while the file's dry-run
/// rows go and the action's own — this plan's, or none where an
/// outcome answered — stand in their place. The outcome flag
/// unions from the action, the progress and any receipt, so a
/// stale action can't write a plan over a lane the file already
/// knows was answered. Damage, a retraction or a retirement alone still writes, since a
/// reading every copy let down names no ids, an empty loser set
/// still retires a journal, and that's exactly the progress a
/// marker-only reconcile would otherwise rebuild silent, and so
/// does a clearing: a new plan that found nothing, or an outcome
/// that retired nothing, has an empty set to write precisely
/// where the file still holds the old plan. A write that would
/// change nothing doesn't touch the file at all, which is what
/// keeps a clean action from rewriting its request on every
/// outcome. A request the driver can't read, or a canonical file that names another
/// request, is left alone, as the receipt writer leaves it, since
/// state still carries the set. A union past the reader's bound is
/// an error by
/// name rather than a write (#3437 review), which the core prints
/// as the progress failure it is; replacing a readable file with
/// one no reconcile can see would lose the progress that did land
/// as well as the set that didn't.
fn write_action_custody(directory: &Path, action: &ActionRecord) -> Result<()> {
    if !valid_incident_id(&action.incident) || !valid_request_id(&action.request_id) {
        return Ok(());
    }
    let path = action_request_path(directory, &action.incident, &action.request_id);
    let Some(mut file) = read_bound_action_request(
        directory,
        &action.incident,
        &action.request_id,
        &action.action_sha256,
    ) else {
        return Ok(());
    };
    let before = file.clone();
    let outcome_known = action.retirement_outcome_known
        || file.retirement_outcome_known
        || file
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.retirement_outcome_known);
    file.retirement_outcome_known = outcome_known;
    merge_custody_lists(
        &mut file.orphan_custody_unrestored,
        &mut file.orphan_custody_damage,
        &mut file.orphan_custody_retracted,
        &action.orphan_custody_unrestored,
        &action.orphan_custody_damage,
        &action.orphan_custody_retracted,
    );
    if outcome_known {
        merge_retired_for_action(
            &mut file.retired_switch_journals,
            &action.retired_switch_journals,
            true,
        );
    } else {
        drop_planned_retirements(&mut file.retired_switch_journals);
        crate::subagents::merge_retired(
            &mut file.retired_switch_journals,
            &action.retired_switch_journals,
        );
    }
    if file == before {
        return Ok(());
    }
    let value = serde_json::to_value(&file).map_err(|error| fail(error.to_string()))?;
    if let Some(error) = oversize_driver_document(&path, "team act request", &value)? {
        return Err(error);
    }
    if request_reads_back(&value).is_none() {
        return Err(unreadable_request(&path));
    }
    crate::agent::atomic_json(&path, &value).map_err(|error| fail(error.to_string()))
}

/// [`write_action_custody`] as the core calls it: best-effort, never
/// a gate (#3437 review). State has already been saved by then, so
/// an unwritable `actions/` beside a writable `state.json` mustn't
/// stop the revive running, throw away an outcome state already
/// holds, or keep the carry standing — the progress is the copy that
/// survives a state rewrite, which is worth a line on stderr, but
/// the state save is the only thing consumption waits for. A real
/// write error on the terminal receipt stays fatal, since that's
/// the ledger a repeat answers from, while a union the reader
/// couldn't take back leaves the state entry standing instead.
fn record_action_custody_progress(directory: &Path, action: &ActionRecord) {
    if let Err(error) = write_action_custody(directory, action) {
        eprintln!(
            "agentctl team driver: custody progress for {} not recorded in its \
             request file, though state holds it: {error}",
            action.request_id
        );
    }
}

/// Fill each kill-evidence field the action never recorded from a
/// receipt that agrees with it (#3437 review). Treating any one
/// standing field as the whole set left an entry holding only
/// `matched_comm` without the receipt's other four, and the repair
/// then wrote that thinner copy back over the fuller one before a
/// prune. Where both documents hold a field and they disagree, the
/// state's value stands: a concrete entry stands in a reading on
/// every other field here, and nothing in either document proves
/// the receipt's copy of that one field is the verified one. The
/// caller has already bound the file to this request and matched
/// the statuses, which is what makes the receipt evidence about
/// this finish at all.
fn fill_missing_kill_evidence(action: &mut ActionRecord, receipt: &ActionReceipt) {
    if action.matched_comm.is_none() {
        action.matched_comm = receipt.matched_comm.clone();
    }
    if action.matched_cmdline_sha256.is_none() {
        action.matched_cmdline_sha256 = receipt.matched_cmdline_sha256.clone();
    }
    if action.matched_start.is_none() {
        action.matched_start = receipt.matched_start;
    }
    if action.matched_cwd.is_none() {
        action.matched_cwd = receipt.matched_cwd.clone();
    }
    if action.kill_log.is_none() {
        action.kill_log = receipt.kill_log.clone();
    }
}

/// Apply a request file's terminal receipt to an action. Custody
/// merges rather than replacing (#3437 review): the progress the
/// file recorded and the set state already held can each name a
/// prompt the receipt's writer hadn't seen, the receipt's
/// retractions filter both, and the sentences are rebuilt for the
/// whole result. Evidence the receipt doesn't carry stays where it
/// stood, field by field (#3437 review): a running kill records
/// what it verified before the verify-after, so a receipt written
/// without a working directory, a verify result or an explicit
/// judgement isn't proof that none of those was ever recorded. A
/// field the receipt does carry wins, since this receipt is the
/// document that settled the status; only its gaps defer to state.
fn apply_receipt(action: &mut ActionRecord, receipt: &ActionReceipt) {
    action.status = receipt.status.clone();
    action.detail = receipt.detail.clone();
    action.verify_ok = receipt.verify_ok.or(action.verify_ok);
    action.explicit_yes = receipt.explicit_yes.or(action.explicit_yes);
    action.started_at = receipt.started_at.or(action.started_at);
    action.finished_at = Some(receipt.finished_at);
    action.exit_code = Some(receipt.exit_code);
    if receipt.matched_comm.is_some() {
        action.matched_comm = receipt.matched_comm.clone();
    }
    if receipt.matched_cmdline_sha256.is_some() {
        action.matched_cmdline_sha256 = receipt.matched_cmdline_sha256.clone();
    }
    if receipt.matched_start.is_some() {
        action.matched_start = receipt.matched_start;
    }
    if receipt.matched_cwd.is_some() {
        action.matched_cwd = receipt.matched_cwd.clone();
    }
    if receipt.kill_log.is_some() {
        action.kill_log = receipt.kill_log.clone();
    }
    // Before the custody merge, which is what rebuilds the warnings
    // from the whole result. The receipt's word on the outcome
    // rides with its rows, so a receipt that retired nothing still
    // takes the plan out of the entry it answers.
    fold_retired_into_action(
        action,
        &receipt.retired_switch_journals,
        receipt.retirement_outcome_known,
    );
    merge_custody_into_action(
        action,
        &receipt.orphan_custody_unrestored,
        &receipt.orphan_custody_damage,
        &receipt.orphan_custody_retracted,
    );
}

/// Merge what a request file knows into the action state already
/// holds, with reconcile's precedence. A terminal receipt beats a
/// non-terminal entry, and it beats an `unknown` one whenever it
/// says something concrete, because `unknown` isn't a finding about
/// the effect — it's what a driver records when nobody can prove
/// whether the effect fired, which is exactly the question a
/// receipt that has since become readable answers. A concrete
/// entry stands in a reading, though the writer won't use that
/// precedence to overwrite a receipt saying something else, and a
/// running marker promotes a queued entry the state never caught
/// up with. Custody ids pick no winner. The progress, the receipt
/// and the state entry all merge in, retractions filtering every
/// source and damage surviving whichever branch the status took,
/// while a real outcome any source knows of keeps the retirements
/// to the real rows alone. Where the
/// two statuses agree, the receipt also fills what the entry never
/// recorded — a kill's evidence above all, since a terminal entry
/// can hold the right answer with only part of the proof beside
/// it, and each missing field fills on its own —
/// while a disagreement borrows no evidence from a finish the entry
/// doesn't believe happened. The exit is recomputed from whichever
/// status stood, so a codeless terminal doesn't read as pending and
/// a queued entry holding a stale code doesn't read as finished,
/// receipt or no receipt (#3437 review). Two documents whose stored request
/// hashes differ don't name the same request, however they share
/// an incident and an id — the file's hash already validated
/// against its own fields on read, while a state entry's is only
/// ever compared as stored, since its demoted requester proof
/// won't re-hash — so a hand-edited or replaced file merges
/// nothing at all rather than lending its receipt to another
/// action.
///
/// Once the triple binds them, the file's request fields are the
/// canonical ones (#3437 review). State's copy used to stand, so
/// hand-damaged state could sail past a closeout holding the new
/// epoch, and a flipped `dry_run` would execute what the ledger
/// recorded as a dry run. Adoption comes before custody, the
/// receipt and normalization, which is what makes the recomputed
/// exit read the file's action too. `requested_at` sits outside
/// the request hash, so the hash doesn't prove it; the file is
/// still the one canonical copy. The requester's proof demotes
/// here rather than in each caller, because a bound merge at load
/// or closeout would otherwise put a proved caller from disk back
/// into state.
fn merge_action_request(action: &mut ActionRecord, file: &ActionRequestFile, running_marker: bool) {
    if action.incident != file.incident
        || action.request_id != file.request_id
        || action.action_sha256 != file.action_sha256
    {
        normalize_action(action);
        return;
    }
    action.epoch = file.epoch.clone();
    action.action = file.action.clone();
    action.dry_run = file.dry_run;
    action.requester = file.requester.clone();
    action.requester.proof = "claimed".to_owned();
    action.requested_at = file.requested_at;
    // Whether a real outcome answered for this lane comes from
    // every source before any of them merges (#3437 loser
    // retirement). The receipt may hold the only copy — its
    // progress write failed, or an older writer rewrote state —
    // and folding the progress first on its own terms would let
    // the planned row standing there back into an action the
    // receipt was about to answer. Custody still picks no winner
    // for the ids; this flag only decides whether a plan may stand
    // beside them.
    action.retirement_outcome_known |= file.retirement_outcome_known
        || file
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.retirement_outcome_known);
    // Progress before the receipt on purpose: a progress write that
    // failed can leave a planned candidate standing in the file, and
    // the receipt's retraction is what has to filter it back out.
    // Retirements fold in the same order and ahead of each merge, so
    // a receipt's real row beats the progress's planned one for the
    // same journal and the rebuilt warning names the union.
    fold_retired_into_action(
        action,
        &file.retired_switch_journals,
        file.retirement_outcome_known,
    );
    merge_custody_into_action(
        action,
        &file.orphan_custody_unrestored,
        &file.orphan_custody_damage,
        &file.orphan_custody_retracted,
    );
    match &file.receipt {
        Some(receipt)
            if !is_terminal(&action.status)
                || (action.status == "unknown" && receipt.status != "unknown") =>
        {
            apply_receipt(action, receipt)
        }
        Some(receipt) => {
            fold_retired_into_action(
                action,
                &receipt.retired_switch_journals,
                receipt.retirement_outcome_known,
            );
            merge_custody_into_action(
                action,
                &receipt.orphan_custody_unrestored,
                &receipt.orphan_custody_damage,
                &receipt.orphan_custody_retracted,
            );
            if receipt.status == action.status {
                if action.detail.is_empty() {
                    action.detail = receipt.detail.clone();
                }
                action.verify_ok = action.verify_ok.or(receipt.verify_ok);
                action.explicit_yes = action.explicit_yes.or(receipt.explicit_yes);
                action.started_at = action.started_at.or(receipt.started_at);
                action.finished_at = action.finished_at.or(Some(receipt.finished_at));
                fill_missing_kill_evidence(action, receipt);
            }
        }
        None if action.status == "queued" && running_marker => {
            action.status = "running".to_owned();
        }
        None => {}
    }
    // After the receipt, so an unreadable status the file can still
    // answer for takes the receipt's reading rather than `unknown`.
    normalize_action(action);
}

/// Merge an action's own bound request file into it, with the real
/// marker state, and answer the file as it stood before the merge.
/// Reconcile folds a whole incident at once, so every narrower
/// caller — every entry at load, an older
/// incident at closeout, the prune's ledger check — comes through here rather than
/// rebuilding a private version of the precedence. `None` is a file
/// that's missing, unreadable or another request's. It lends the
/// entry nothing, but a standing marker still promotes queued
/// work to running (#3437 review), since the marker never needed
/// the file to say an effect may have started.
fn merge_bound_action_request(
    directory: &Path,
    action: &mut ActionRecord,
) -> Option<ActionRequestFile> {
    let Some(file) = read_bound_action_request(
        directory,
        &action.incident,
        &action.request_id,
        &action.action_sha256,
    ) else {
        promote_queued_if_marked(directory, action);
        normalize_action(action);
        return None;
    };
    let running_marker = marker_stands(&action_running_marker_path(
        directory,
        &action.incident,
        &action.request_id,
    ));
    merge_action_request(action, &file, running_marker);
    Some(file)
}

/// The action a request file alone describes, for an entry state
/// doesn't hold: queued, running when its marker stands, or terminal
/// from its receipt, with the custody progress merged in either way
/// (#3437 review). A marker-only entry written before that progress
/// existed still rebuilds empty, and nothing here pretends
/// otherwise. The caller has already demoted the file's requester
/// to claimed, as every reader of a file from disk must.
fn action_from_request(file: &ActionRequestFile, running_marker: bool) -> ActionRecord {
    let mut entry = ActionRecord {
        request_id: file.request_id.clone(),
        incident: file.incident.clone(),
        epoch: file.epoch.clone(),
        action: file.action.clone(),
        action_sha256: file.action_sha256.clone(),
        dry_run: file.dry_run,
        requester: file.requester.clone(),
        status: "queued".to_owned(),
        requested_at: file.requested_at,
        started_at: None,
        finished_at: None,
        detail: String::new(),
        verify_ok: None,
        explicit_yes: None,
        exit_code: None,
        matched_comm: None,
        matched_cmdline_sha256: None,
        matched_start: None,
        matched_cwd: None,
        kill_log: None,
        orphan_custody_unrestored: Vec::new(),
        orphan_custody_damage: Vec::new(),
        orphan_custody_retracted: Vec::new(),
        retired_switch_journals: Vec::new(),
        retirement_outcome_known: false,
        warnings: Vec::new(),
    };
    merge_action_request(&mut entry, file, running_marker);
    entry
}

/// One action as every durable source describes it now, without
/// changing any of them (#3437 review). The `team act` caller used
/// to read `state.json` alone, so a driver that died between writing
/// a receipt and saving state left it pending until another driver
/// reconciled, and the custody in the entry it did read went no
/// further than a status string. This lookup applies reconcile's
/// own precedence instead: a terminal receipt beats a non-terminal
/// state entry and an `unknown` one it can answer, a concrete entry
/// stands, and a missing
/// entry comes from the request file, its marker and the custody
/// progress the driver recorded. Custody ids union from every source,
/// while a real outcome any source knows of keeps the retirements
/// to the real rows alone.
/// An entry state holds still answers when its request file can't be
/// read, and a file's requester demotes to claimed, as it does for
/// the driver. `record` is the caller's latest load, `None` when no
/// state stands at all.
///
/// `action_sha256` is the hash of the request the caller just
/// enqueued, and it decides identity on both sides: an incident and
/// an id alone can't say which request is being asked about once a
/// lost file has let a different request reuse the id, so a state
/// entry or a canonical file holding another hash simply isn't
/// this request, whichever of them stands.
pub fn action_snapshot(
    directory: &Path,
    record: Option<&DriverRecord>,
    incident: &str,
    request_id: &str,
    action_sha256: &str,
) -> Option<ActionRecord> {
    action_snapshot_bound(directory, record, incident, request_id, action_sha256).0
}

/// [`action_snapshot`] beside whether its bound request file could
/// be read, which is what tells a polling caller that this
/// reading's request fields are canonical rather than state's.
pub(crate) fn action_snapshot_bound(
    directory: &Path,
    record: Option<&DriverRecord>,
    incident: &str,
    request_id: &str,
    action_sha256: &str,
) -> (Option<ActionRecord>, bool) {
    if !valid_incident_id(incident) || !valid_request_id(request_id) {
        return (None, false);
    }
    let state = record.and_then(|record| {
        record
            .actions
            .iter()
            .find(|action| {
                action.incident == incident
                    && action.request_id == request_id
                    && action.action_sha256 == action_sha256
            })
            .cloned()
    });
    let Some(mut file) = read_bound_action_request(directory, incident, request_id, action_sha256)
    else {
        return (
            state.map(|mut action| {
                // The marker answers for itself here too, so a poll
                // doesn't call work queued that may already have run.
                promote_queued_if_marked(directory, &mut action);
                normalize_action(&mut action);
                action
            }),
            false,
        );
    };
    // A file's proof is its writer's claim, however it was written.
    file.requester.proof = "claimed".to_owned();
    let running_marker =
        marker_stands(&action_running_marker_path(directory, incident, request_id));
    (
        Some(match state {
            Some(mut action) => {
                merge_action_request(&mut action, &file, running_marker);
                action
            }
            None => action_from_request(&file, running_marker),
        }),
        true,
    )
}

/// What a stale repeat may read back. An unreadable canonical file
/// is its own answer, because the caller has to name it rather
/// than print an older receipt or a bare stale refusal.
pub(crate) enum StaleActionReplay {
    /// The one terminal candidate the repeat names.
    Terminal(Box<ActionRecord>),
    /// A canonical file stands there that nobody can use as this
    /// request, so retained state can't answer for its id.
    UnreadableCanonical(PathBuf),
    /// Nothing terminal, and nothing unreadable in the way.
    Nothing,
}

/// A terminal request under an incident the record has moved
/// past, found by the fields a repeat still knows (#3437 review).
/// The caller can't rebuild the hash, since the old epoch isn't in
/// current state, so the canonical file, or retained entries when
/// no file matches, supply a hash whose action, dry-run flag and
/// requester name match the repeat. That one candidate then goes
/// through the ordinary snapshot, which is what keeps receipt
/// precedence and custody in one rule. Pending work answers
/// nothing here: reading a receipt back shouldn't enqueue or kick
/// anything.
pub(crate) fn terminal_action_by_request(
    directory: &Path,
    record: Option<&DriverRecord>,
    incident: &str,
    request_id: &str,
    typed: &TeamAction,
    dry_run: bool,
    requester: &RequesterRecord,
) -> StaleActionReplay {
    if !valid_incident_id(incident) || !valid_request_id(request_id) {
        return StaleActionReplay::Nothing;
    }
    let Some(action) = serde_json::to_value(typed).ok() else {
        return StaleActionReplay::Nothing;
    };
    let matches =
        |candidate: &Value, candidate_dry: bool, candidate_requester: &RequesterRecord| {
            candidate == &action
                && candidate_dry == dry_run
                && candidate_requester.kind == requester.kind
                && candidate_requester.label == requester.label
        };
    // A matching canonical file is the only candidate, pending
    // included: a replacement that reused the id after a manager
    // restart differs from the older terminal entry only in the
    // epoch inside its hash, so skipping past its pending file
    // would print another request's receipt and custody. A file
    // that stands there unreadable — a pipe, damaged or oversized
    // JSON, a document naming another incident or id, a dangling
    // leaf or collection — blocks the state fallback for exactly
    // that reason (#3437 review): the reader used to fold it into
    // absence, so an unreadable pending replacement borrowed the
    // older receipt the readable one couldn't. A readable file
    // for this id whose visible fields differ stays a different
    // request the repeat didn't name, as before.
    let canonical = action_request_path(directory, incident, request_id);
    match read_action_request_state(&canonical) {
        ActionRequestRead::Unreadable => return StaleActionReplay::UnreadableCanonical(canonical),
        ActionRequestRead::File(file)
            if file.incident != incident || file.request_id != request_id =>
        {
            return StaleActionReplay::UnreadableCanonical(canonical)
        }
        ActionRequestRead::File(file) if matches(&file.action, file.dry_run, &file.requester) => {
            return match action_snapshot(
                directory,
                record,
                incident,
                request_id,
                &file.action_sha256,
            )
            .filter(|action| terminal_exit(action).is_some())
            {
                Some(action) => StaleActionReplay::Terminal(Box::new(action)),
                None => StaleActionReplay::Nothing,
            };
        }
        ActionRequestRead::Absent | ActionRequestRead::File(_) => {}
    }
    // State alone answers only when the visible fields name exactly
    // one hash, for the same reason.
    let mut hashes: Vec<String> = Vec::new();
    if let Some(record) = record {
        for entry in &record.actions {
            if entry.incident == incident
                && entry.request_id == request_id
                && matches(&entry.action, entry.dry_run, &entry.requester)
                && !hashes.contains(&entry.action_sha256)
            {
                hashes.push(entry.action_sha256.clone());
            }
        }
    }
    let [hash] = hashes.as_slice() else {
        return StaleActionReplay::Nothing;
    };
    match action_snapshot(directory, record, incident, request_id, hash)
        .filter(|action| terminal_exit(action).is_some())
    {
        Some(action) => StaleActionReplay::Terminal(Box::new(action)),
        None => StaleActionReplay::Nothing,
    }
}

/// Fold the record's own incident alone. Production folds always
/// name their scope now, so only tests ask for this one.
#[cfg(test)]
fn reconcile_action_requests(directory: &Path, record: &mut DriverRecord) {
    let incident = record.incident.clone();
    reconcile_action_requests_scoped(
        directory,
        record,
        &|candidate| candidate == incident.as_str(),
        &|_| false,
    )
}

/// Fold the included incidents' request files into the record: new
/// files become queued actions; a terminal receipt a state rewrite
/// lost is restored from its file, so no effect ever runs twice for
/// one request. The custody progress in each file merges in both
/// branches (#3437 review), so a revive only its marker remembers
/// keeps the prompts its plan and outcome named. One fold covers
/// every included incident together rather than one pass each,
/// because normalizing at the end of an earlier pass would judge a
/// bogus status before its own receipt had a chance to answer.
///
/// Only the canonical filename for a file's own incident and id
/// counts, since a stray copy under another name could otherwise
/// finish the real request or clear its marker, and the name is
/// judged before anything opens (#3437 review): reading every entry
/// first meant a stray FIFO blocked the driver outright, while the
/// reader's nonblocking regular-file check covers a canonical one.
/// A file whose contents name another incident or id still doesn't
/// count, however canonical its own name looked. Every standing
/// entry's exit is recomputed first, including ones no file names,
/// while an unreadable status is judged only at the end, once a
/// receipt has had its chance to answer for it. Standing markers
/// promote what's still queued at that same end, so a bound
/// terminal receipt wins first and an entry no readable file names
/// still reads as running.
fn reconcile_action_requests_scoped(
    directory: &Path,
    record: &mut DriverRecord,
    include: &dyn Fn(&str) -> bool,
    skip_pruned: &dyn Fn(&str) -> bool,
) {
    for action in &mut record.actions {
        normalize_action_exit(action);
    }
    let Ok(entries) = std::fs::read_dir(actions_dir(directory)) else {
        for action in &mut record.actions {
            promote_queued_if_marked(directory, action);
            normalize_action(action);
        }
        return;
    };
    let mut files: Vec<ActionRequestFile> = entries
        .flatten()
        .filter_map(|entry| {
            let (incident, request_id) = canonical_request_name(&entry.file_name())?;
            if !include(&incident) {
                return None;
            }
            read_action_request(&entry.path())
                .filter(|file| file.incident == incident && file.request_id == request_id)
        })
        .collect();
    files.sort_by(|a, b| {
        a.requested_at
            .total_cmp(&b.requested_at)
            .then_with(|| a.incident.cmp(&b.incident))
            .then_with(|| a.request_id.cmp(&b.request_id))
    });
    for mut file in files {
        // A file's proof is its writer's claim, however it was written:
        // the driver never treats a requester from disk as proved.
        file.requester.proof = "claimed".to_owned();
        let marker = action_running_marker_path(directory, &file.incident, &file.request_id);
        // Stored hashes first, on the merge's own terms (#3437
        // review). An exact entry merges. With no exact entry, a
        // same-id entry that's still queued or running keeps the old
        // guard whole: nothing merges or folds, and the marker
        // stands, since deleting it for a different request would
        // let a queued entry whose effect may already have started
        // run again. Same-id entries that are all terminal don't
        // swallow the file, though — that's a genuinely new request
        // that reused the id after the old file was lost — so it
        // folds beside them and both stand. Keeping the old entry
        // costs little, because the hash now distinguishes them
        // everywhere it matters, while replacing state wholesale
        // would drop its custody. The marker stays keyed by incident
        // and id, so a new request arriving beside a leftover marker
        // reads as running and goes through ordinary recovery, which
        // is the safe reading of a marker nobody can attribute.
        let exact = record.actions.iter().position(|seen| {
            seen.request_id == file.request_id
                && seen.incident == file.incident
                && seen.action_sha256 == file.action_sha256
        });
        // Live, not merely non-terminal: an unreadable status
        // isn't work in flight, and it mustn't hold the id against
        // a new request in this pass or any later one.
        let other_live = record.actions.iter().enumerate().any(|(index, seen)| {
            Some(index) != exact
                && seen.request_id == file.request_id
                && seen.incident == file.incident
                && is_live(&seen.status)
        });
        if exact.is_none() && other_live {
            continue;
        }
        // A terminal file no entry names is a receipt a prune
        // already left in the ledger, and the reader judged that
        // receipt before we saw it, so a sweep over older incidents
        // shouldn't resurrect history on every pass (#3437 review).
        // This isn't a second prune licence, since there's no state
        // entry anyone is dropping. A marker still standing beside
        // it folds anyway, because that's the blocked replacement
        // whose fold is what clears the shared marker.
        if exact.is_none()
            && file.receipt.is_some()
            && skip_pruned(&file.incident)
            && !marker_stands(&marker)
        {
            continue;
        }
        // A receipt here is terminal by construction, since the
        // reader dropped any other kind, but it clears the shared
        // marker only when no other same-id entry is still live.
        if file.receipt.is_some() && !other_live {
            let _ = std::fs::remove_file(&marker);
        }
        let running_marker = marker_stands(&marker);
        match exact {
            Some(index) => merge_action_request(&mut record.actions[index], &file, running_marker),
            None => record
                .actions
                .push(action_from_request(&file, running_marker)),
        }
    }
    for action in &mut record.actions {
        promote_queued_if_marked(directory, action);
        normalize_action(action);
    }
}

/// Close out actions a dead driver left `running`: re-runnable verbs
/// requeue (their effects are idempotent or already-locked downstream),
/// while drain, kill-pid, and escalate become `unknown` — nobody can
/// prove whether they fired, and they must never fire twice on a guess.
/// A leftover `.running` marker beside the request file is the proof an
/// effect may have started even when state.json was rewritten since.
///
/// A stale epoch and expiry both come before the verb (#3437
/// review). An epoch transition closes the marked work it can see,
/// but a caller can enqueue a marked request after another driver
/// has already moved the epoch, and the next fold reads it as
/// running with no transition left to catch it. Requeueing it
/// would let the queue refuse it as stale, which claims the effect
/// never fired when nobody knows that, and an expired marked
/// revive had the same shape: recovery deleted its marker and the
/// queue refused it as expired. Both close `unknown` here with
/// custody from the plan saved first. An action too damaged to type
/// can't plan and can't be judged rerunnable either, so it closes
/// `unknown` with the custody it already stored, rather than
/// requeueing without its marker for the queue to refuse. True
/// means a bounded run's deadline stopped it between actions.
fn recover_running_actions_bounded<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    effects: &mut E,
    clock: &dyn Fn() -> f64,
    stop_at: Option<&RunDeadline>,
) -> Result<bool> {
    for index in 0..record.actions.len() {
        if record.actions[index].status != "running"
            || record.actions[index].incident != record.incident
        {
            continue;
        }
        // One recovery is the unit that may overrun, since its plan
        // and receipt belong together; the next one doesn't start.
        // The wall reading below is expiry's and the receipt's, not
        // the deadline's.
        let now = clock();
        if run_deadline_reached(stop_at) {
            return Ok(true);
        }
        if !valid_incident_id(&record.actions[index].incident)
            || !valid_request_id(&record.actions[index].request_id)
        {
            // Damaged identity names no safe path, so this closes
            // on stored custody alone and touches no request file.
            finish_action(
                directory,
                record,
                index,
                "unknown",
                "invalid request identity",
                None,
                None,
                now,
            )?;
            continue;
        }
        let stale = record.actions[index].epoch != record.epoch;
        if stale || now - record.actions[index].requested_at > ACT_EXPIRY_SECONDS {
            let detail = if stale {
                "epoch changed while running"
            } else {
                "expired while running"
            };
            save_planned_custody_for_stored_action(directory, effects, record, index, now)?;
            finish_action(directory, record, index, "unknown", detail, None, None, now)?;
            continue;
        }
        let typed = serde_json::from_value::<TeamAction>(record.actions[index].action.clone())
            .ok()
            .filter(|action| validate_action_shape(action).is_ok());
        match typed {
            Some(
                TeamAction::Drain { .. } | TeamAction::KillPid { .. } | TeamAction::Escalate { .. },
            )
            | None => {
                finish_action(
                    directory,
                    record,
                    index,
                    "unknown",
                    "driver died while running",
                    None,
                    None,
                    now,
                )?;
            }
            _ => {
                // The fields ride into the rerun intact, a planned
                // retirement included: the driver died without an
                // outcome, so the plan is still the freshest record
                // of what stood there. It isn't the rerun's answer,
                // though. The rerun plans again before its effect,
                // which replaces the plan whole, and its real
                // outcome then drops whatever plan stands.
                let _ = std::fs::remove_file(action_running_marker_path(
                    directory,
                    &record.actions[index].incident,
                    &record.actions[index].request_id,
                ));
                record.actions[index].status = "queued".to_owned();
                record.actions[index].started_at = None;
                normalize_action_exit(&mut record.actions[index]);
            }
        }
    }
    Ok(false)
}

/// Unbounded recovery at one reading, for the tests that judge
/// recovery itself rather than a run's deadline.
#[cfg(test)]
fn recover_running_actions<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    effects: &mut E,
    now: f64,
) -> Result<()> {
    recover_running_actions_bounded(directory, record, effects, &|| now, None)?;
    Ok(())
}

/// Close the live actions a verdict names, folding again after
/// each pass that closed anything (#3437 review). One pass isn't
/// enough wherever blocked reuse can stand: reconcile correctly
/// skips a different request B beside live A under one id, so
/// closing A without folding again would leave B with no entry and
/// no receipt. The loop ends when a pass closes nothing, and
/// that's a real bound rather than a hope, since each pass that
/// continues terminalized an identity no fold can resurrect and
/// the files already standing are finite.
///
/// Each live entry merges its own bound file before the verdict
/// sees it, whatever incident it belongs to and however current
/// state claims it is. Judging state's word first is how a
/// hand-damaged epoch sailed past a closeout and a marked revive
/// read as merely stale, while the merge adopts the canonical
/// request fields, lets a terminal receipt win, and promotes
/// queued work whose marker stands beside no readable file. A
/// merge that terminalizes the entry counts as a close, since a
/// request blocked beside it still needs the fold; adoption and
/// promotion alone don't, or the loop couldn't end. A revive's
/// carry comes from the plan and is saved before either receipt, as on every
/// other finish, damage included. True means a bounded run's
/// deadline stopped it between actions, or before a refold: each
/// finish saved its receipt first, so the next run's fixpoint
/// resumes with whatever still stands live.
fn close_action_fixpoint<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    effects: &mut E,
    now: &dyn Fn() -> f64,
    stop_at: Option<&RunDeadline>,
    verdict: &dyn Fn(&ActionRecord) -> Option<(&'static str, &'static str)>,
    refold: &mut dyn FnMut(&mut DriverRecord),
) -> Result<bool> {
    loop {
        let mut closed_any = false;
        for index in 0..record.actions.len() {
            if !is_live(&record.actions[index].status) {
                continue;
            }
            if run_deadline_reached(stop_at) {
                return Ok(true);
            }
            let _bound = merge_bound_action_request(directory, &mut record.actions[index]);
            let Some((status, detail)) = verdict(&record.actions[index]) else {
                if !is_live(&record.actions[index].status) {
                    closed_any = true;
                }
                continue;
            };
            let now = now();
            save_planned_custody_for_stored_action(directory, effects, record, index, now)?;
            finish_action(directory, record, index, status, detail, None, None, now)?;
            closed_any = true;
        }
        if !closed_any {
            return Ok(false);
        }
        if run_deadline_reached(stop_at) {
            return Ok(true);
        }
        refold(record);
    }
}

/// Reconcile, then recover whatever the fold left `running`, and
/// save when either step changed anything. Every reconcile inside
/// a run goes through here, not just the one at startup: a request
/// that arrives mid-run beside a standing marker folds as
/// `running`, and since `Exit` and the resident wait look only for
/// queued work, it would otherwise sit there until its caller's
/// deadline, however often that caller kicks again.
///
/// The fold covers every incident and closes live work stranded
/// under an older one before recovering the current incident
/// (#3437 review). The CLI binds a request to the state it read, so
/// a concurrent driver can finish its closeout and move the
/// incident before the enqueue lands; filtering every later fold
/// to the new incident left that request polling forever, and a
/// blocked reuse older than the recorded incident had the same
/// gap. Closing it here means a request landing during an effect
/// gets its receipt in that same run, while one landing after the
/// run gets it on the next. The sweep doesn't prune: retained
/// terminal entries wait for a transition's ledger check, rather
/// than every resident poll retrying a repair that can't land.
/// The cost is worth naming, since request files aren't deleted
/// and each reconcile now opens every canonical one. Pruned
/// terminal files outside the current incident don't resurrect,
/// which is what keeps that cost from becoming state growth.
///
/// Recovery this often is safe because the driver lock is held for
/// the whole run and no action can be in flight at a reconcile
/// point. `run_queued_action` runs synchronously inside one effect
/// and either finishes its action or propagates an error that ends
/// the run, so a `running` entry here always means a dead driver
/// or a marker nobody can attribute, never this process at work.
fn reconcile_and_recover<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    effects: &mut E,
    clock: &dyn Fn() -> f64,
    stop_at: Option<&RunDeadline>,
) -> Result<bool> {
    // One fold is a unit a deadline can't split, so it's checked
    // before it and between the actions after it (#3437 review).
    // True means the deadline stopped this pass; whatever it had
    // already changed stands saved below either way. Both clocks
    // are read fresh where they're needed, since a fixed reading
    // from the loop top wouldn't notice a closeout's own time
    // passing.
    if run_deadline_reached(stop_at) {
        return Ok(true);
    }
    let actions_before = record.actions.clone();
    let current = record.incident.clone();
    reconcile_action_requests_scoped(directory, record, &|_| true, &|incident| {
        incident != current.as_str()
    });
    let mut stopped = close_action_fixpoint(
        directory,
        record,
        effects,
        clock,
        stop_at,
        &|action| stranded_closeout(action, &current),
        &mut |record| {
            reconcile_action_requests_scoped(
                directory,
                record,
                &|incident| incident != current.as_str(),
                &|_| true,
            )
        },
    )?;
    if !stopped {
        stopped = recover_running_actions_bounded(directory, record, effects, clock, stop_at)?;
    }
    if record.actions != actions_before {
        save_record(directory, record, clock())?;
    }
    Ok(stopped)
}

/// The one-driver lock, held only while a run can still return it.
/// Its holder unlocks explicitly on drop: releasing by closing the
/// descriptor alone would keep the lock held while any child forked
/// under it sits between fork and exec, and the next kick's try
/// would spuriously find it busy.
pub struct DriverLock {
    _file: agent_queue::fsio::HeldLock,
}

/// Take the one-driver lock without waiting: `None` while another run
/// holds it, which is how a second kick only reports state.
pub fn try_acquire_lock(directory: &Path) -> Result<Option<DriverLock>> {
    let file =
        agent_queue::fsio::open_private_lock(&directory.join("driver.lock"), "team driver lock")
            .map_err(|error| fail(error.to_string()))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(DriverLock {
            _file: agent_queue::fsio::HeldLock::new(file),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(fail(format!("cannot lock the team driver state: {error}"))),
    }
}

/// Wait used between concrete re-checks while resident; exposed so the
/// CLI help and fakes name the same bound.
pub const RESIDENT_POLL: Duration = Duration::from_secs(RESIDENT_POLL_SECONDS);

/// Whether a run did the work or found it already owned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunAction {
    /// This invocation held the lock and ran the machine.
    Ran,
    /// Another invocation holds the lock; the record is its state.
    AlreadyRunning,
}

/// Process exit for a finished or reported driver state: 0 only for a
/// verified-healthy team or a delivered escalation, 75 while recovery
/// is still pending (the boot-unit retry-later class).
pub fn exit_code(record: &DriverRecord) -> i32 {
    if record.abstract_state.driver == State::Healthy || record.abstract_state.delivered {
        0
    } else {
        75
    }
}

/// Apply one model event to a record: the shared [`crate::team_model::step`]
/// decides, this stamps the concrete deadline and handoff receipt the
/// transition implies. Saving is the caller's job, once per effect.
fn apply_event(
    table: &[crate::team_model::Transition],
    record: &mut DriverRecord,
    event: crate::team_model::Event,
    now: f64,
    options: &DriverOptions,
) -> Result<()> {
    use crate::team_model::Event;
    let from = record.abstract_state.driver;
    let (next, effects) = crate::team_model::step(table, &record.abstract_state, event)
        .ok_or_else(|| fail(format!("no transition from {from:?} on {event:?}")))?;
    record.abstract_state = next;
    record.pending_effects = effects;
    if next.driver != from {
        record.entered_at = now;
    }
    match event {
        Event::VerifyFailLead => {
            let deadline = now + options.handoff_timeout.as_secs_f64();
            record.deadline = Some(deadline);
            record.handoff = Some(HandoffRecord {
                lead: options.lead.clone().unwrap_or_default(),
                message_id: handoff_message_id(record),
                checks: failed_checks(&record.last_verify),
                sent_at: None,
                deadline: Some(deadline),
            });
        }
        Event::Kick | Event::NewEpoch | Event::DetectMissing | Event::DetectClean => {
            record.deadline = None;
        }
        _ => {}
    }
    if next.driver == State::Healthy {
        record.deadline = None;
        record.wake = WakeRecord {
            outcome: "none".to_owned(),
            ..WakeRecord::default()
        };
    }
    record.sync_mirrors(now);
    Ok(())
}

/// Validate one typed action against the fresh manifest and state.
/// Production effects re-check their own domain rules (configured
/// units, pins, bridge targets) before acting.
/// A queued request's expiry: bound to its incident and epoch at
/// enqueue, and refused as expired once it is older than this many
/// seconds, so a later driver never executes a stale revive or
/// start-unit from a dead incident (review 6).
pub const ACT_EXPIRY_SECONDS: f64 = 1800.0;

fn validate_action(
    record: &DriverRecord,
    manifest: &Value,
    action: &TeamAction,
) -> std::result::Result<(), String> {
    validate_action_shape(action).map_err(|error| error.to_string())?;
    let recovery_effect = matches!(
        action,
        TeamAction::Revive { .. }
            | TeamAction::StartUnit { .. }
            | TeamAction::ResetUnit { .. }
            | TeamAction::Drain { .. }
            | TeamAction::KillPid { .. }
    );
    if recovery_effect
        && !matches!(
            record.abstract_state.driver,
            State::Restore | State::Verify | State::Handoff | State::Escalate
        )
    {
        return Err("no recovery action outside an incident state".to_owned());
    }
    let desired: Vec<&str> = manifest["desired"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let agent_row = |agent: &str| {
        manifest["agents"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["name"] == agent))
    };
    match action {
        TeamAction::Revive { agent } => {
            if !desired.contains(&agent.as_str()) {
                return Err("agent is not in the desired set".to_owned());
            }
            match agent_row(agent) {
                Some(row) if row["native_session_present"] == serde_json::json!(true) => Ok(()),
                _ => Err("no recorded native session; candidates are report-only".to_owned()),
            }
        }
        TeamAction::Drain { agent } => {
            if !desired.contains(&agent.as_str()) {
                return Err("agent is not in the desired set".to_owned());
            }
            let at_prompt = manifest["verify"]["checks"]
                .as_array()
                .is_some_and(|checks| {
                    checks.iter().any(|row| {
                        row["name"] == "pane-at-prompt"
                            && row["subject"] == agent.as_str()
                            && row["status"] == "pass"
                            && row["evidence"]
                                .as_str()
                                .is_some_and(|text| text.contains("input prompt"))
                    })
                });
            // A pass also covers a working pane with a follow-up editor;
            // the act layer refuses working delivery on every harness.
            let idle = agent_row(agent).is_some_and(|row| {
                matches!(row["agent_status"].as_str(), Some("idle" | "done"))
                    && matches!(
                        row["lifecycle"].as_str(),
                        Some("running" | "starting" | "adopted")
                    )
            });
            if at_prompt && idle {
                Ok(())
            } else if at_prompt {
                Err("pane is working; drain requires an idle composer".to_owned())
            } else {
                Err("pane is not explicitly at a prompt".to_owned())
            }
        }
        TeamAction::StartUnit { unit } | TeamAction::ResetUnit { unit } => {
            let configured = manifest["units"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["name"] == unit.as_str()));
            if configured {
                Ok(())
            } else {
                Err("unit is not configured for this team".to_owned())
            }
        }
        TeamAction::KillPid { boot_id, .. } => {
            if boot_id == &record.boot_id {
                Ok(())
            } else {
                Err("kill-pid boot id does not match this boot".to_owned())
            }
        }
        TeamAction::Facts | TeamAction::DeclareDone | TeamAction::Escalate { .. } => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_action(
    directory: &Path,
    record: &mut DriverRecord,
    index: usize,
    status: &str,
    detail: &str,
    verify_ok: Option<bool>,
    explicit_yes: Option<bool>,
    now: f64,
) -> Result<()> {
    record.actions[index].status = status.to_owned();
    record.actions[index].detail = detail.to_owned();
    record.actions[index].verify_ok = verify_ok;
    record.actions[index].explicit_yes = explicit_yes;
    record.actions[index].finished_at = Some(now);
    record.actions[index].exit_code = Some(terminal_exit_code(&record.actions[index]));
    // A finish no plan reached — an invalid action, a stale drain —
    // still quotes only what the custody rule leaves standing.
    merge_custody_into_action(&mut record.actions[index], &[], &[], &[]);
    let action = record.actions[index].clone();
    // Discarded on purpose: an ordinary finish keeps state as the
    // authority, so an unbound file, or a union past the reader's
    // bound, isn't a failure here; the save that follows is what
    // carries the outcome either way. The closeout prune asks `terminal_receipt_in_ledger` before it
    // drops anything.
    write_action_receipt(directory, &action).map(|_in_ledger| ())
}

/// Name the custody a revive action's plan and lane held, in
/// memory, and answer the plan (#3437 review). One helper for
/// every path that can write a receipt, since the ordinary one
/// wasn't the only one: a manifest that couldn't be built, a
/// validation refusal, a stale epoch, an expired request and a
/// marker already present all finished bare at one point, before
/// any plan had run, though the carry was standing there to be
/// named. Only a revive plans anything, so no other action pays
/// for a manager it doesn't need, and planning answers a set and
/// a verdict rather than a result, which is what
/// lets an early finish call this without an error of the plan's
/// masking the refusal the caller came to report. Nothing here
/// writes; [`save_planned_custody`] is the caller every path uses,
/// so no finish can leave the terminal receipt as the first
/// durable copy of the set this named.
fn record_planned_custody<E: DriverEffects>(
    effects: &mut E,
    record: &mut DriverRecord,
    index: usize,
    typed: &TeamAction,
) -> crate::subagents::PlannedOrphanCustody {
    if !matches!(typed, TeamAction::Revive { .. }) {
        return crate::subagents::PlannedOrphanCustody::default();
    }
    let planned = effects.planned_unrestored_custody(record, typed);
    // The damage rides with the ids, and a retraction the action
    // already learned still filters whatever this plan names. A
    // planned retirement doesn't compose that way, though, on the
    // terms restore settled: it belongs to the plan that judged
    // it, so this plan replaces the last one's dry rows whole
    // rather than keeping two plans for one journal, or a plan for
    // a file another route has since retired. A lane a real
    // outcome already answered takes no new plan at all — its
    // retirement record is real rows only for the life of the
    // request, and only a rerun's returned effect can add to it —
    // while the ids and damage this plan read still merge,
    // since those are the carry standing now.
    //
    // What's left standing is the deliberate unknown-outcome
    // answer. A driver that dies inside the effect, or an effect
    // that returns no outcome at all, leaves this plan as the only
    // record that a judged loser stood there, and the plan may
    // survive on exactly those terms: dry rows, in the dry tense
    // the retirement note gives them, claiming what a real run
    // would retire and never that a journal moved, stopped pinning
    // the lane or can be read under custody/retired/. Recovery
    // doesn't make it permanent. A requeued revive plans again
    // before its effect, and the finishes that close marked work
    // as unknown plan first too where the action still types, so
    // the plan a receipt quotes is the freshest judgement the
    // driver could make, and the next
    // real outcome replaces it whole.
    drop_planned_retirements(&mut record.actions[index].retired_switch_journals);
    fold_retired_into_action(&mut record.actions[index], &planned.retired, false);
    merge_custody_into_action(
        &mut record.actions[index],
        &planned.unrestored,
        &planned.damage,
        &[],
    );
    planned
}

/// Plan a revive's custody and make it durable before the caller
/// runs an effect or writes any receipt: state first, then the
/// request file's best-effort progress, then the plan back for a dry
/// run's verdict. It saves whenever any custody list stands rather
/// than only when the ids grew, since "grew" assumes an earlier save
/// already put the set on disk, that assumption gets harder to
/// defend as more finishes share this helper, and damage, a
/// retraction or a retirement with no ids left is still custody a
/// receipt mustn't be the first durable copy of.
/// [`finish_action`] still writes the receipt before the terminal
/// state mirror — that ordering is deliberate, and by then the
/// custody is already durable, so the receipt only carries status.
fn save_planned_custody<E: DriverEffects>(
    directory: &Path,
    effects: &mut E,
    record: &mut DriverRecord,
    index: usize,
    typed: &TeamAction,
    now: f64,
) -> Result<crate::subagents::PlannedOrphanCustody> {
    let before = record.actions[index].clone();
    let planned = record_planned_custody(effects, record, index, typed);
    let action = &record.actions[index];
    // A changed action saves beside a standing one, because the
    // clearing is itself the news: an empty loser that stood only
    // on the last plan leaves every list empty when this plan
    // finds nothing, and skipping the save would leave both
    // documents quoting the file that's already gone.
    if *action != before
        || !action.orphan_custody_unrestored.is_empty()
        || !action.orphan_custody_damage.is_empty()
        || !action.orphan_custody_retracted.is_empty()
        || !action.retired_switch_journals.is_empty()
    {
        save_record(directory, record, now)?;
        record_action_custody_progress(directory, &record.actions[index]);
    }
    Ok(planned)
}

/// [`save_planned_custody`] for an entry only its stored JSON
/// describes, which is what an epoch closeout and stale-epoch
/// recovery hold. An action that won't type, or whose shape no longer
/// validates, can't plan — there's no typed revive to plan with — so
/// its stored custody is what the receipt carries, exactly as the
/// queue's invalid-action finish leaves it.
fn save_planned_custody_for_stored_action<E: DriverEffects>(
    directory: &Path,
    effects: &mut E,
    record: &mut DriverRecord,
    index: usize,
    now: f64,
) -> Result<()> {
    if let Ok(typed) = serde_json::from_value::<TeamAction>(record.actions[index].action.clone()) {
        if validate_action_shape(&typed).is_ok() {
            save_planned_custody(directory, effects, record, index, &typed, now)?;
        }
    }
    Ok(())
}

/// Execute the oldest queued action for this incident. The caller has
/// already applied the model transition persisting RunQueuedAction.
fn run_queued_action<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    effects: &mut E,
    now: f64,
) -> Result<()> {
    let Some(index) = record
        .actions
        .iter()
        .position(|action| action.status == "queued" && action.incident == record.incident)
    else {
        return Ok(());
    };
    let entry = record.actions[index].clone();
    if !valid_incident_id(&entry.incident) || !valid_request_id(&entry.request_id) {
        // Before planning or building any request path: a damaged
        // id used to fall through to the create-only marker open
        // and wedge every later run on the same error.
        return finish_action(
            directory,
            record,
            index,
            "refused",
            "invalid request identity",
            None,
            None,
            now,
        );
    }
    let typed = serde_json::from_value::<TeamAction>(entry.action.clone())
        .ok()
        .filter(|action| validate_action_shape(action).is_ok());
    // A marker that appeared after reconcile comes before every
    // refusal below (#3437 review). The create-only open used to be
    // the only check, and it sat behind the invalid, stale and
    // expired finishes, so work whose effect may have fired closed
    // as though it provably hadn't. It reads as running in saved
    // state before the plan, as the marker finish always has; an
    // action too damaged to type can't plan, and its stored custody
    // still rides into the receipt.
    let marker = action_running_marker_path(directory, &entry.incident, &entry.request_id);
    if marker_stands(&marker) {
        record.actions[index].status = "running".to_owned();
        record.actions[index].started_at = Some(now);
        if let Some(typed) = &typed {
            save_planned_custody(directory, effects, record, index, typed, now)?;
        }
        return finish_action(
            directory,
            record,
            index,
            "unknown",
            "running marker already present",
            None,
            None,
            now,
        );
    }
    let Some(typed) = typed else {
        // The one early finish that can't plan: there's no typed
        // revive to plan with.
        return finish_action(
            directory,
            record,
            index,
            "refused",
            "invalid action",
            None,
            None,
            now,
        );
    };
    if entry.epoch != record.epoch {
        // Before `running` and before any marker: the receipt is
        // the only report the caller reads, and the lane's carry is
        // standing there whether this epoch can act on it or not.
        // The plan's blocked verdict is ignored, as a real revive
        // ignores it.
        save_planned_custody(directory, effects, record, index, &typed, now)?;
        return finish_action(
            directory,
            record,
            index,
            "refused",
            "stale epoch",
            None,
            None,
            now,
        );
    }
    if now - entry.requested_at > ACT_EXPIRY_SECONDS {
        save_planned_custody(directory, effects, record, index, &typed, now)?;
        return finish_action(
            directory,
            record,
            index,
            "refused",
            "expired request",
            None,
            None,
            now,
        );
    }
    record.actions[index].status = "running".to_owned();
    record.actions[index].started_at = Some(now);
    // The create-only marker is the crash proof an effect may have
    // started, independent of any later state.json rewrite. Its
    // `AlreadyExists` arm stays as the race guard behind the check
    // above.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(mut file) => {
            use std::io::Write;
            let _ = writeln!(file, "{}", entry.request_id);
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // The same shape as the other early finishes: name and
            // save the carry before the receipt, which is what
            // removes the marker.
            save_planned_custody(directory, effects, record, index, &typed, now)?;
            return finish_action(
                directory,
                record,
                index,
                "unknown",
                "running marker already present",
                None,
                None,
                now,
            );
        }
        Err(error) => return Err(fail(error.to_string())),
    }
    save_record(directory, record, now)?;
    let pre = match effects.manifest(record) {
        Ok(outcome) => outcome,
        Err(error) => {
            record.last_error = Some(error.to_string());
            // A revive that never got its manifest still has a carry
            // standing beside it, and this receipt is the only report
            // the caller reads (#3437 review). The set is saved to
            // state and progress first, though, so a receipt write
            // that fails — or a death between plan and receipt —
            // doesn't leave it existing nowhere durable.
            save_planned_custody(directory, effects, record, index, &typed, now)?;
            return finish_action(
                directory,
                record,
                index,
                "failed",
                "manifest unavailable",
                None,
                None,
                now,
            );
        }
    };
    let manifest = pre.manifest.clone();
    record.manifest = Some(manifest.clone());
    if let Err(detail) = validate_action(record, &manifest, &typed) {
        // The same for a refusal the manifest decided: a lane outside
        // the desired set, or one with no recorded session, can still
        // be holding settled prompts.
        save_planned_custody(directory, effects, record, index, &typed, now)?;
        return finish_action(
            directory,
            record,
            index,
            "refused",
            &detail,
            Some(crate::team_verify::verify_ok(&pre.verify)),
            Some(explicit_yes_of(&manifest, &pre.verify)),
            now,
        );
    }
    // What a revive's plan and lane held goes in the saved action before
    // the effect runs (#3437 review), a dry run's receipt naming it
    // on the same terms as any plan. The effect alone couldn't carry
    // it: a driver killed during the revive or its drain leaves
    // recovery to requeue the action beside a lane the second revive
    // finds live and plans as a skip. Recovery preserves the
    // action's other fields, so the saved set is what the rerun's
    // receipt writes either way. State is saved first and the
    // request file gets the same set as best-effort progress after
    // it, whenever any custody list stands rather than only when
    // the ids grew,
    // because the file is the ledger a state rewrite can't take away
    // and a requeued action whose new plan added nothing still needs
    // repairing there. The order and the tolerance both matter: a
    // progress write that could fail the action meant an unwritable
    // `actions/` beside a writable `state.json` stopped the revive
    // running at all, which is worse than losing the second copy.
    let planned = save_planned_custody(directory, effects, record, index, &typed, now)?;
    if entry.dry_run {
        // Only a dry run consults the plan's verdict (#3437 review).
        // A blocked plan hadn't validated the lane, however much
        // custody it named, so answering `done` and exit 0 was the
        // one thing a dry run must never do; `refused` exits 1 by
        // the existing rule and the receipt still names the set
        // merged above. A real revive ignores the verdict below and
        // makes its own refusal, since the lane can change between
        // the plan and the effect. The detail stays closed, because
        // a plan's reason is an error's own prose.
        let (status, detail) = if planned.blocked {
            ("refused", "dry run: the revive plan is blocked")
        } else {
            ("done", "dry run: validated, no effect run")
        };
        return finish_action(
            directory,
            record,
            index,
            status,
            detail,
            Some(crate::team_verify::verify_ok(&pre.verify)),
            Some(explicit_yes_of(&manifest, &pre.verify)),
            now,
        );
    }
    // An escalate action is recorded as delivered before any route runs,
    // so a crash in the delivery window closes unknown (above) instead
    // of ever sending the same text twice.
    let escalate_was_delivered = record.escalation.delivered_at.is_some();
    let escalate_pre_delivered =
        matches!(typed, TeamAction::Escalate { .. }) && !escalate_was_delivered;
    if escalate_pre_delivered {
        record.escalation.delivered_at = Some(now);
        save_record(directory, record, now)?;
    }
    // An `Err` here is no outcome, not a known failure of the
    // lane: production reaches it only where the manager wouldn't
    // open, before any revive ran, so the fresh plan above stands
    // on its dry terms beside the failed receipt. A revive that
    // ran and refused answers `Ok` with its structured outcome,
    // and that outcome is what answers for the lane below.
    let mut outcome = match effects.act(record, &typed, &manifest, &entry.requester) {
        Ok(outcome) => outcome,
        Err(error) => {
            record.last_error = Some(error.to_string());
            return finish_action(
                directory,
                record,
                index,
                "failed",
                "effect failed",
                None,
                None,
                now,
            );
        }
    };
    if let Some(kill) = &outcome.kill {
        record.actions[index].matched_comm = Some(kill.comm.clone());
        record.actions[index].matched_cmdline_sha256 = Some(kill.cmdline_sha256.clone());
        record.actions[index].matched_start = Some(kill.starttime);
        record.actions[index].matched_cwd = kill.cwd.clone();
        record.actions[index].kill_log = Some(kill.log_path.clone());
    }
    // Before the status is judged, as the kill evidence is recorded
    // (#3437): the revive read the carry again under its own locks,
    // so a settle that landed after the plan is in its outcome
    // alone, and a non-done status or a verify-after that can't run
    // must still leave those prompts in the receipt. An error
    // outcome carries the structured set beside its closed detail
    // now, and merging keeps the planned ids beside it, so the
    // receipt names the union rather than either half. The outcome's
    // damage and retractions merge with it, which is what takes a
    // dead candidate's planned prompts back out of the durable set
    // and keeps a copy nobody could read from going silent.
    //
    // A replacement is the one outcome that union can't honour
    // (#3437 review). The revive answers with no ids and no damage
    // of its own, since nothing it captured belongs to the generation
    // that now answers, but the planned set is already durable in
    // state and in the request file, and the candidate's retractions
    // alone wouldn't clear the rest of it. So the core retracts every
    // id the action holds, and anything the outcome named with them,
    // beside the outcome's own list. Persisted retractions are what
    // make that stick: a progress write that fails after this save
    // leaves the plan standing in the file, and the next reconcile
    // filters it right back out. Damage deliberately stays, even
    // though a real carry sentence can name the prompt it choked on
    // ("prompt old-1 stands in it twice"): no persisted list could
    // retract a sentence, so clearing it here would only let that
    // same stale progress return it on the next merge, and the
    // structured set a reader spends or quotes as unrestored is
    // empty either way.
    //
    // The retirements take the opposite rule from the ids, because
    // this outcome has just rejudged the lane under its own locks
    // (#3437 loser retirement). Identity merging alone cleared
    // the plan only where the real run retired exactly the same
    // bytes, so custody landing between the plan and the effect
    // left the receipt promising the one retirement the revive
    // proved it mustn't make, and a journal recreated under
    // another digest left the dry row beside the real one. A
    // returned revive outcome therefore answers for the lane
    // whole — success, refusal and the error production maps to
    // `unknown` alike, since all three carry the structured set
    // the revive judged — and the flag it sets drops every planned
    // row in this action and in every document a later merge
    // reads, whether or not the outcome retired anything. Real
    // rows stay on stronger grounds than damage does: a journal an
    // earlier attempt or this one really moved is a mutation that
    // happened whichever generation answers now, a replacement
    // included, and no later reading can rediscover it. The
    // retractions below never touch them. No other action revives
    // a lane, so no other action sets the flag or loses a plan it
    // never made.
    fold_retired_into_action(
        &mut record.actions[index],
        &outcome.retired_switch_journals,
        matches!(typed, TeamAction::Revive { .. }),
    );
    let mut retracted = std::mem::take(&mut outcome.orphan_custody_retracted);
    if outcome.orphan_custody_replaced {
        retracted.extend(
            record.actions[index]
                .orphan_custody_unrestored
                .iter()
                .cloned(),
        );
        retracted.extend(outcome.orphan_custody_unrestored.iter().cloned());
    }
    merge_custody_into_action(
        &mut record.actions[index],
        &outcome.orphan_custody_unrestored,
        &outcome.orphan_custody_damage,
        &retracted,
    );
    if let Some(escalation) = &outcome.escalation {
        record.escalation.last_attempt_at = Some(now);
        match escalation {
            EscalationOutcome::Delivered => {
                if escalate_was_delivered {
                    record.escalation.reminded_at = Some(now);
                }
                record.escalation.next_attempt_at = Some(now + 3600.0);
            }
            EscalationOutcome::Failed(detail) => {
                record.last_error = Some(detail.clone());
                if escalate_pre_delivered {
                    record.escalation.delivered_at = None;
                }
                record.escalation.next_attempt_at = Some(
                    now + crate::team_escalate::backoff_seconds(record.abstract_state.attempts)
                        as f64,
                );
            }
            EscalationOutcome::Unconfigured => {
                if escalate_pre_delivered {
                    record.escalation.delivered_at = None;
                }
                record.escalation.next_attempt_at = Some(
                    now + crate::team_escalate::backoff_seconds(record.abstract_state.attempts)
                        as f64,
                );
            }
        }
    }
    // Durable before the verify-after, not just in memory (#3437
    // review): the manifest below can run for a while, and a driver
    // that dies in it leaves recovery to requeue this revive beside
    // a live lane, where only the saved action still names what the
    // first revive finished. The kill evidence and the escalation
    // bookkeeping ride in the same save, and the request file takes
    // the outcome's set as best-effort progress right after it, so an
    // older writer rewriting `state.json` during that long
    // verify-after doesn't normally take the report with it either.
    // State goes first on purpose: a progress failure ahead of the
    // save threw away an outcome the driver had in hand, though the
    // unreadable-request case beside it was already tolerable for
    // exactly that reason.
    save_record(directory, record, now)?;
    record_action_custody_progress(directory, &record.actions[index]);
    // Only now does the carry go (#3437 review). The revive used to
    // consume it inside the effect, while a settle that landed after
    // the plan existed in its result alone and this save hadn't run
    // yet, so a death or a failed save in between lost that prompt
    // for good. The state save is the only gate — a failed one still
    // propagates through `?` before this call, while a progress
    // write that couldn't land doesn't keep the carry standing — and
    // a kill between the save and this call leaves the carry for a
    // later operation, which is the safe double report. The report's
    // own ids are the ones consumed, never the action's union: a
    // planned prompt somebody else consumed and a settle then
    // re-added shouldn't leave on this receipt's authority. The
    // report still gets trimmed to what the saved action names,
    // because the two can disagree on a rerun (#3437 review). A
    // first attempt saves an abandonment's retraction and dies in
    // the verify-after, prompt ids aren't generation-unique, and a
    // settle can then put a genuinely new prompt under that same id
    // before the rerun strict-reads it. The merge above rightly
    // keeps the id out of the action, so spending the report whole
    // would consume a prompt no saved document ever named. Trimming
    // here rather than trusting the outcome also covers a
    // replacement, whose retractions empty the set.
    if let Some(mut report) = outcome.custody_report {
        report
            .unrestored
            .retain(|id| record.actions[index].orphan_custody_unrestored.contains(id));
        if !report.unrestored.is_empty() {
            effects.consume_saved_custody(&report);
        }
    }
    if outcome.status != "done" {
        return finish_action(
            directory,
            record,
            index,
            &outcome.status,
            &outcome.detail,
            None,
            None,
            now,
        );
    }
    let after = match effects.manifest(record) {
        Ok(manifest) => manifest,
        Err(error) => {
            record.last_error = Some(error.to_string());
            return finish_action(
                directory,
                record,
                index,
                "unknown",
                "verify-after unavailable",
                None,
                None,
                now,
            );
        }
    };
    record.manifest = Some(after.manifest.clone());
    record.last_verify = after.verify.clone();
    record.held = report_held(&record.last_verify);
    let explicit = explicit_yes_of(&after.manifest, &after.verify);
    let (status, detail) = if matches!(typed, TeamAction::DeclareDone) && !explicit {
        ("failed", "explicit YES checks did not all pass".to_owned())
    } else {
        ("done", outcome.detail.clone())
    };
    finish_action(
        directory,
        record,
        index,
        status,
        &detail,
        Some(crate::team_verify::verify_ok(&after.verify)),
        Some(explicit),
        now,
    )
}

fn explicit_yes_of(manifest: &Value, verify: &Value) -> bool {
    manifest["coordinator"]
        .as_str()
        .filter(|coordinator| !coordinator.is_empty())
        .is_some_and(|coordinator| crate::team_verify::explicit_yes(verify, coordinator))
}

/// The wake request for the record's concrete deadline.
fn wake_request(
    record: &DriverRecord,
    options: &DriverOptions,
) -> Result<crate::restore::WakeRequest> {
    let deadline = record
        .deadline
        .ok_or_else(|| fail("cannot arm a wake without a deadline"))?;
    Ok(crate::restore::WakeRequest {
        team_key: record.team_key.clone(),
        registry: PathBuf::from(&record.registry),
        deadline_unix: deadline,
        argv: options.wake_argv.clone(),
    })
}

enum Resident {
    Wake,
    ActQueued,
    Terminated,
    /// A bounded run's deadline arrived; the record's own deadline
    /// and its pending `Exit` stand for the next kick.
    RunDeadline,
}

/// Wait out a concrete deadline in-process when no timer could be
/// armed, re-verifying on the poll so an early fix wakes the machine
/// at once. The polls are observations only: no model event is fed
/// until the wake, so the abstract trace stays exactly the table's.
fn resident_wait<E: DriverEffects>(
    directory: &Path,
    record: &mut DriverRecord,
    host: &dyn Host,
    effects: &mut E,
    options: &DriverOptions,
) -> Result<Resident> {
    loop {
        if host.terminated() {
            return Ok(Resident::Terminated);
        }
        let now = host.now();
        let Some(deadline) = record.deadline else {
            return Ok(Resident::Wake);
        };
        if now >= deadline {
            return Ok(Resident::Wake);
        }
        if run_deadline_reached(options.run_deadline.as_ref()) {
            return Ok(Resident::RunDeadline);
        }
        // Recovery too, or a marked request folded as `running`
        // here wouldn't wake the driver until the deadline. The
        // effects ride along, since a stale-epoch marked request
        // needs its custody planned before recovery closes it.
        if reconcile_and_recover(
            directory,
            record,
            effects,
            &|| host.now(),
            options.run_deadline.as_ref(),
        )? {
            return Ok(Resident::RunDeadline);
        }
        if record
            .actions
            .iter()
            .any(|action| action.status == "queued" && action.incident == record.incident)
        {
            // Not WakeFired: the deadline has not expired, and feeding
            // WakeFired would mark it expired and page a human early.
            return Ok(Resident::ActQueued);
        }
        // The sleep takes only what a bounded run has left, read
        // fresh because the fold above took time of its own. That
        // fold can carry the wait past the record's own deadline
        // too, and the wake is what's owed then, not a zero sleep
        // with a verify behind it. The two deadlines keep their own
        // clocks here: the record's is a wall time, the run's is
        // elapsed, and the sleep is the smallest of what each has
        // left and the poll.
        let now = host.now();
        if now >= deadline {
            return Ok(Resident::Wake);
        }
        if run_deadline_reached(options.run_deadline.as_ref()) {
            return Ok(Resident::RunDeadline);
        }
        let mut sleep = Duration::from_secs_f64((deadline - now).max(0.0)).min(RESIDENT_POLL);
        if let Some(remaining) = run_remaining(options.run_deadline.as_ref()) {
            sleep = sleep.min(remaining);
        }
        host.sleep(sleep);
        if host.terminated() {
            return Ok(Resident::Terminated);
        }
        if run_deadline_reached(options.run_deadline.as_ref()) {
            return Ok(Resident::RunDeadline);
        }
        if record.abstract_state.mode == Mode::Running {
            continue;
        }
        let outcome = effects.verify(record)?;
        record.held = report_held(&outcome.report);
        record.last_verify = outcome.report;
        save_record(directory, record, host.now())?;
        if crate::team_verify::verify_ok(&record.last_verify) {
            return Ok(Resident::Wake);
        }
        // In VERIFY an ack that is no longer merely pending (expired or
        // joined by other failures) also ends the wait early.
        if record.abstract_state.driver == State::Verify
            && !(failed_checks(&record.last_verify) == ["coordinator-ack"]
                && outcome.ack_deadline.is_some_and(|due| due > host.now()))
        {
            return Ok(Resident::Wake);
        }
    }
}

/// How an epoch transition closes one action, or `None` when it
/// survives. Both identities decide (#3437 review): live work stays
/// only when its incident is the new incident and its stored epoch
/// equals the new epoch exactly. Keying on the incident alone skipped
/// everything after a same-boot user-manager restart, since the
/// incident is boot-scoped on purpose, and recovery then requeued a
/// marked revive for the queue to refuse as stale — a claim that the
/// effect never fired, which nobody can prove. A queued entry here
/// stands behind no marker at all, since the fold and the bound
/// merge both promoted the ones that did, so refusing it is the
/// queue's own stale answer; running work is `unknown` either way.
/// Terminal entries aren't targets at all, wherever they belong,
/// because their receipts are already the answer.
fn epoch_closeout(
    action: &ActionRecord,
    new_incident: &str,
    new_epoch: &Value,
) -> Option<(&'static str, &'static str)> {
    if action.incident == new_incident && &action.epoch == new_epoch {
        return None;
    }
    live_closeout(action)
}

/// How live work closes once a caller has judged that it can't
/// survive: queued work behind no marker refuses, and running work
/// is `unknown` because nobody can prove its effect didn't fire.
fn live_closeout(action: &ActionRecord) -> Option<(&'static str, &'static str)> {
    match action.status.as_str() {
        "queued" => Some(("refused", "stale epoch")),
        "running" => Some(("unknown", "epoch changed while running")),
        _ => None,
    }
}

/// How an ordinary reconcile closes work under an incident that
/// isn't the record's, or `None` for the current incident, whose
/// stale and expired work recovery and the queue already own.
fn stranded_closeout(
    action: &ActionRecord,
    current_incident: &str,
) -> Option<(&'static str, &'static str)> {
    if action.incident == current_incident {
        return None;
    }
    live_closeout(action)
}

/// Run the machine for one registry until it may exit: healthy, a
/// delivered escalation, or a dormant deadline with its wake armed (or
/// waited out resident and then woken). A bounded run may instead
/// stop at its deadline with work still pending, state saved for
/// the next kick; see [`DriverOptions::run_deadline`] for the unit
/// that may still overrun. The lock is held throughout; a
/// concurrent invocation gets the current record back untouched.
pub fn run_with_effects<E: DriverEffects>(
    registry: &Path,
    host: &dyn Host,
    effects: &mut E,
    options: &DriverOptions,
) -> Result<(DriverRecord, RunAction)> {
    use crate::team_model::{Effect, Event, Mode, State};
    require_host_namespace(host)?;
    let directory = prepare_driver_dir(registry, options.state_dir.as_deref())?;
    let epoch = host.epoch()?;
    let Some(lock) = try_acquire_lock(&directory)? else {
        let record = load_record(&directory, registry)?
            .unwrap_or_else(|| DriverRecord::new(registry, &epoch, host.now()));
        return Ok((record, RunAction::AlreadyRunning));
    };
    let _lock = lock;
    let table = crate::team_model::transitions();
    let mut record = match load_record(&directory, registry)? {
        Some(record) => record,
        None => {
            let mut fresh = DriverRecord::new(registry, &epoch, host.now());
            save_record(&directory, &mut fresh, host.now())?;
            fresh
        }
    };
    // Fold every incident but a genuinely new one before judging
    // the epoch (#3437 review). Closeout walks `record.actions`
    // alone, so an `--enqueue-only` revive from before a reboot
    // otherwise gets no plan and no receipt, and work blocked under
    // an incident older than the recorded one needs the same fold
    // between passes. A same-boot restart records the new incident
    // already, which the predicate keeps. Pruned terminal files
    // outside the recorded incident don't resurrect. Reconcile
    // only, never recovery: a marked old action should close out as
    // an epoch that changed while it was running, not requeue into a
    // stale refusal. When the epoch hasn't moved this is simply the
    // first of two idempotent folds, and the sweep after it closes
    // whatever an older incident stranded.
    if run_deadline_reached(options.run_deadline.as_ref()) {
        return Ok((record, RunAction::Ran));
    }
    let recorded_incident = record.incident.clone();
    let new_incident = incident_id(registry, &epoch);
    let include = |incident: &str| {
        incident != new_incident.as_str() || incident == recorded_incident.as_str()
    };
    reconcile_action_requests_scoped(&directory, &mut record, &include, &|incident| {
        incident != recorded_incident.as_str()
    });
    let recorded = RestoreEpoch::from_report(&serde_json::json!({
        "boot_id": record.boot_id,
        "epoch": record.epoch,
    }));
    if recorded.as_ref() != Some(&epoch) {
        // Close out the old epoch's live actions under their receipts,
        // so an action bound to a dead epoch never runs in the new one.
        // A revive's carry comes from the plan and is saved before either receipt,
        // as on every other finish, damage included.
        //
        // The marker cases need no special rule in the fixpoint.
        // A beside a marker nobody can attribute closes `unknown`
        // whether or not its file could be read, B then folds
        // running and closes `unknown` too, and B already holding a
        // terminal receipt folds terminal while the fold clears the
        // marker, since nothing same-id is live by then.
        let new_epoch = epoch.as_json();
        if close_action_fixpoint(
            &directory,
            &mut record,
            effects,
            &|| host.now(),
            options.run_deadline.as_ref(),
            &|action| epoch_closeout(action, &new_incident, &new_epoch),
            &mut |record| {
                reconcile_action_requests_scoped(&directory, record, &include, &|incident| {
                    incident != recorded_incident.as_str()
                })
            },
        )? || run_deadline_reached(options.run_deadline.as_ref())
        {
            // The old epoch stands whole (#3437 review): pruning or
            // resetting it here would let the new epoch inherit live
            // work its closeout never finished, while the next kick
            // reruns the same fixpoint on whatever still stands.
            save_record(&directory, &mut record, host.now())?;
            return Ok((record, RunAction::Ran));
        }
        // Prune only what the ledger provably holds (#3437 review).
        // The progress and receipt writers leave a missing or
        // mismatched canonical file alone, as they should, so the old
        // incident-wide prune destroyed the state copy this closeout
        // had just saved and left no receipt anywhere — for a terminal
        // state-only entry's custody and kill evidence as readily as
        // for the live work above. Same-incident entries stay whatever
        // their epoch, since that incident and its files are still
        // current after a manager restart, and a live entry can't
        // answer the ledger check at all. The check takes the entry
        // itself, since merging a bound file that's readable again
        // is what the retained copy has to keep. Keeping the rest
        // costs state growth, which `DriverRecord::actions` names
        // plainly. A repeat can read a terminal bound receipt back
        // through `team act`, which is why the ledger check has to
        // prove the exact union before this copy goes.
        let live: Vec<(String, String, String)> = record
            .actions
            .iter()
            .filter(|action| is_live(&action.status))
            .map(|action| {
                (
                    action.incident.clone(),
                    action.request_id.clone(),
                    action.action_sha256.clone(),
                )
            })
            .collect();
        let mut kept = Vec::new();
        for mut action in record.actions.drain(..) {
            let other_live = live.iter().any(|(incident, request_id, hash)| {
                incident == &action.incident
                    && request_id == &action.request_id
                    && hash != &action.action_sha256
            });
            if action.incident == new_incident
                || !terminal_receipt_in_ledger(&directory, &mut action, other_live)
            {
                kept.push(action);
            }
        }
        record.actions = kept;
        // A new boot or user-manager restart: the model resets the
        // incident facts; the concrete receipts reset with them. The
        // incident id itself is boot-scoped and recomputed either way.
        record.epoch = epoch.as_json();
        record.boot_id = epoch.boot_id.clone();
        record.incident = incident_id(registry, &epoch);
        record.handoff = None;
        record.escalation = EscalationRecord::default();
        record.last_verify = Value::Null;
        record.held = false;
        record.deadline = None;
        record.wake = WakeRecord {
            outcome: "none".to_owned(),
            ..WakeRecord::default()
        };
        record.last_error = None;
        record.manifest = None;
        apply_event(&table, &mut record, Event::NewEpoch, host.now(), options)?;
        save_record(&directory, &mut record, host.now())?;
    }
    if reconcile_and_recover(
        &directory,
        &mut record,
        effects,
        &|| host.now(),
        options.run_deadline.as_ref(),
    )? {
        save_record(&directory, &mut record, host.now())?;
        return Ok((record, RunAction::Ran));
    }
    save_record(&directory, &mut record, host.now())?;
    let mut first_healthy_kick = true;
    for _ in 0..10_000 {
        let now = host.now();
        if record.deadline.is_some_and(|deadline| now >= deadline)
            && matches!(
                record.abstract_state.driver,
                State::Verify | State::Handoff | State::Escalate
            )
        {
            record.abstract_state.deadline_expired = true;
        }
        if reconcile_and_recover(
            &directory,
            &mut record,
            effects,
            &|| host.now(),
            options.run_deadline.as_ref(),
        )? || run_deadline_reached(options.run_deadline.as_ref())
        {
            // No effect or observation starts past a bounded run's
            // deadline (#3437 review). The pending effect stands in
            // saved state exactly as a crash would leave it, which
            // is what makes stopping here safe at all.
            save_record(&directory, &mut record, host.now())?;
            return Ok((record, RunAction::Ran));
        }
        let now = host.now();
        if let Some(effect) = record.pending_effects.first().copied() {
            match effect {
                Effect::LaunchRestore => {
                    let report = effects.restore(&record)?;
                    if let Some(error) = report["error"].as_str() {
                        record.last_error = Some(error.to_owned());
                    }
                    record.pending_effects.remove(0);
                    apply_event(&table, &mut record, Event::RestoreDone, now, options)?;
                }
                Effect::RunVerify => {
                    let outcome = effects.verify(&record)?;
                    record.held = report_held(&outcome.report);
                    record.last_verify = outcome.report;
                    record.abstract_state.env.lead_up = outcome.lead_up;
                    let state = record.abstract_state.driver;
                    let event = if crate::team_verify::verify_ok(&record.last_verify) {
                        record.abstract_state.env.fixed = true;
                        if state == State::Handoff {
                            Event::Progress
                        } else {
                            Event::VerifyPass
                        }
                    } else {
                        record.abstract_state.env.fixed = false;
                        let ack_only =
                            failed_checks(&record.last_verify) == ["coordinator-ack".to_owned()];
                        if state == State::Verify
                            && ack_only
                            && outcome.ack_deadline.is_some_and(|due| due > now)
                        {
                            record.deadline = outcome.ack_deadline;
                            Event::VerifyAckPending
                        } else if state == State::Verify {
                            if outcome.lead_up {
                                Event::VerifyFailLead
                            } else {
                                Event::VerifyFailNoLead
                            }
                        } else if state == State::Handoff && !outcome.lead_up {
                            Event::LeadGone
                        } else {
                            Event::DeadlineReached
                        }
                    };
                    record.pending_effects.remove(0);
                    apply_event(&table, &mut record, event, now, options)?;
                }
                Effect::QueueLeadChecklist => {
                    let Some(handoff) = record.handoff.clone() else {
                        record.pending_effects.remove(0);
                        save_record(&directory, &mut record, now)?;
                        continue;
                    };
                    if handoff.sent_at.is_none() {
                        let text = handoff_text(&record);
                        match effects.queue_handoff(&record, &text, &handoff.message_id) {
                            Ok(()) => {
                                if let Some(sent) = record.handoff.as_mut() {
                                    sent.sent_at = Some(now);
                                }
                                record.pending_effects.remove(0);
                            }
                            Err(error) => {
                                // The Exit effect has not run: this
                                // process is still the actor, so the loss
                                // of the lead is a running transition.
                                record.last_error = Some(error.to_string());
                                record.pending_effects.clear();
                                record.abstract_state.mode = Mode::Running;
                                record.abstract_state.env.lead_up = false;
                                apply_event(&table, &mut record, Event::LeadGone, now, options)?;
                            }
                        }
                    } else {
                        record.pending_effects.remove(0);
                    }
                }
                Effect::DeliverEscalation => {
                    let text = escalation_text(&record, false);
                    match effects.escalate(&record, &text, false)? {
                        EscalationOutcome::Delivered => {
                            if record.abstract_state.delivered {
                                record.escalation.reminded_at = Some(now);
                            } else {
                                record.escalation.delivered_at = Some(now);
                            }
                            record.escalation.last_attempt_at = Some(now);
                            let next = now + 3600.0;
                            record.escalation.next_attempt_at = Some(next);
                            record.deadline = Some(next);
                            record.abstract_state.env.route_ok = true;
                            record.pending_effects.remove(0);
                            apply_event(
                                &table,
                                &mut record,
                                Event::EscalateDelivered,
                                now,
                                options,
                            )?;
                        }
                        failed @ (EscalationOutcome::Failed(_)
                        | EscalationOutcome::Unconfigured) => {
                            let detail = match failed {
                                EscalationOutcome::Failed(detail) => detail,
                                _ => "no escalation routes are configured".to_owned(),
                            };
                            record.last_error = Some(detail);
                            record.escalation.last_attempt_at = Some(now);
                            let next = now
                                + crate::team_escalate::backoff_seconds(
                                    record.abstract_state.attempts,
                                ) as f64;
                            record.escalation.next_attempt_at = Some(next);
                            record.deadline = Some(next);
                            record.abstract_state.env.route_ok = false;
                            record.pending_effects.remove(0);
                            apply_event(&table, &mut record, Event::EscalateFailed, now, options)?;
                        }
                    }
                }
                Effect::ArmWake => {
                    if options.wake_argv.is_empty() {
                        record.wake = WakeRecord {
                            deadline: record.deadline,
                            outcome: "resident".to_owned(),
                            unit: None,
                        };
                    } else {
                        match host.arm_wake(&wake_request(&record, options)?) {
                            crate::restore::WakeOutcome::Armed { unit } => {
                                record.wake = WakeRecord {
                                    deadline: record.deadline,
                                    outcome: "armed".to_owned(),
                                    unit: Some(unit),
                                };
                            }
                            crate::restore::WakeOutcome::Failed { detail } => {
                                record.last_error = Some(format!("wake arming failed: {detail}"));
                                record.wake = WakeRecord {
                                    deadline: record.deadline,
                                    outcome: "resident".to_owned(),
                                    unit: None,
                                };
                            }
                            crate::restore::WakeOutcome::NoManager
                            | crate::restore::WakeOutcome::Unsupported => {
                                record.wake = WakeRecord {
                                    deadline: record.deadline,
                                    outcome: "resident".to_owned(),
                                    unit: None,
                                };
                            }
                        }
                    }
                    record.pending_effects.remove(0);
                }
                Effect::WriteAlarm => {
                    let incident = crate::team_escalate::Incident {
                        host: options.hostname.clone(),
                        team: record.registry.clone(),
                        incident: record.incident.clone(),
                        text: escalation_text(&record, false),
                    };
                    crate::team_escalate::write_alarm(
                        &directory,
                        &incident,
                        record
                            .last_error
                            .as_deref()
                            .unwrap_or("escalation undelivered"),
                        now,
                    )?;
                    record.pending_effects.remove(0);
                }
                Effect::ClearAlarm => {
                    crate::team_escalate::clear_alarm(&directory)?;
                    record.pending_effects.remove(0);
                }
                Effect::SendResolved => {
                    if record.escalation.delivered_at.is_some()
                        && record.escalation.resolved_at.is_none()
                    {
                        let text = escalation_text(&record, true);
                        match effects.escalate(&record, &text, true)? {
                            EscalationOutcome::Delivered => {
                                record.escalation.resolved_at = Some(now);
                            }
                            EscalationOutcome::Failed(detail) => {
                                record.last_error = Some(detail);
                            }
                            EscalationOutcome::Unconfigured => {
                                record.last_error =
                                    Some("no escalation routes are configured".to_owned());
                            }
                        }
                    }
                    record.pending_effects.remove(0);
                }
                Effect::RunQueuedAction => {
                    run_queued_action(&directory, &mut record, effects, now)?;
                    record.pending_effects.remove(0);
                }
                Effect::Exit => {
                    // Never exit past queued work: drain every queued
                    // current-incident action in this pass, one model
                    // self-loop at a time, before any exit is honoured.
                    if record.actions.iter().any(|action| {
                        action.status == "queued" && action.incident == record.incident
                    }) {
                        record.pending_effects.remove(0);
                        apply_event(&table, &mut record, Event::ActRequested, now, options)?;
                    } else if record.abstract_state.driver == State::Healthy
                        || record.wake.outcome == "armed"
                    {
                        record.pending_effects.remove(0);
                        save_record(&directory, &mut record, now)?;
                        return Ok((record, RunAction::Ran));
                    } else {
                        match resident_wait(&directory, &mut record, host, effects, options)? {
                            Resident::Terminated | Resident::RunDeadline => {
                                // `Exit` stays pending either way, so
                                // the next kick waits out the same
                                // concrete deadline again.
                                save_record(&directory, &mut record, host.now())?;
                                return Ok((record, RunAction::Ran));
                            }
                            Resident::ActQueued => {
                                record.pending_effects.remove(0);
                                apply_event(
                                    &table,
                                    &mut record,
                                    Event::ActRequested,
                                    host.now(),
                                    options,
                                )?;
                            }
                            Resident::Wake => {
                                record.pending_effects.remove(0);
                                apply_event(
                                    &table,
                                    &mut record,
                                    Event::WakeFired,
                                    host.now(),
                                    options,
                                )?;
                            }
                        }
                    }
                }
            }
            save_record(&directory, &mut record, host.now())?;
            continue;
        }
        // No pending effect: a queued action pre-empts the next
        // observation, exactly one per loop pass.
        if record
            .actions
            .iter()
            .any(|action| action.status == "queued" && action.incident == record.incident)
        {
            apply_event(&table, &mut record, Event::ActRequested, now, options)?;
            save_record(&directory, &mut record, host.now())?;
            continue;
        }
        // No pending effect: choose the next observation or transition.
        match (record.abstract_state.driver, record.abstract_state.mode) {
            (State::Healthy, Mode::Dormant) if first_healthy_kick => {
                first_healthy_kick = false;
                apply_event(&table, &mut record, Event::Kick, now, options)?;
            }
            (_, Mode::Dormant) => {
                if record.deadline.is_some_and(|due| now >= due)
                    && matches!(
                        record.abstract_state.driver,
                        State::Verify | State::Handoff | State::Escalate
                    )
                {
                    apply_event(&table, &mut record, Event::WakeFired, now, options)?;
                } else {
                    save_record(&directory, &mut record, now)?;
                    return Ok((record, RunAction::Ran));
                }
            }
            (State::Detect, Mode::Running) => {
                let outcome = effects.detect(&record)?;
                record.abstract_state.env.missing = outcome.missing;
                record.abstract_state.env.lead_up = outcome.lead_up;
                if outcome.missing && !outcome.detail.is_empty() {
                    record.last_error = Some(outcome.detail.clone());
                }
                apply_event(
                    &table,
                    &mut record,
                    if outcome.missing {
                        Event::DetectMissing
                    } else {
                        Event::DetectClean
                    },
                    now,
                    options,
                )?;
            }
            (State::Restore, Mode::Running) => {
                record.pending_effects = vec![Effect::LaunchRestore];
            }
            (State::Verify | State::Handoff | State::Escalate, Mode::Running) => {
                record.pending_effects = vec![Effect::RunVerify];
            }
            (State::Healthy, Mode::Running) => {
                record.abstract_state.mode = Mode::Dormant;
            }
        }
        save_record(&directory, &mut record, host.now())?;
    }
    record.last_error = Some("driver step bound exhausted".to_owned());
    save_record(&directory, &mut record, host.now())?;
    Err(fail("team driver step bound exhausted"))
}

/// Production effects over the real client, restore, verify, queue, and
/// escalation routes. Constructed by the CLI and by `run_driver`.
pub struct ProductionEffects<'a, A: crate::subagents::ManagedApi + ?Sized> {
    client: &'a A,
    registry: PathBuf,
    host: &'a dyn Host,
    config: crate::restore::RestoreConfig,
    startup_timeout: Duration,
    wrkslots: Option<PathBuf>,
    herdr_bin: PathBuf,
    verify_options: crate::team_verify::VerifyOptions,
    escalation: crate::team_escalate::EscalationConfig,
    hostname: String,
}

impl<'a, A: crate::subagents::ManagedApi + ?Sized> ProductionEffects<'a, A> {
    fn manager(&self) -> Result<crate::subagents::ManagedAgents<'a, A>> {
        crate::subagents::ManagedAgents::new(self.client, &self.registry)
            .map_err(|error| fail(error.to_string()))
    }

    fn coordinator_live(&self, statuses: &[(String, std::result::Result<Value, String>)]) -> bool {
        let Some(lead) = self.config.coordinator.as_deref() else {
            return false;
        };
        crate::team_verify::desired_live_rows(&[lead.to_owned()], statuses)
            .first()
            .is_some_and(|row| row["status"] == "pass")
    }
}

impl<A: crate::subagents::ManagedApi + ?Sized> DriverEffects for ProductionEffects<'_, A> {
    fn detect(&mut self, _record: &DriverRecord) -> Result<DetectOutcome> {
        let manager = self.manager()?;
        let desired = crate::team_verify::desired_set(&self.registry, &self.config)?;
        let statuses: Vec<(String, std::result::Result<Value, String>)> = desired
            .names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    manager.status(name).map_err(|error| error.to_string()),
                )
            })
            .collect();
        let rows = crate::team_verify::desired_live_rows(&desired.names, &statuses);
        let lead_up = self.coordinator_live(&statuses);
        let mut missing = !desired.undecidable.is_empty()
            || rows.iter().any(|row| row["status"] == "fail")
            || self.client.panes().is_err();
        let configured = self.config.configured_units();
        let mut details: Vec<String> = rows
            .iter()
            .filter(|row| row["status"] == "fail")
            .filter_map(|row| row["evidence"].as_str().map(str::to_owned))
            .collect();
        for unit in &configured {
            // Each unit reads its own pin and an error propagates
            // (#3437 review). Reading every pin at once and defaulting
            // the error let one dangling global pin, which detect
            // doesn't even use, erase a valid registry pin and mark a
            // held unit missing into a forced restore.
            if crate::team_verify::pin_for(&self.registry, unit)
                .map_err(fail)?
                .is_some()
            {
                continue;
            }
            let outcome = self.host.run(
                &[
                    crate::restore::systemctl_program(),
                    "--user".to_owned(),
                    "is-active".to_owned(),
                    unit.clone(),
                ],
                None,
                Duration::from_secs(30),
            );
            if crate::team_verify::unit_row(unit, &outcome, None)["status"] == "fail" {
                missing = true;
                details.push(format!("{unit} not active"));
            }
        }
        Ok(DetectOutcome {
            missing,
            lead_up,
            detail: details.join("; "),
        })
    }

    fn restore(&mut self, _record: &DriverRecord) -> Result<Value> {
        // A restore that ran in any class is an observation for VERIFY,
        // never a driver abort: synthesize the incomplete report an
        // early refusal would have written.
        Ok(crate::restore::restore(
            self.client,
            &self.registry,
            self.host,
            &self.config,
            &crate::restore::RestoreOptions {
                force: true,
                dry_run: false,
                startup_timeout: self.startup_timeout,
                wrkslots: self.wrkslots.clone(),
                herdr_bin: self.herdr_bin.clone(),
            },
        )
        .unwrap_or_else(|error| serde_json::json!({"complete": false, "error": error.to_string()})))
    }

    fn verify(&mut self, record: &DriverRecord) -> Result<VerifyOutcome> {
        let report = crate::team_verify::verify_team(
            self.client,
            &self.registry,
            self.host,
            &self.config,
            &self.verify_options,
        )
        .unwrap_or_else(|error| {
            serde_json::json!({
                "schema": crate::team_verify::VERIFY_SCHEMA,
                "ok": false,
                "checks": [{
                    "name": "desired-live", "status": "fail", "subject": null,
                    "evidence": format!("verify itself failed: {error}"),
                    "fix": "read the verify error and run agentctl team verify",
                }],
            })
        });
        // Ack deadline and lead liveness are read directly, never parsed
        // back out of evidence text.
        let mut ack_deadline = None;
        let mut lead_up = false;
        if let Ok(manager) = self.manager() {
            if let Some(lead) = self.config.coordinator.as_deref() {
                let status = manager.status(lead).map_err(|error| error.to_string());
                lead_up = self.coordinator_live(&[(lead.to_owned(), status)]);
                // #3039: the deadline is this record's epoch's notice,
                // or the ID that epoch's own report records for a
                // pre-upgrade one, timed from that report alone; an
                // earlier epoch's pending notice or finish time in the
                // same boot sets no deadline. A record whose epoch is
                // unreadable (its load refuses one) sets none either.
                // The incident ID stays deliberately boot-only.
                if let Some(epoch) = RestoreEpoch::from_report(&serde_json::json!({
                    "boot_id": record.boot_id,
                    "epoch": record.epoch,
                })) {
                    // Restore's own reader, whole filter included
                    // (#3437 review): the epoch match below guarded
                    // the deadline, but this copy let a foreign
                    // same-epoch report in a shared explicit
                    // directory, or one whose boot and epoch
                    // disagree, name the notice the driver waits on.
                    let boot_report = crate::restore::read_boot_report(
                        &self.registry,
                        &self.config,
                        &epoch.boot_id,
                    )
                    .map(|(_, report)| report);
                    let notice_id = epoch.notice_message_id(boot_report.as_ref());
                    let pending = matches!(
                        manager.message_state(lead, &notice_id),
                        Ok(Some(
                            crate::agent::QueueMessageState::Pending
                                | crate::agent::QueueMessageState::Inflight
                        ))
                    );
                    if pending {
                        ack_deadline = boot_report
                            .as_ref()
                            .filter(|found| epoch.matches_report(found))
                            .and_then(|found| found["finished_at"].as_f64())
                            .map(|when| when + self.verify_options.ack_timeout_seconds as f64);
                    }
                }
            }
        }
        Ok(VerifyOutcome {
            report,
            lead_up,
            ack_deadline,
        })
    }

    fn queue_handoff(&mut self, record: &DriverRecord, text: &str, message_id: &str) -> Result<()> {
        let lead = record
            .handoff
            .as_ref()
            .map(|handoff| handoff.lead.clone())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| fail("no lead is configured for the handoff"))?;
        let manager = self.manager()?;
        let stamped = crate::sender_header::stamp(
            text,
            &crate::sender_header::Sender::Other("agentctl-team-driver".to_owned()),
            "agentctl",
        );
        if manager.is_cloud(&lead).unwrap_or(false) || manager.is_headless(&lead).unwrap_or(false) {
            manager
                .send_identified(
                    &lead,
                    &stamped,
                    crate::agent::DrainOptions::of_kind(crate::agent::SendKind::Handoff),
                    Some(message_id),
                    None,
                )
                .map_err(|error| fail(error.to_string()))?;
        } else {
            manager
                .queue_identified_kind(
                    &lead,
                    &stamped,
                    None,
                    Some("team-handoff"),
                    Some(message_id),
                    crate::agent::SendKind::Handoff,
                )
                .map_err(|error| fail(error.to_string()))?;
        }
        Ok(())
    }

    fn escalate(
        &mut self,
        record: &DriverRecord,
        text: &str,
        _resolved: bool,
    ) -> Result<EscalationOutcome> {
        let incident = crate::team_escalate::Incident {
            host: self.hostname.clone(),
            team: record.registry.clone(),
            incident: record.incident.clone(),
            text: text.to_owned(),
        };
        Ok(
            match crate::team_escalate::deliver(self.host, &self.escalation, &incident) {
                crate::team_escalate::Delivery::Delivered { .. } => EscalationOutcome::Delivered,
                crate::team_escalate::Delivery::Failed { detail } => {
                    EscalationOutcome::Failed(detail)
                }
                crate::team_escalate::Delivery::Unconfigured => EscalationOutcome::Unconfigured,
            },
        )
    }

    fn manifest(&mut self, _record: &DriverRecord) -> Result<ManifestOutcome> {
        let options = crate::team_verify::VerifyOptions {
            dismiss_allowlisted: false,
            ..self.verify_options.clone()
        };
        let (manifest, verify) = crate::team_manifest::manifest_team_with_verify(
            self.client,
            &self.registry,
            self.host,
            &self.config,
            &options,
        )
        .map_err(|error| fail(error.to_string()))?;
        Ok(ManifestOutcome { manifest, verify })
    }

    fn planned_unrestored_custody(
        &mut self,
        _record: &DriverRecord,
        action: &TeamAction,
    ) -> crate::subagents::PlannedOrphanCustody {
        // The recorded-only revive's own plan, so the set starts
        // from the one this effect would finish rather than a bare
        // revive's, and the verdict is that plan's alone. A manager
        // that won't open couldn't judge the lane at all, which
        // blocks a dry run on the same terms as a plan that said so;
        // a real revive still runs and reports that failure itself.
        //
        // The lane's standing carry unions in beside the plan
        // (#3437 review), rather than standing by for an empty one.
        // A live or non-running lane plans as a skip, and skips name
        // nothing on purpose — restore reads the alive row as its
        // resume proof, and a lane nobody would revive isn't blocked
        // on custody — so a manifest failure or a validation refusal
        // beside that lane wrote a bare receipt though the carry
        // stood right there, and this receipt is the only report the
        // caller reads. The ordinary path wants the same set before
        // its effect, not just in the error the revive would return:
        // a driver killed inside that revive leaves the saved plan
        // as the rerun's half. A fallback for empty would still miss
        // a settle that landed between the plan and this reading, so
        // the two readings union like every other custody merge here.
        // Naming the standing set decides nothing, which is what
        // keeps the union honest: the plan's verdict still stands, so
        // a live lane's skip doesn't block a dry run for naming
        // what it found, and consumption takes only the revive
        // report's own ids, never this union, so nothing here can
        // take a carry a revive didn't finish. Damage merges from
        // both readings too (#3437 review), which is why this is the
        // checked standing reader: the plain one discarded every
        // copy, list and record it couldn't use, so a lane whose only
        // copy had gone bad reached the receipt silent. The same
        // sentence from both readings dedupes in the merge.
        match action {
            TeamAction::Revive { agent } => match self.manager() {
                Ok(manager) => {
                    let mut planned =
                        manager.planned_recorded_only_unrestored(agent, self.startup_timeout);
                    let (standing, damage) = manager.standing_unrestored_custody_checked(agent);
                    // A plan retracts nothing; only an abandonment in
                    // the real revive can invalidate a candidate.
                    let mut retracted = Vec::new();
                    merge_custody_lists(
                        &mut planned.unrestored,
                        &mut planned.damage,
                        &mut retracted,
                        &standing,
                        &damage,
                        &[],
                    );
                    planned
                }
                Err(_) => crate::subagents::PlannedOrphanCustody {
                    unrestored: Vec::new(),
                    damage: Vec::new(),
                    blocked: true,
                    retired: Vec::new(),
                },
            },
            _ => crate::subagents::PlannedOrphanCustody::default(),
        }
    }

    fn consume_saved_custody(&mut self, report: &crate::subagents::ReportedOrphanCustody) {
        // The outcome is durable by the time the core calls this, so
        // a manager that won't open here only leaves the carry for a
        // later operation to report again. Consumption itself is
        // exact and token-checked where it lives, which is what
        // makes calling it late safe.
        if let Ok(manager) = self.manager() {
            manager.consume_orphan_custody_reports(std::slice::from_ref(report));
        }
    }

    fn act(
        &mut self,
        record: &DriverRecord,
        action: &TeamAction,
        manifest: &Value,
        requester: &RequesterRecord,
    ) -> Result<ActionOutcome> {
        let refused = |detail: &str| ActionOutcome {
            status: "refused".to_owned(),
            detail: detail.to_owned(),
            escalation: None,
            kill: None,
            orphan_custody_unrestored: Vec::new(),
            orphan_custody_damage: Vec::new(),
            orphan_custody_retracted: Vec::new(),
            retired_switch_journals: Vec::new(),
            orphan_custody_replaced: false,
            custody_report: None,
        };
        match action {
            TeamAction::Facts => Ok(done_outcome("facts recorded")),
            TeamAction::DeclareDone => Ok(done_outcome("verify requested")),
            TeamAction::Revive { agent } => {
                let manager = self.manager()?;
                // Recorded-only: revive can never discover or bind a
                // candidate from the manifest at act time. Deferring,
                // too (#3437 review): the driver, not the revive,
                // knows when the result is durable, so the carry
                // stands until the core's outcome save lands and the
                // core hands the report back for consumption.
                let custody =
                    manager.revive_recorded_only_deferring_custody(agent, self.startup_timeout);
                match custody.result {
                    // The detail stays closed, and the set the revive
                    // named rides beside it (#3437): "revive
                    // completed" alone meant a finished pending
                    // journal's unrestored prompts reached nobody,
                    // where a team-restart or restore row names them.
                    // An error carries the same structured set, a
                    // prompt a settle added after the plan included,
                    // rather than naming it only in prose this closed
                    // detail would have to discard. Damage and
                    // retractions ride on both arms (#3437 review):
                    // the core saved the plan's union before this ran,
                    // so an abandonment's candidate can only come back
                    // out of state through the retracted list, and a
                    // copy neither reading could use has nowhere else
                    // to be named. A replacement rides both arms for
                    // the same reason: its empty set only means "name
                    // nothing" beside the judgement that produced it,
                    // and the planned prompts are already durable.
                    // Retirements ride both arms on the same terms: a
                    // journal moved ahead of a refusal, or ahead of a
                    // replacement, moved all the same.
                    // An error carries no
                    // report, though, since an error consumes nothing
                    // and the carry stands for a later operation. A
                    // manager that wouldn't open at all is the one
                    // failure above this, and nothing revived there,
                    // so the planned set the core saved is honest.
                    Ok(_) => Ok(ActionOutcome {
                        orphan_custody_unrestored: custody.unrestored,
                        orphan_custody_damage: custody.damage,
                        orphan_custody_retracted: custody.retracted,
                        retired_switch_journals: custody.retired,
                        orphan_custody_replaced: custody.judgement
                            == crate::subagents::CustodyJudgement::Replaced,
                        custody_report: custody.reported,
                        ..done_outcome("revive completed")
                    }),
                    Err(_) => Ok(ActionOutcome {
                        status: "unknown".to_owned(),
                        detail: "revive outcome unknown".to_owned(),
                        escalation: None,
                        kill: None,
                        orphan_custody_unrestored: custody.unrestored,
                        orphan_custody_damage: custody.damage,
                        orphan_custody_retracted: custody.retracted,
                        retired_switch_journals: custody.retired,
                        orphan_custody_replaced: custody.judgement
                            == crate::subagents::CustodyJudgement::Replaced,
                        custody_report: None,
                    }),
                }
            }
            TeamAction::StartUnit { unit } | TeamAction::ResetUnit { unit } => {
                let reset = matches!(action, TeamAction::ResetUnit { .. });
                let configured = self.config.configured_units();
                if !configured.iter().any(|found| found == unit) {
                    return Ok(refused("unit is not configured for this team"));
                }
                let pins = match crate::team_verify::read_pins(
                    &self.registry,
                    &configured,
                    self.verify_options.state_dir.as_deref(),
                ) {
                    Ok(pins) => pins,
                    Err(_) => return Ok(refused("turnover pin unreadable")),
                };
                if pins.reason_for(unit).is_some() {
                    return Ok(refused("unit held by turnover pin"));
                }
                if unit.starts_with("agentctl-bridge-") {
                    let coordinator = manifest["coordinator"].as_str().unwrap_or_default();
                    let live = !coordinator.is_empty()
                        && manifest["verify"]["checks"]
                            .as_array()
                            .is_some_and(|checks| {
                                checks.iter().any(|row| {
                                    row["name"] == "desired-live"
                                        && row["subject"] == coordinator
                                        && row["status"] == "pass"
                                })
                            });
                    if !live {
                        return Ok(refused("bridge target not live"));
                    }
                }
                if reset {
                    let outcome = self.host.run(
                        &[
                            crate::restore::systemctl_program(),
                            "--user".to_owned(),
                            "reset-failed".to_owned(),
                            unit.clone(),
                        ],
                        None,
                        Duration::from_secs(30),
                    );
                    if outcome.status != Some(0) {
                        return Ok(ActionOutcome {
                            status: "failed".to_owned(),
                            detail: "unit reset-failed failed".to_owned(),
                            escalation: None,
                            kill: None,
                            orphan_custody_unrestored: Vec::new(),
                            orphan_custody_damage: Vec::new(),
                            orphan_custody_retracted: Vec::new(),
                            retired_switch_journals: Vec::new(),
                            orphan_custody_replaced: false,
                            custody_report: None,
                        });
                    }
                }
                let outcome = self.host.run(
                    &[
                        crate::restore::systemctl_program(),
                        "--user".to_owned(),
                        "start".to_owned(),
                        unit.clone(),
                    ],
                    None,
                    Duration::from_secs(120),
                );
                if outcome.status == Some(0) {
                    Ok(done_outcome(if reset {
                        "unit reset and started"
                    } else {
                        "unit started"
                    }))
                } else {
                    Ok(ActionOutcome {
                        status: "failed".to_owned(),
                        detail: "unit start failed".to_owned(),
                        escalation: None,
                        kill: None,
                        orphan_custody_unrestored: Vec::new(),
                        orphan_custody_damage: Vec::new(),
                        orphan_custody_retracted: Vec::new(),
                        retired_switch_journals: Vec::new(),
                        orphan_custody_replaced: false,
                        custody_report: None,
                    })
                }
            }
            TeamAction::Drain { agent } => {
                const BOUNDS: &str = "bounds ready_timeout=30s deadline=60s lock_timeout=10s max_attempts=1 max_items=1 idle_only=true deliver_while_working=false";
                let manager = self.manager()?;
                let options = crate::agent::DrainOptions {
                    ready_timeout: Duration::from_secs(30),
                    deadline: Some(Duration::from_secs(60)),
                    lock_timeout: Some(Duration::from_secs(10)),
                    max_attempts: 1,
                    max_items: Some(1),
                    idle_only: true,
                    deliver_while_working: false,
                    // A drain alone, so nothing here stamps a kind;
                    // the items it types carry their own.
                    ..crate::agent::DrainOptions::of_kind(crate::agent::SendKind::Ordinary)
                };
                match manager.drain(agent, options) {
                    Ok(result) => Ok(match result.outcome {
                        crate::agent::QueueOutcome::Delivered => {
                            done_outcome(&format!("queue drained ({BOUNDS})"))
                        }
                        crate::agent::QueueOutcome::Pending => ActionOutcome {
                            status: "failed".to_owned(),
                            detail: format!("drain pending ({BOUNDS})"),
                            escalation: None,
                            kill: None,
                            orphan_custody_unrestored: Vec::new(),
                            orphan_custody_damage: Vec::new(),
                            orphan_custody_retracted: Vec::new(),
                            retired_switch_journals: Vec::new(),
                            orphan_custody_replaced: false,
                            custody_report: None,
                        },
                        crate::agent::QueueOutcome::PossiblySubmitted => ActionOutcome {
                            status: "unknown".to_owned(),
                            detail: format!("drain quarantined ({BOUNDS})"),
                            escalation: None,
                            kill: None,
                            orphan_custody_unrestored: Vec::new(),
                            orphan_custody_damage: Vec::new(),
                            orphan_custody_retracted: Vec::new(),
                            retired_switch_journals: Vec::new(),
                            orphan_custody_replaced: false,
                            custody_report: None,
                        },
                        crate::agent::QueueOutcome::Cancelled => ActionOutcome {
                            status: "failed".to_owned(),
                            detail: format!("drain set its input aside untyped ({BOUNDS})"),
                            escalation: None,
                            kill: None,
                            orphan_custody_unrestored: Vec::new(),
                            orphan_custody_damage: Vec::new(),
                            orphan_custody_retracted: Vec::new(),
                            retired_switch_journals: Vec::new(),
                            orphan_custody_replaced: false,
                            custody_report: None,
                        },
                        crate::agent::QueueOutcome::Unknown => ActionOutcome {
                            status: "unknown".to_owned(),
                            detail: format!(
                                "drain input vanished from every queue state ({BOUNDS})"
                            ),
                            escalation: None,
                            kill: None,
                            orphan_custody_unrestored: Vec::new(),
                            orphan_custody_damage: Vec::new(),
                            orphan_custody_retracted: Vec::new(),
                            retired_switch_journals: Vec::new(),
                            orphan_custody_replaced: false,
                            custody_report: None,
                        },
                    }),
                    Err(_) => Ok(ActionOutcome {
                        status: "unknown".to_owned(),
                        detail: format!("drain outcome unknown ({BOUNDS})"),
                        escalation: None,
                        kill: None,
                        orphan_custody_unrestored: Vec::new(),
                        orphan_custody_damage: Vec::new(),
                        orphan_custody_retracted: Vec::new(),
                        retired_switch_journals: Vec::new(),
                        orphan_custody_replaced: false,
                        custody_report: None,
                    }),
                }
            }
            TeamAction::KillPid {
                pid,
                expect_cmdline,
                expect_start,
                signal,
                ..
            } => {
                let Ok(expect_start) = expect_start.parse::<u64>() else {
                    return Ok(refused("invalid expect_start"));
                };
                let signal = signal.as_deref().unwrap_or("TERM");
                if !crate::kill_pid::SIGNALS
                    .iter()
                    .any(|(name, _)| *name == signal)
                {
                    return Ok(refused("invalid signal"));
                }
                let actor = if requester.proof == "proved" {
                    requester.label.clone()
                } else {
                    format!("{} (claimed)", requester.label)
                };
                match crate::kill_pid::run_kill_pid_as(
                    u64::from(*pid),
                    expect_cmdline,
                    expect_start,
                    signal,
                    &self.registry,
                    Some(actor.as_str()),
                ) {
                    Ok(report) => Ok(ActionOutcome {
                        status: "done".to_owned(),
                        detail: "process signalled".to_owned(),
                        escalation: None,
                        kill: Some(KillEvidence {
                            comm: report.comm,
                            cmdline_sha256: report.cmdline_sha256,
                            starttime: report.starttime,
                            cwd: report.cwd,
                            log_path: report.log_path.display().to_string(),
                        }),
                        orphan_custody_unrestored: Vec::new(),
                        orphan_custody_damage: Vec::new(),
                        orphan_custody_retracted: Vec::new(),
                        retired_switch_journals: Vec::new(),
                        orphan_custody_replaced: false,
                        custody_report: None,
                    }),
                    Err(refusal) if refusal.reason == "log-failed" => Ok(ActionOutcome {
                        status: "unknown".to_owned(),
                        detail: "kill outcome unknown (log-failed)".to_owned(),
                        escalation: None,
                        kill: None,
                        orphan_custody_unrestored: Vec::new(),
                        orphan_custody_damage: Vec::new(),
                        orphan_custody_retracted: Vec::new(),
                        retired_switch_journals: Vec::new(),
                        orphan_custody_replaced: false,
                        custody_report: None,
                    }),
                    Err(refusal) => Ok(ActionOutcome {
                        status: "refused".to_owned(),
                        detail: format!("kill refused ({})", refusal.reason),
                        escalation: None,
                        kill: None,
                        orphan_custody_unrestored: Vec::new(),
                        orphan_custody_damage: Vec::new(),
                        orphan_custody_retracted: Vec::new(),
                        retired_switch_journals: Vec::new(),
                        orphan_custody_replaced: false,
                        custody_report: None,
                    }),
                }
            }
            TeamAction::Escalate { text } => {
                // New text is always delivered; an earlier delivery this
                // incident never makes this text count as sent.
                let outcome = self.escalate(record, text, false)?;
                let (status, detail) = match &outcome {
                    EscalationOutcome::Delivered => ("done", "escalation delivered"),
                    EscalationOutcome::Failed(_) => ("failed", "escalation failed"),
                    EscalationOutcome::Unconfigured => ("failed", "escalation unconfigured"),
                };
                Ok(ActionOutcome {
                    status: status.to_owned(),
                    detail: detail.to_owned(),
                    escalation: Some(outcome),
                    kill: None,
                    orphan_custody_unrestored: Vec::new(),
                    orphan_custody_damage: Vec::new(),
                    orphan_custody_retracted: Vec::new(),
                    retired_switch_journals: Vec::new(),
                    orphan_custody_replaced: false,
                    custody_report: None,
                })
            }
        }
    }
}

/// Inputs the CLI gathers once (designation-resolved config, resolved
/// binaries) for one production driver or kick run.
pub struct ProductionInputs {
    /// Config after following the registry's coordinator designation.
    pub config: crate::restore::RestoreConfig,
    /// Startup deadline handed to restore.
    pub startup_timeout: Duration,
    /// Slot manager for restore, when the project configures one.
    pub wrkslots: Option<PathBuf>,
    /// Absolute Herdr binary for restore and wake argv.
    pub herdr_bin: PathBuf,
    /// Escalation routes already loaded (missing file is empty).
    pub escalation: crate::team_escalate::EscalationConfig,
}

fn production_effects<'a, A: crate::subagents::ManagedApi + ?Sized>(
    client: &'a A,
    registry: &Path,
    host: &'a dyn Host,
    inputs: &'a ProductionInputs,
    options: &DriverOptions,
) -> ProductionEffects<'a, A> {
    ProductionEffects {
        client,
        registry: registry.to_path_buf(),
        host,
        config: inputs.config.clone(),
        startup_timeout: inputs.startup_timeout,
        wrkslots: inputs.wrkslots.clone(),
        herdr_bin: inputs.herdr_bin.clone(),
        verify_options: crate::team_verify::VerifyOptions {
            state_dir: options.state_dir.clone(),
            ack_timeout_seconds: options.ack_timeout.as_secs(),
            dismiss_allowlisted: true,
            tab_socket: crate::tab_order::socket_for(&inputs.herdr_bin),
        },
        escalation: inputs.escalation.clone(),
        hostname: options.hostname.clone(),
    }
}

/// Run the production driver for one registry to its next exit point.
pub fn run_driver<A: crate::subagents::ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    inputs: &ProductionInputs,
    options: &DriverOptions,
) -> Result<(DriverRecord, RunAction)> {
    let mut effects = production_effects(client, registry, host, inputs, options);
    run_with_effects(registry, host, &mut effects, options)
}

/// The driver record as printed, by kick, kick-all and restore-driver
/// alike (#2290 agentctl-remaining-cmdline-in-output). A kill-pid
/// action's `expect_cmdline` is the caller's bounded match text and
/// stays in state and in its request file, because a queued request
/// needs it later; no printed record carries it, queued or finished,
/// so a later caller never reads another request's target command
/// text. The old `matched_cmdline` evidence goes the same way if a
/// free-form field ever holds one. Everything else prints as stored.
#[must_use]
pub fn printed_record(record: &DriverRecord) -> Value {
    fn scrub(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.remove("expect_cmdline");
                fields.remove("matched_cmdline");
                fields.values_mut().for_each(scrub);
            }
            Value::Array(rows) => rows.iter_mut().for_each(scrub),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(record).unwrap_or(Value::Null);
    scrub(&mut value);
    value
}

/// The kick report for one registry, as printed.
fn kick_report(action: &str, record: &DriverRecord, directory: &Path) -> Value {
    serde_json::json!({
        "schema": KICK_SCHEMA,
        "action": action,
        "registry": record.registry,
        "state": printed_record(record),
        "alarm": crate::restore::read_report(&directory.join("alarm.json")).unwrap_or(Value::Null),
        "exit_code": exit_code(record),
    })
}

/// Kick one registry: through its driver unit when a user manager
/// answers and starts it, in the foreground otherwise. Returns the
/// report to print and the process exit.
pub fn kick<A: crate::subagents::ManagedApi + ?Sized>(
    client: &A,
    registry: &Path,
    host: &dyn Host,
    inputs: &ProductionInputs,
    options: &DriverOptions,
) -> Result<(Value, i32)> {
    require_host_namespace(host)?;
    let directory = prepare_driver_dir(registry, options.state_dir.as_deref())?;
    // A bounded kick's probes get only the time that remains
    // (#3437 review), and a deadline that arrives during one starts
    // neither the unit nor the foreground driver. The unit path
    // needs no other bound, since the driver it starts outlives the
    // caller and runs to its own exit point.
    let bounded = |usual: Duration| {
        run_remaining(options.run_deadline.as_ref()).map_or(usual, |remaining| usual.min(remaining))
    };
    let deadline_report = |directory: &Path| -> Result<(Value, i32)> {
        let epoch = host.epoch()?;
        let record = load_record(directory, registry)?
            .unwrap_or_else(|| DriverRecord::new(registry, &epoch, host.now()));
        let code = 75;
        let mut report = kick_report("deadline", &record, directory);
        report["exit_code"] = serde_json::json!(code);
        Ok((report, code))
    };
    if run_deadline_reached(options.run_deadline.as_ref()) {
        return deadline_report(&directory);
    }
    let probe = host.run(
        &[
            crate::restore::systemctl_program(),
            "--user".to_owned(),
            "show-environment".to_owned(),
        ],
        None,
        bounded(Duration::from_secs(15)),
    );
    if run_deadline_reached(options.run_deadline.as_ref()) {
        return deadline_report(&directory);
    }
    if probe.status == Some(0) {
        let unit = format!("agentctl-team@{}.service", team_key(registry));
        let started = host.run(
            &[
                crate::restore::systemctl_program(),
                "--user".to_owned(),
                "start".to_owned(),
                unit,
            ],
            None,
            bounded(Duration::from_secs(30)),
        );
        if started.status == Some(0) {
            let epoch = host.epoch()?;
            let record = load_record(&directory, registry)?
                .unwrap_or_else(|| DriverRecord::new(registry, &epoch, host.now()));
            let current = RestoreEpoch::from_report(&serde_json::json!({
                "boot_id": record.boot_id,
                "epoch": record.epoch,
            }))
            .is_some_and(|recorded| recorded == epoch);
            let code = if current { exit_code(&record) } else { 75 };
            let mut report = kick_report("started-unit", &record, &directory);
            report["exit_code"] = serde_json::json!(code);
            return Ok((report, code));
        }
    }
    if run_deadline_reached(options.run_deadline.as_ref()) {
        return deadline_report(&directory);
    }
    let (record, action) = run_driver(client, registry, host, inputs, options)?;
    let action = match action {
        RunAction::Ran => "ran",
        RunAction::AlreadyRunning => "already-running",
    };
    let code = exit_code(&record);
    Ok((kick_report(action, &record, &directory), code))
}

/// How long one driver invocation may keep starting new work,
/// counted in elapsed time rather than read off the wall clock
/// (#3437 review). A waiting caller measures its wait
/// monotonically, and turning what remained into a wall-clock
/// deadline handed that bound to a clock somebody else can move:
/// a backward jump during one action gave the foreground driver
/// the jumped time over again, past the wait the caller named. The
/// budget and the elapsed reading therefore cross together, and
/// the host's wall time keeps the jobs that are really its own —
/// record deadlines, timestamps, expiry and backoff.
///
/// Production reads an [`std::time::Instant`]; a test hands over
/// its fake elapsed cell instead, beside the fake wall clock it
/// can move on its own. Options travel by reference through one
/// invocation on one thread, so an [`Rc`] is enough, and cloning
/// them shares the same deadline rather than starting it again.
#[derive(Clone)]
pub struct RunDeadline {
    budget: Duration,
    elapsed: Rc<dyn Fn() -> Duration>,
}

impl RunDeadline {
    /// A deadline `budget` of elapsed time from now, on the
    /// monotonic clock a wall-clock jump can't move.
    #[must_use]
    pub fn after(budget: Duration) -> Self {
        let started = std::time::Instant::now();
        Self::from_elapsed(budget, Rc::new(move || started.elapsed()))
    }

    fn from_elapsed(budget: Duration, elapsed: Rc<dyn Fn() -> Duration>) -> Self {
        Self { budget, elapsed }
    }

    fn reached(&self) -> bool {
        (self.elapsed)() >= self.budget
    }

    fn remaining(&self) -> Duration {
        self.budget.saturating_sub((self.elapsed)())
    }
}

impl std::fmt::Debug for RunDeadline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunDeadline")
            .field("budget", &self.budget)
            .field("elapsed", &(self.elapsed)())
            .finish()
    }
}

/// How one driver invocation is configured. Timeouts are concrete
/// deadlines around the abstract machine, never test budgets.
#[derive(Clone, Debug)]
pub struct DriverOptions {
    /// Agentctl state root holding `team-drivers/`; `None` derives the
    /// XDG state home the watch state also uses.
    pub state_dir: Option<PathBuf>,
    /// Seconds HANDOFF gets before ESCALATE.
    pub handoff_timeout: Duration,
    /// Seconds a sole coordinator acknowledgement may stay pending in
    /// VERIFY before it counts as failed.
    pub ack_timeout: Duration,
    /// The team lead's agent name, when the registry names one.
    pub lead: Option<String>,
    /// This host's name for escalation substitution and state readers.
    pub hostname: String,
    /// Argv a wake runs to re-enter this driver (absolute executable
    /// first); the CLI builds its own `team kick` invocation.
    pub wake_argv: Vec<String>,
    /// Elapsed time after which this invocation starts nothing new
    /// (#3437 review), for a waiting `team act` caller's re-kick.
    /// The driver checks it before every closeout or recovery
    /// action, every model effect and observation, and every
    /// resident sleep or verify, and a kick's manager probes get
    /// only the time that remains. One unit already in flight can
    /// still overrun it — a restore, a queued revive with its
    /// manifest and verify-after, one ledger fold — because none of
    /// those can be abandoned halfway and still name what they did.
    /// State stands saved at every such boundary, so the next kick
    /// resumes exactly where this one stopped. `None` is every
    /// ordinary driver run, which runs to its own exit point.
    pub run_deadline: Option<RunDeadline>,
}

/// Whether a bounded run may start nothing new. The deadline
/// carries its own elapsed reading, so no caller can judge it
/// against the host's wall clock by mistake.
fn run_deadline_reached(stop_at: Option<&RunDeadline>) -> bool {
    stop_at.is_some_and(RunDeadline::reached)
}

/// The time a bounded run has left, for a probe or a sleep that
/// would otherwise take its whole usual budget past the deadline.
fn run_remaining(stop_at: Option<&RunDeadline>) -> Option<Duration> {
    stop_at.map(RunDeadline::remaining)
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            state_dir: None,
            handoff_timeout: Duration::from_secs(DEFAULT_HANDOFF_TIMEOUT_SECONDS),
            ack_timeout: Duration::from_secs(DEFAULT_HANDOFF_TIMEOUT_SECONDS),
            lead: None,
            hostname: "unknown".to_owned(),
            wake_argv: Vec::new(),
            run_deadline: None,
        }
    }
}

/// What DETECT observed: enough to choose its model event.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectOutcome {
    /// A desired agent or configured unit is missing or not live.
    pub missing: bool,
    /// The configured lead is live enough to hand a checklist to.
    pub lead_up: bool,
    /// One line of evidence for the state record on refusal paths.
    pub detail: String,
}

/// What one verify run found, beyond its printed report.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifyOutcome {
    /// The whole `agentctl-team-verify/v1` report.
    pub report: Value,
    /// The configured lead is live enough to hand a checklist to.
    pub lead_up: bool,
    /// When the only failure is an unexpired coordinator ack, the Unix
    /// time it expires; `None` for every other outcome.
    pub ack_deadline: Option<f64>,
}

/// How one escalation attempt ended, before the model records it.
#[derive(Clone, Debug, PartialEq)]
pub enum EscalationOutcome {
    /// Some route delivered.
    Delivered,
    /// Every route failed; says how, for the alarm and state.
    Failed(String),
    /// No route is configured: an attempt that cannot deliver.
    Unconfigured,
}

/// The driver's concrete effects, seamed so fixture runs script every
/// outcome and never touch a live registry, unit, or binary. Each call
/// is one pending model effect (or the DETECT observation), already
/// persisted by the core before it runs, so the core may repeat it
/// after a crash: every implementation must stay idempotent.
pub trait DriverEffects {
    /// Observe desired agents and configured units for DETECT.
    fn detect(&mut self, record: &DriverRecord) -> Result<DetectOutcome>;
    /// Run one restore for the record's registry. An `Err` is a crash
    /// or refusal before a report exists; a restore that ran and wrote
    /// any report class returns `Ok(report)`.
    fn restore(&mut self, record: &DriverRecord) -> Result<Value>;
    /// Run the whole-team checks once.
    fn verify(&mut self, record: &DriverRecord) -> Result<VerifyOutcome>;
    /// Queue `text` for the lead under the deterministic `message_id`.
    fn queue_handoff(&mut self, record: &DriverRecord, text: &str, message_id: &str) -> Result<()>;
    /// Try to deliver `text` (or the resolved notice) to a human.
    fn escalate(
        &mut self,
        record: &DriverRecord,
        text: &str,
        resolved: bool,
    ) -> Result<EscalationOutcome>;
    /// Build the current recovery manifest (facts validation and the
    /// verify-after snapshot for one queued action).
    fn manifest(&mut self, record: &DriverRecord) -> Result<ManifestOutcome>;
    /// The unrestored custody a revive action's plan held, with the
    /// lane's standing carry beside it, and whether its dry-run plan
    /// was blocked (#3437 review). The core saves the set in the
    /// action before the effect runs, with the request file's
    /// progress best-effort after it, since a driver crash during
    /// the effect can't be trusted to carry it into the receipt; the
    /// finishes that run before any effect name it too, which is
    /// what the standing half is for, since a live or non-running
    /// lane's plan skips and names nothing. Only a dry run consults
    /// the verdict, and the verdict is the plan's alone: a plan that
    /// couldn't judge the lane counts as blocked, while a live
    /// lane's skip is a validated no-op and doesn't, however much
    /// standing custody it names. Damage from the plan and from the
    /// checked standing reading rides beside the ids, deduped, so a
    /// lane neither reading could fully use doesn't save silent.
    /// Every other action answers empty and not blocked.
    fn planned_unrestored_custody(
        &mut self,
        _record: &DriverRecord,
        _action: &TeamAction,
    ) -> crate::subagents::PlannedOrphanCustody {
        crate::subagents::PlannedOrphanCustody::default()
    }
    /// Consume the custody a successful revive reported, after the
    /// core has made the outcome durable in state and has recorded
    /// the request file's progress as far as it could (#3437
    /// review). The report names the revive's own ids,
    /// not the driver's union, and an implementation that can't
    /// consume leaves the carry standing for a later operation.
    fn consume_saved_custody(&mut self, _report: &crate::subagents::ReportedOrphanCustody) {}
    /// Execute one validated queued action. The core has persisted it
    /// running; retry after a crash is governed by the action's status.
    fn act(
        &mut self,
        record: &DriverRecord,
        action: &TeamAction,
        manifest: &Value,
        requester: &RequesterRecord,
    ) -> Result<ActionOutcome>;
}

/// The failed-check names in a verify report, in report order.
fn failed_checks(report: &Value) -> Vec<String> {
    report["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["status"] == "fail")
        .filter_map(|row| row["name"].as_str().map(str::to_owned))
        .collect()
}

/// Whether any row of a verify report is a deliberate hold.
fn report_held(report: &Value) -> bool {
    report["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["status"] == "held")
}

/// The deterministic handoff message ID for one checklist version: the
/// incident, an epoch discriminator (so one boot with two managers
/// never collides in the queue), and a hash of the quoted rows.
fn handoff_message_id(record: &DriverRecord) -> String {
    let mut hasher = Sha256::new();
    if let Some(rows) = record.last_verify["checks"].as_array() {
        for row in rows.iter().filter(|row| row["status"] == "fail") {
            hasher.update(row.to_string().as_bytes());
            hasher.update([0]);
        }
    }
    let manager = record.epoch["user_manager"]
        .as_str()
        .unwrap_or("managerless");
    let manager_hash = format!("{:x}", Sha256::digest(manager.as_bytes()));
    format!(
        "team-handoff-{}-{}-{}",
        record.incident,
        &manager_hash[..8],
        &format!("{:x}", hasher.finalize())[..8]
    )
}

/// Checklist text for the lead: the failed rows, quoted with their fix.
fn handoff_text(record: &DriverRecord) -> String {
    let mut lines = vec![format!(
        "Team restore needs you: verification failed for incident {} at state {}.",
        record.incident, record.state
    )];
    if let Some(rows) = record.last_verify["checks"].as_array() {
        for row in rows.iter().filter(|row| row["status"] == "fail") {
            lines.push(format!(
                "- {} ({}): {} Fix: {}",
                row["name"].as_str().unwrap_or("check"),
                row["subject"].as_str().unwrap_or("team"),
                row["evidence"].as_str().unwrap_or_default(),
                row["fix"].as_str().unwrap_or("see the verify report")
            ));
        }
    }
    lines.push(
        "The deterministic driver keeps re-verifying and escalates when this \
         handoff deadline passes; `agentctl team verify` shows the same rows live."
            .to_owned(),
    );
    lines.join("\n")
}

/// Escalation and alarm text for `resolved` or the current failure.
fn escalation_text(record: &DriverRecord, resolved: bool) -> String {
    if resolved {
        return format!(
            "Team restore incident {} at {} resolved: the team verifies healthy.",
            record.incident, record.registry
        );
    }
    let mut lines = vec![format!(
        "Team restore incident {} at {} is unrecovered at state {}.",
        record.incident, record.registry, record.state
    )];
    if let Some(rows) = record.last_verify["checks"].as_array() {
        for row in rows.iter().filter(|row| row["status"] == "fail") {
            lines.push(format!(
                "- {} ({}): {}",
                row["name"].as_str().unwrap_or("check"),
                row["subject"].as_str().unwrap_or("team"),
                row["evidence"].as_str().unwrap_or_default()
            ));
        }
    }
    if let Some(error) = record.last_error.as_deref() {
        lines.push(format!("Latest driver error: {error}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn temp_root(tag: &str) -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let directory = std::env::temp_dir().join(format!(
            "team-driver-{}-{tag}-{sequence}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(directory.join("registry")).unwrap();
        directory
    }

    fn epoch(boot: &str, manager: Option<&str>) -> RestoreEpoch {
        RestoreEpoch {
            boot_id: boot.to_owned(),
            user_manager: manager.map(str::to_owned),
        }
    }

    #[test]
    fn state_contract_round_trips_and_lock_is_single() {
        let root = temp_root("contract");
        let registry = root.join("registry");
        let state_root = root.join("state");
        let directory = prepare_driver_dir(&registry, Some(&state_root)).unwrap();
        let mut record =
            DriverRecord::new(&registry, &epoch("boot-a", Some("invocation:m1")), 100.0);
        save_record(&directory, &mut record, 101.0).unwrap();
        let text = fs::read_to_string(directory.join("state.json")).unwrap();
        let document: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(document["schema"], "agentctl-team-driver/v1");
        assert_eq!(document["state"], "HEALTHY");
        assert_eq!(document["mode"], "dormant");
        assert_eq!(document["held"], false);
        assert_eq!(document["incident"].as_str().unwrap().len(), 12);
        assert_eq!(document["abstract"]["driver"], "healthy");
        assert_eq!(document["pending_effects"], json!([]));
        // Empty landing-2 fields are omitted, so an untouched record is
        // byte-identical for older readers; absent fields load as empty.
        assert!(document.get("manifest").is_none());
        assert!(document.get("actions").is_none());
        assert_eq!(load_record(&directory, &registry).unwrap(), Some(record));
        // Manager identity is recorded beside the incident, never keyed
        // into it: both sides of a namespace boundary derive one id.
        assert_eq!(
            incident_id(&registry, &epoch("boot-a", Some("invocation:m1"))),
            incident_id(&registry, &epoch("boot-a", Some("invocation:m2")))
        );
        assert_eq!(
            incident_id(&registry, &epoch("boot-a", None)),
            incident_id(&registry, &epoch("boot-a", None))
        );
        let first = try_acquire_lock(&directory).unwrap().expect("first lock");
        assert!(try_acquire_lock(&directory).unwrap().is_none());
        drop(first);
        assert!(try_acquire_lock(&directory).unwrap().is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn action_ledger_dedupes_conflicts_stale_and_recovers_running() {
        let root = temp_root("actions");
        let registry = root.join("registry");
        let state_root = root.join("state");
        let directory = prepare_driver_dir(&registry, Some(&state_root)).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let requester = RequesterRecord {
            kind: "agent".to_owned(),
            label: "test".to_owned(),
            proof: "claimed".to_owned(),
        };
        let facts = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "facts-1",
            &TeamAction::Facts,
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        let path = enqueue_action(&directory, &facts).unwrap();
        assert_eq!(enqueue_action(&directory, &facts).unwrap(), path);
        let conflict = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "facts-1",
            &TeamAction::DeclareDone,
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        assert!(enqueue_action(&directory, &conflict).is_err());

        let host = FakeHost::new(100.0);
        let mut fake = Fake::default();
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.actions.len(), 1);
        assert_eq!(record.actions[0].status, "done");
        assert_eq!(record.actions[0].exit_code, Some(0));
        assert_eq!(fake.acted, [TeamAction::Facts]);
        assert_eq!(
            read_action_request(&path).unwrap().receipt.unwrap().status,
            "done"
        );
        // An identical repeat of the terminal request finds the same
        // file, and the snapshot the CLI takes right after enqueue
        // already holds the recorded receipt and its exit (#3437
        // review), so `--enqueue-only` can't call it queued and a
        // waiting caller doesn't have to kick a driver for it.
        assert_eq!(enqueue_action(&directory, &facts).unwrap(), path);
        for found in [
            action_snapshot(
                &directory,
                Some(&record),
                &record.incident,
                "facts-1",
                &facts.action_sha256,
            )
            .unwrap(),
            action_snapshot(
                &directory,
                None,
                &record.incident,
                "facts-1",
                &facts.action_sha256,
            )
            .unwrap(),
        ] {
            assert_eq!(found.status, "done", "{found:?}");
            assert_eq!(found.exit_code, Some(0), "{found:?}");
        }
        // A second run replays nothing for the same request id.
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(fake.acted.len(), 1);

        // Recovery verbs refuse outside an incident state (this team is
        // Healthy), while an escalate delivers without setting a deadline.
        for (id, action) in [
            (
                "revive-healthy",
                TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
            ),
            (
                "escalate-healthy",
                TeamAction::Escalate {
                    text: "owner note".to_owned(),
                },
            ),
        ] {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                id,
                &action,
                false,
                requester.clone(),
                100.0,
            )
            .unwrap();
            enqueue_action(&directory, &request).unwrap();
        }
        // One pass drains every queued action before any exit is honoured.
        let record = run(&root, &host, &mut fake).unwrap();
        let by_id = |id: &str| {
            record
                .actions
                .iter()
                .find(|action| action.request_id == id)
                .unwrap()
        };
        assert_eq!(by_id("revive-healthy").status, "refused");
        assert_eq!(by_id("escalate-healthy").status, "done");
        assert_eq!(record.deadline, None);
        assert!(record.escalation.delivered_at.is_some());
        assert_eq!(fake.acted.len(), 2, "only the escalate ran");

        // Declare-done judges the raw verify: the bounded projection says
        // only "no bridge evidence", the raw report names the bridgeless
        // skip, and only the raw row can pass explicit YES.
        let mut bounded = Fake::fake_manifest(&record, true);
        bounded["verify"]["checks"][1] = json!({
            "name": "units-bridges",
            "status": "skipped",
            "subject": null,
            "evidence": "no bridge evidence",
        });
        let mut raw = bounded["verify"].clone();
        raw["checks"][1]["evidence"] = json!("no bridge state directories under the registry");
        fake.manifests.push_back(bounded.clone());
        fake.manifests.push_back(bounded);
        fake.manifest_verifies.push_back(raw.clone());
        fake.manifest_verifies.push_back(raw);
        let declare = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "declare-1",
            &TeamAction::DeclareDone,
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        enqueue_action(&directory, &declare).unwrap();
        let record = run(&root, &host, &mut fake).unwrap();
        let declared = record
            .actions
            .iter()
            .find(|action| action.request_id == "declare-1")
            .unwrap();
        assert_eq!(declared.status, "done", "{declared:?}");
        assert_eq!(declared.explicit_yes, Some(true));

        // A request bound to another manager epoch never executes.
        let stale = new_action_request(
            &record.incident,
            epoch("boot-a", Some("invocation:m2")).as_json(),
            "facts-2",
            &TeamAction::Facts,
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        enqueue_action(&directory, &stale).unwrap();
        let record = run(&root, &host, &mut fake).unwrap();
        let stale_row = record
            .actions
            .iter()
            .find(|action| action.request_id == "facts-2")
            .unwrap();
        assert_eq!(stale_row.status, "refused");
        assert_eq!(fake.acted.len(), 3, "facts, escalate, and declare-done ran");

        // A driver that died mid-action requeues a re-runnable verb and
        // closes a non-idempotent one unknown without firing it again.
        for (id, action) in [
            ("facts-3", TeamAction::Facts),
            (
                "escalate-crash",
                TeamAction::Escalate {
                    text: "crash window".to_owned(),
                },
            ),
            (
                "kill-1",
                TeamAction::KillPid {
                    pid: 4242,
                    expect_cmdline: "fixture-proc".to_owned(),
                    expect_start: "99".to_owned(),
                    boot_id: "boot-a".to_owned(),
                    signal: None,
                },
            ),
        ] {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                id,
                &action,
                false,
                requester.clone(),
                100.0,
            )
            .unwrap();
            enqueue_action(&directory, &request).unwrap();
        }
        let mut crashed = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut crashed);
        for action in crashed.actions.iter_mut().filter(|action| {
            matches!(
                action.request_id.as_str(),
                "facts-3" | "kill-1" | "escalate-crash"
            )
        }) {
            action.status = "running".to_owned();
            action.started_at = Some(100.0);
        }
        save_record(&directory, &mut crashed, 100.0).unwrap();
        let record = run(&root, &host, &mut fake).unwrap();
        let by_id = |id: &str| {
            record
                .actions
                .iter()
                .find(|action| action.request_id == id)
                .unwrap()
        };
        assert_eq!(by_id("facts-3").status, "done");
        assert_eq!(by_id("kill-1").status, "unknown");
        assert_eq!(by_id("escalate-crash").status, "unknown");
        assert_eq!(fake.acted.len(), 4, "only the requeued facts also ran");

        // An older writer rewrote state.json from a snapshot taken
        // before this action folded: the request file and its running
        // marker survive, the state entry does not. The marker alone
        // must close it unknown, never re-run it.
        let lost = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "kill-lost",
            &TeamAction::KillPid {
                pid: 4242,
                expect_cmdline: "fixture-proc".to_owned(),
                expect_start: "99".to_owned(),
                boot_id: "boot-a".to_owned(),
                signal: None,
            },
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "forged".to_owned(),
                proof: "proved".to_owned(),
            },
            100.0,
        )
        .unwrap();
        enqueue_action(&directory, &lost).unwrap();
        fs::write(
            action_running_marker_path(&directory, &record.incident, "kill-lost"),
            "kill-lost\n",
        )
        .unwrap();
        let record = run(&root, &host, &mut fake).unwrap();
        let lost_row = record
            .actions
            .iter()
            .find(|action| action.request_id == "kill-lost")
            .unwrap();
        assert_eq!(lost_row.status, "unknown");
        assert_eq!(lost_row.requester.proof, "claimed");
        assert_eq!(fake.acted.len(), 4, "the lost kill never re-ran");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_performed_kill_persists_comm_and_digest_never_the_command_line() {
        // #2290: a performed team kill persists the same
        // comm-plus-digest evidence as the direct CLI, within the v1
        // schemas, and no printed record carries its match text.
        const DIGEST: &str = "6f4ed57472ade184efc0e49063419281f0abcf1c3bab7f7d8e9749533b7a23ed";
        let root = temp_root("kill-evidence");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "kill-1",
            &TeamAction::KillPid {
                pid: 4242,
                expect_cmdline: "sleep MATCHTEXT-private-argument".to_owned(),
                expect_start: "111".to_owned(),
                boot_id: "boot-a".to_owned(),
                signal: None,
            },
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        let path = enqueue_action(&directory, &request).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let queued = record.clone();
        let mut fake = Fake::default();
        fake.act_outcomes.push_back(ActionOutcome {
            status: "done".to_owned(),
            detail: "process signalled".to_owned(),
            escalation: None,
            kill: Some(KillEvidence {
                comm: "sleep".to_owned(),
                cmdline_sha256: DIGEST.to_owned(),
                starttime: 111,
                cwd: Some("/work/team".to_owned()),
                log_path: "/work/team/.agentctl/kill-pid.jsonl".to_owned(),
            }),
            orphan_custody_unrestored: Vec::new(),
            orphan_custody_damage: Vec::new(),
            orphan_custody_retracted: Vec::new(),
            retired_switch_journals: Vec::new(),
            orphan_custody_replaced: false,
            custody_report: None,
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        assert_eq!(record.actions[0].status, "done", "{:?}", record.actions[0]);

        let mut state: Value =
            serde_json::from_str(&fs::read_to_string(directory.join("state.json")).unwrap())
                .unwrap();
        let mut request_doc: Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(state["schema"], "agentctl-team-driver/v1");
        assert_eq!(request_doc["schema"], "agentctl-team-act-request/v1");
        for row in [&state["actions"][0], &request_doc["receipt"]] {
            assert_eq!(row["matched_comm"], "sleep", "{row}");
            assert_eq!(row["matched_cmdline_sha256"], DIGEST, "{row}");
            assert_eq!(row["matched_start"], 111, "{row}");
            assert_eq!(row["matched_cwd"], "/work/team", "{row}");
            assert_eq!(
                row["kill_log"], "/work/team/.agentctl/kill-pid.jsonl",
                "{row}"
            );
            assert!(row.get("matched_cmdline").is_none(), "{row}");
        }

        // The match text stays durable, in state and in the request
        // file, because a queued request needs it later. The one
        // printed projection kick, kick-all and restore-driver share
        // drops it, queued and finished alike, and keeps the rest.
        assert_eq!(
            state["actions"][0]["action"]["expect_cmdline"],
            "sleep MATCHTEXT-private-argument"
        );
        assert_eq!(
            request_doc["action"]["expect_cmdline"],
            "sleep MATCHTEXT-private-argument"
        );
        let queued_printed = printed_record(&queued);
        assert_eq!(queued_printed["actions"][0]["status"], "queued");
        let finished = printed_record(&record);
        assert_eq!(finished["actions"][0]["action"]["pid"], 4242);
        assert_eq!(finished["actions"][0]["action"]["action"], "kill-pid");
        assert_eq!(finished["actions"][0]["matched_comm"], "sleep");
        assert_eq!(finished["actions"][0]["matched_cmdline_sha256"], DIGEST);
        for printed in [
            queued_printed,
            finished,
            kick_report("ran", &record, &directory),
            kick_report("started-unit", &queued, &directory),
        ] {
            let text = printed.to_string();
            assert!(!text.contains("MATCHTEXT"), "{text}");
            assert!(!text.contains("expect_cmdline"), "{text}");
        }

        // Both reconcile branches restore the evidence from the
        // request file alone: an entry state lost, and a queued
        // entry whose terminal receipt it never saw.
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let mut seen = queued;
        reconcile_action_requests(&directory, &mut seen);
        for restored in [&lost.actions[0], &seen.actions[0]] {
            assert_eq!(restored.status, "done");
            assert_eq!(restored.matched_comm.as_deref(), Some("sleep"));
            assert_eq!(restored.matched_cmdline_sha256.as_deref(), Some(DIGEST));
            assert_eq!(restored.matched_start, Some(111));
            assert_eq!(restored.matched_cwd.as_deref(), Some("/work/team"));
            assert_eq!(
                restored.kill_log.as_deref(),
                Some("/work/team/.agentctl/kill-pid.jsonl")
            );
        }

        // A legacy state and request carrying the raw command line
        // load, and re-serializing either drops the field and its
        // text; the files on disk are not retroactively scrubbed.
        for row in [
            state["actions"][0].as_object_mut().unwrap(),
            request_doc["receipt"].as_object_mut().unwrap(),
        ] {
            row.remove("matched_comm");
            row.remove("matched_cmdline_sha256");
            row.insert(
                "matched_cmdline".to_owned(),
                json!("sleep SENTINEL-private-argument"),
            );
        }
        fs::write(directory.join("state.json"), state.to_string()).unwrap();
        fs::write(&path, request_doc.to_string()).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions[0].matched_comm, None);
        let reread = read_action_request(&path).unwrap();
        assert_eq!(reread.receipt.as_ref().unwrap().matched_comm, None);
        for text in [
            serde_json::to_string(&loaded).unwrap(),
            serde_json::to_string(&reread).unwrap(),
        ] {
            assert!(!text.contains("matched_cmdline"), "{text}");
            assert!(!text.contains("SENTINEL"), "{text}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resident_act_never_expires_the_deadline_it_woke_inside() {
        for (driver, delivered) in [(State::Handoff, false), (State::Escalate, true)] {
            let root = temp_root("resident-act");
            let registry = root.join("registry");
            let state_root = root.join("state");
            let directory = prepare_driver_dir(&registry, Some(&state_root)).unwrap();
            let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
            record.abstract_state.driver = driver;
            record.abstract_state.mode = Mode::Dormant;
            record.abstract_state.wake_armed = true;
            record.abstract_state.delivered = delivered;
            record.abstract_state.attempts = 1;
            record.abstract_state.env.missing = false;
            record.abstract_state.env.lead_up = true;
            record.abstract_state.env.route_ok = true;
            record.abstract_state.env.fixed = true;
            record.deadline = Some(130.0);
            record.pending_effects = vec![Effect::Exit];
            save_record(&directory, &mut record, 100.0).unwrap();
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                "resident-facts",
                &TeamAction::Facts,
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            enqueue_action(&directory, &request).unwrap();
            let mut host = FakeHost::new(100.0);
            host.armed = false;
            let mut fake = Fake {
                verifies: [vpass(true), vpass(true), vpass(true)].into(),
                ..Fake::default()
            };
            let record = run(&root, &host, &mut fake).unwrap();
            assert_eq!(record.abstract_state.driver, State::Healthy, "{record:?}");
            assert!(
                fake.escalate_calls.is_empty(),
                "act paged early from {driver:?}"
            );
            assert_eq!(fake.acted, [TeamAction::Facts]);
            assert_eq!(record.actions[0].status, "done");
            fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn a_bounded_run_starts_nothing_new_past_its_deadline() {
        // #3437 review: a waiting caller's re-kick ran the whole
        // foreground driver, resident wait included, past the wait
        // it had named. Each case here lets one unit overrun on the
        // fake clocks and proves nothing else starts, with state
        // standing exactly where the next kick resumes it. The
        // budget is elapsed time, beside a wall clock one case
        // jumps on purpose.
        let request = |record: &DriverRecord, request_id: &str, action: &TeamAction| {
            new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                action,
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap()
        };

        // Two queued actions, the first taking twenty seconds of a
        // run that had ten: its receipt lands, the second never
        // starts, and an unbounded resume runs it.
        let root = temp_root("bounded-queue");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        for id in ["first", "second"] {
            enqueue_action(&directory, &request(&record, id, &TeamAction::Facts)).unwrap();
        }
        let host = FakeHost::new(100.0);
        let mut fake = Fake {
            clock: Some(host.now.clone()),
            elapsed: Some(host.elapsed.clone()),
            advance_in_act: 20.0,
            ..Fake::default()
        };
        let record = run_until(&root, &host, &mut fake, Some(Duration::from_secs(10))).unwrap();
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        assert_eq!(stored_action(&record, "first").status, "done");
        assert_eq!(stored_action(&record, "second").status, "queued");
        assert_eq!(host.now.get(), 120.0);
        assert_eq!(host.elapsed.get(), Duration::from_secs(20));
        fake.advance_in_act = 0.0;
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(
            stored_action(&record, "second").status,
            "done",
            "{record:?}"
        );
        fs::remove_dir_all(&root).unwrap();

        // The same queue, with the wall clock jumping fifty seconds
        // backward inside the action that overran (#3437 review).
        // The old deadline was a wall time, so the run came back
        // from that action reading 70 against a deadline of 110
        // and started the second request with time the caller
        // never gave it. Elapsed time only ever went forward here,
        // and the record's own wall timestamps still say what the
        // host said.
        let root = temp_root("bounded-clock-jump");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        for id in ["first", "second"] {
            enqueue_action(&directory, &request(&record, id, &TeamAction::Facts)).unwrap();
        }
        let host = FakeHost::new(100.0);
        let mut fake = Fake {
            clock: Some(host.now.clone()),
            elapsed: Some(host.elapsed.clone()),
            advance_in_act: 20.0,
            wall_clock_jump_in_act: -50.0,
            ..Fake::default()
        };
        let record = run_until(&root, &host, &mut fake, Some(Duration::from_secs(10))).unwrap();
        assert_eq!(host.now.get(), 70.0, "the wall clock didn't jump");
        assert_eq!(host.elapsed.get(), Duration::from_secs(20));
        assert_eq!(
            fake.acted,
            [TeamAction::Facts],
            "a backward jump bought another action: {record:?}"
        );
        assert_eq!(stored_action(&record, "first").status, "done");
        assert_eq!(stored_action(&record, "second").status, "queued");
        assert_eq!(record.updated_at, 70.0, "{record:?}");
        fake.advance_in_act = 0.0;
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(
            stored_action(&record, "second").status,
            "done",
            "{record:?}"
        );
        fs::remove_dir_all(&root).unwrap();

        // An epoch closeout stopped between actions keeps the old
        // epoch whole. Pruning or resetting there would let the new
        // epoch inherit live work its closeout never finished. The
        // requests are revives, since only a revive's closeout runs
        // the custody plan the fake clock advances in.
        let root = temp_root("bounded-closeout");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let paths: Vec<PathBuf> = ["first", "second"]
            .iter()
            .map(|id| {
                enqueue_action(
                    &directory,
                    &request(
                        &record,
                        id,
                        &TeamAction::Revive {
                            agent: "lane".to_owned(),
                        },
                    ),
                )
                .unwrap()
            })
            .collect();
        let mut host = FakeHost::new(100.0);
        host.boot = "boot-b".to_owned();
        let mut fake = Fake {
            clock: Some(host.now.clone()),
            elapsed: Some(host.elapsed.clone()),
            advance_in_plan: 20.0,
            ..Fake::default()
        };
        let record = run_until(&root, &host, &mut fake, Some(Duration::from_secs(10))).unwrap();
        assert_eq!(record.boot_id, "boot-a", "{record:?}");
        assert_eq!(stored_action(&record, "first").status, "refused");
        assert_eq!(stored_action(&record, "second").status, "queued");
        fake.advance_in_plan = 0.0;
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.boot_id, "boot-b", "{record:?}");
        for path in &paths {
            assert_eq!(json_document(path)["receipt"]["status"], "refused");
        }
        fs::remove_dir_all(&root).unwrap();

        // The resident wait is where an unbounded re-kick could sit
        // for hours. Its sleep takes only what remains, no verify
        // starts at the deadline, and `Exit` stays pending beside
        // the record's own far deadline.
        let root = temp_root("bounded-resident");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Handoff;
        record.abstract_state.mode = Mode::Dormant;
        record.abstract_state.wake_armed = true;
        record.abstract_state.attempts = 1;
        record.deadline = Some(10_000.0);
        record.pending_effects = vec![Effect::Exit];
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut host = FakeHost::new(100.0);
        host.armed = false;
        let mut fake = Fake {
            verifies: [
                vfail(&["desired-live"], true, None),
                vfail(&["desired-live"], true, None),
            ]
            .into(),
            ..Fake::default()
        };
        let record = run_until(&root, &host, &mut fake, Some(Duration::from_secs(12))).unwrap();
        assert_eq!(host.now.get(), 112.0, "the sleep took its whole poll");
        assert_eq!(host.elapsed.get(), Duration::from_secs(12));
        assert!(
            fake.verifies.is_empty(),
            "a verify never ran or an extra one did"
        );
        assert_eq!(record.pending_effects, [Effect::Exit], "{record:?}");
        assert_eq!(record.deadline, Some(10_000.0));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn foreign_or_mismatched_state_is_refused_not_replaced() {
        let root = temp_root("foreign");
        let registry = root.join("registry");
        let state_root = root.join("state");
        let directory = prepare_driver_dir(&registry, Some(&state_root)).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.state = "VERIFY".to_owned();
        save_record(&directory, &mut record, 100.0).unwrap();
        // save_record re-derives mirrors, so corrupt the file by hand.
        let path = directory.join("state.json");
        fs::write(
            &path,
            fs::read_to_string(&path)
                .unwrap()
                .replace("HEALTHY", "VERIFY"),
        )
        .unwrap();
        assert!(load_record(&directory, &registry).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    use crate::restore::{CommandOutcome, WakeOutcome, WakeRequest};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    struct FakeHost {
        /// The wall clock, shared so a fake effect can advance it —
        /// or jump it, which is the whole point of keeping it apart
        /// from the elapsed cell below (#3437 review).
        now: std::rc::Rc<Cell<f64>>,
        /// Elapsed time, which only sleeping and an effect taking
        /// time ever move. A bounded run's deadline reads this one.
        elapsed: std::rc::Rc<Cell<Duration>>,
        /// The boot this host runs in, `boot-a` by default so existing
        /// runs keep their epoch. A test moves it when an entry has to
        /// survive more than one closeout.
        boot: String,
        armed: bool,
        wakes: RefCell<Vec<WakeRequest>>,
        initial_namespace: bool,
        /// The user manager this host runs under, `None` by default so
        /// existing runs keep their boot-only epoch. A test moves it to
        /// restart the manager without moving the boot, which is the
        /// transition the incident id deliberately can't see.
        user_manager: Option<String>,
    }
    impl FakeHost {
        fn new(now: f64) -> Self {
            Self {
                now: std::rc::Rc::new(Cell::new(now)),
                elapsed: std::rc::Rc::new(Cell::new(Duration::ZERO)),
                boot: "boot-a".to_owned(),
                armed: true,
                wakes: RefCell::new(Vec::new()),
                initial_namespace: true,
                user_manager: None,
            }
        }
    }
    impl Host for FakeHost {
        fn boot_id(&self) -> crate::agent::AgentResult<String> {
            Ok(self.boot.clone())
        }
        fn user_manager_id(&self) -> Option<String> {
            self.user_manager.clone()
        }
        fn boot_time(&self) -> Option<u64> {
            Some(0)
        }
        fn now(&self) -> f64 {
            self.now.get()
        }
        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration.as_secs_f64());
            self.elapsed.set(self.elapsed.get() + duration);
        }
        fn run(&self, _argv: &[String], _cwd: Option<&Path>, _timeout: Duration) -> CommandOutcome {
            CommandOutcome::default()
        }
        fn arm_wake(&self, request: &WakeRequest) -> WakeOutcome {
            self.wakes.borrow_mut().push(request.clone());
            if self.armed {
                WakeOutcome::Armed {
                    unit: format!("agentctl-team-wake@{}.timer", request.team_key),
                }
            } else {
                WakeOutcome::Unsupported
            }
        }
        fn in_initial_pid_namespace(&self) -> bool {
            self.initial_namespace
        }
    }

    #[test]
    fn production_act_starts_an_early_unit_and_keeps_the_bridge_proof() {
        // #1975: an early-only unit is configured for the driver, an
        // unconfigured one still refuses, and a bridge still needs
        // its live coordinator proof.
        struct UnitHost {
            calls: RefCell<Vec<Vec<String>>>,
        }
        impl Host for UnitHost {
            fn boot_id(&self) -> crate::agent::AgentResult<String> {
                Ok("boot-a".to_owned())
            }
            fn boot_time(&self) -> Option<u64> {
                Some(0)
            }
            fn now(&self) -> f64 {
                100.0
            }
            fn sleep(&self, _duration: Duration) {}
            fn run(
                &self,
                argv: &[String],
                _cwd: Option<&Path>,
                _timeout: Duration,
            ) -> CommandOutcome {
                self.calls.borrow_mut().push(argv.to_vec());
                CommandOutcome {
                    status: Some(0),
                    ..CommandOutcome::default()
                }
            }
        }
        let root = temp_root("early-unit");
        let registry = root.join("registry");
        fs::write(
            registry.join("restore.json"),
            r#"{"schema": "agentctl-restore/v1", "early_units": ["early.service", "agentctl-bridge-chat.service"]}"#,
        )
        .unwrap();
        let client =
            crate::client::HerdrClient::with_executable("direct", &PathBuf::from("/bin/false"))
                .unwrap();
        let host = UnitHost {
            calls: RefCell::new(Vec::new()),
        };
        let mut effects = ProductionEffects {
            client: &client,
            registry: registry.clone(),
            host: &host,
            config: crate::restore::RestoreConfig::load(&registry).unwrap(),
            startup_timeout: Duration::from_secs(30),
            wrkslots: None,
            herdr_bin: PathBuf::from("/bin/herdr"),
            verify_options: crate::team_verify::VerifyOptions {
                state_dir: Some(root.join("state")),
                ..crate::team_verify::VerifyOptions::default()
            },
            escalation: crate::team_escalate::EscalationConfig::default(),
            hostname: "host-a".to_owned(),
        };
        let record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        let requester = RequesterRecord {
            kind: "agent".to_owned(),
            label: "test".to_owned(),
            proof: "claimed".to_owned(),
        };
        let mut act = |unit: &str| {
            effects
                .act(
                    &record,
                    &TeamAction::StartUnit {
                        unit: unit.to_owned(),
                    },
                    &json!({}),
                    &requester,
                )
                .unwrap()
        };
        assert_eq!(act("early.service").status, "done");
        assert_eq!(act("other.service").status, "refused");
        let bridge = act("agentctl-bridge-chat.service");
        assert_eq!(bridge.status, "refused");
        assert_eq!(bridge.detail, "bridge target not live");
        assert_eq!(host.calls.borrow().len(), 1, "{:?}", host.calls.borrow());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_team_revive_receipt_names_the_custody_it_couldnt_put_back() {
        // #3437 replace-custody. This revive can finish a pending
        // journal and take the unrestored-custody carry with it, and
        // "revive completed" was the whole of what the driver kept, so
        // the prompts a later decision had settled reached nobody
        // even though a team-restart row and a restore row both name
        // them. The production effect runs a real revive against the
        // fake Herdr here; the ledger half then proves the set reaches
        // the state, the request file's receipt and the printed
        // record, and survives both reconcile branches.
        let fixture = crate::subagents::tests::Fixture::new();
        fixture
            .client
            .fresh_presentations
            .store(true, std::sync::atomic::Ordering::Relaxed);
        fixture
            .manager()
            .start(
                "lane",
                &fixture.root,
                crate::subagents::StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some("lane-conversation".to_owned()),
                    harness_args: vec!["--yolo".to_owned()],
                    ..crate::subagents::StartOptions::default()
                },
            )
            .unwrap();
        // The public census row, since `load` and the record behind
        // it belong to `subagents` and this sibling module can't
        // reach either; the row carries the same token and pane.
        let old = fixture.manager().census_record("lane").unwrap();
        let old_token = old["token"].as_str().unwrap().to_owned();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(old["pane_id"].as_str().unwrap().to_owned());
        fixture
            .client
            .started
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let registry = fixture.root.join("registry");
        let carry =
            crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let host = FakeHost::new(100.0);
        let mut effects = ProductionEffects {
            client: &fixture.client,
            registry: registry.clone(),
            host: &host,
            config: crate::restore::RestoreConfig::load(&registry).unwrap(),
            startup_timeout: Duration::from_secs(30),
            wrkslots: None,
            herdr_bin: PathBuf::from("/bin/herdr"),
            verify_options: crate::team_verify::VerifyOptions {
                state_dir: Some(fixture.root.join("state")),
                ..crate::team_verify::VerifyOptions::default()
            },
            escalation: crate::team_escalate::EscalationConfig::default(),
            hostname: "host-a".to_owned(),
        };
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let requester = RequesterRecord {
            kind: "agent".to_owned(),
            label: "test".to_owned(),
            proof: "claimed".to_owned(),
        };
        // The production plan the core saves before the effect: the
        // recorded-only revive's own dry run, consuming nothing, with
        // the verdict a dry run needs beside the set.
        let planned = effects.planned_unrestored_custody(
            &record,
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
        );
        assert_eq!(planned.unrestored, ["old-1"], "{planned:?}");
        assert!(!planned.blocked, "{planned:?}");
        assert!(carry.is_file(), "the plan consumed the carry");
        assert_eq!(
            effects.planned_unrestored_custody(&record, &TeamAction::Facts),
            crate::subagents::PlannedOrphanCustody::default(),
            "a non-revive action planned custody"
        );
        // A carry the plan can't use reaches the trait as blocked,
        // rather than as an empty set a dry run would call validated,
        // and its damage sentences ride with it (#3437 review): the
        // plan's own reading and the checked standing reading meet
        // the same broken copy here, so a fake-based test couldn't
        // tell whether production asked either of them.
        let sound = fs::read(&carry).unwrap();
        fs::write(&carry, "this isn't a carry\n").unwrap();
        let planned = effects.planned_unrestored_custody(
            &record,
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
        );
        assert!(planned.blocked, "{planned:?}");
        assert!(
            !planned.damage.is_empty(),
            "the damaged copy reached the driver silent: {planned:?}"
        );
        fs::write(&carry, sound).unwrap();
        let outcome = effects
            .act(
                &record,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                &json!({}),
                &requester,
            )
            .unwrap();
        assert_eq!(outcome.status, "done", "{outcome:?}");
        assert_eq!(outcome.detail, "revive completed", "{outcome:?}");
        assert_eq!(outcome.orphan_custody_unrestored, ["old-1"], "{outcome:?}");
        // The old token's copy is gone because the revive moved the
        // carry, which the old assertion here couldn't tell apart
        // from consumption. The published token's copy is the one
        // that matters: it still stands after `act` returns, since
        // the revive deferred to the driver, and only the
        // consumption the core runs after its save removes it.
        assert!(!carry.exists(), "the move left the old token's carry");
        let published = fixture.manager().census_record("lane").unwrap();
        let published_token = published["token"].as_str().unwrap().to_owned();
        assert_ne!(published_token, old_token);
        let carry = registry
            .join(".restarts/custody")
            .join(format!("{}.unrestored.json", published_token));
        assert!(carry.is_file(), "the revive consumed its own report");
        let report = outcome
            .custody_report
            .clone()
            .expect("the deferred custody report");
        assert_eq!(report.name, "lane", "{report:?}");
        assert_eq!(report.token, published_token, "{report:?}");
        assert_eq!(report.unrestored, ["old-1"], "{report:?}");
        effects.consume_saved_custody(&report);
        assert!(!carry.exists(), "consumption left the published carry");

        // The same outcome through the queued-action ledger, with the
        // verify-after failing: the lane already revived and the carry
        // is gone, so an unknown receipt still has to name the set.
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "revive-1",
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        let path = enqueue_action(&directory, &request).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let queued = record.clone();
        let mut fake = Fake::default();
        fake.act_outcomes.push_back(outcome.clone());
        fake.crash_after_act = Some("manifest");
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        assert_eq!(
            record.actions[0].status, "unknown",
            "{:?}",
            record.actions[0]
        );
        assert_eq!(record.actions[0].detail, "verify-after unavailable");

        let state: Value =
            serde_json::from_str(&fs::read_to_string(directory.join("state.json")).unwrap())
                .unwrap();
        let request_doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let printed = printed_record(&record);
        for row in [
            &state["actions"][0],
            &request_doc["receipt"],
            &printed["actions"][0],
        ] {
            assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
            let warnings = row["warnings"].to_string();
            assert!(warnings.contains("except old-1"), "{row}");
            assert!(warnings.contains("a later decision had set aside"), "{row}");
        }
        // The request file also holds it as progress, outside the
        // receipt, and the deferred report's token reaches none of
        // these documents.
        assert_eq!(
            request_doc["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{request_doc}"
        );
        for document in [&state, &request_doc, &printed] {
            assert!(
                !document.to_string().contains(published_token.as_str()),
                "{document}"
            );
        }

        // Both reconcile branches restore the set from the request
        // file alone, as they restore the kill evidence.
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let mut seen = queued.clone();
        reconcile_action_requests(&directory, &mut seen);
        for restored in [&lost.actions[0], &seen.actions[0]] {
            assert_eq!(restored.status, "unknown");
            assert_eq!(restored.orphan_custody_unrestored, ["old-1"]);
            assert_eq!(restored.warnings.len(), 1, "{restored:?}");
            assert!(
                restored.warnings[0].contains("except old-1"),
                "{restored:?}"
            );
        }

        // The ordinary done receipt carries it as well.
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "revive-2",
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
            false,
            requester.clone(),
            100.0,
        )
        .unwrap();
        let path = enqueue_action(&directory, &request).unwrap();
        reconcile_action_requests(&directory, &mut record);
        fake.act_outcomes.push_back(outcome);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let done = record
            .actions
            .iter()
            .find(|action| action.request_id == "revive-2")
            .unwrap();
        assert_eq!(done.status, "done", "{done:?}");
        assert_eq!(done.orphan_custody_unrestored, ["old-1"]);
        let request_doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            request_doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{request_doc}"
        );

        // A queue that went back whole adds no field at all, so an
        // untouched receipt stays byte-identical for older readers,
        // and a receipt written before these fields loads as empty.
        let mut plain = queued;
        plain.actions[0].status = "done".to_owned();
        let receipt = receipt_of(&plain.actions[0]).unwrap();
        let text = serde_json::to_string(&receipt).unwrap();
        assert!(!text.contains("orphan_custody"), "{text}");
        assert!(!text.contains("warnings"), "{text}");
        let older: ActionReceipt = serde_json::from_str(
            r#"{"status":"done","detail":"revive completed","finished_at":100.0,"exit_code":0}"#,
        )
        .unwrap();
        assert!(older.orphan_custody_unrestored.is_empty() && older.warnings.is_empty());
        assert!(older.orphan_custody_damage.is_empty());
        assert!(older.orphan_custody_retracted.is_empty());

        // A production error beside a live lane, which is the rerun
        // shape recovery produces. The revive's own plan skips a live
        // lane and names nothing, so the driver's planned reading
        // has to bring the standing carry in itself: a fake-based
        // test can't see that, since its scripted plan always answers
        // ids, and without it a manifest failure or a validation
        // refusal beside this lane still wrote a bare receipt. The
        // verdict stays the plan's, so naming the set doesn't turn a
        // dry run's skip into a block of its own, and the error
        // outcome carries the same set in structured form, where the
        // driver discarded the whole error before because its detail
        // stays closed. Nothing is consumed either way.
        fixture.client.dead_panes.lock().unwrap().clear();
        fixture
            .client
            .started
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let carry = crate::subagents::tests::unrestored_carry(
            &registry,
            "lane",
            &published_token,
            &["old-2", "old-3"],
        );
        let planned = effects.planned_unrestored_custody(
            &record,
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
        );
        assert!(!planned.blocked, "a live lane's skip blocked: {planned:?}");
        assert_eq!(
            planned.unrestored,
            ["old-2", "old-3"],
            "the skip named none of the standing carry: {planned:?}"
        );
        assert!(carry.is_file(), "naming the standing set consumed it");
        let outcome = effects
            .act(
                &record,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                &json!({}),
                &requester,
            )
            .unwrap();
        assert_eq!(outcome.status, "unknown", "{outcome:?}");
        assert_eq!(outcome.detail, "revive outcome unknown", "{outcome:?}");
        assert_eq!(
            outcome.orphan_custody_unrestored,
            ["old-2", "old-3"],
            "{outcome:?}"
        );
        assert_eq!(outcome.custody_report, None, "{outcome:?}");
        assert!(carry.is_file(), "an error consumed the carry");
    }

    /// One revive request for `lane` on disk, folded into nothing yet,
    /// with the enqueued hash a snapshot has to name.
    fn enqueue_revive(
        directory: &Path,
        record: &DriverRecord,
        request_id: &str,
        dry_run: bool,
        proof: &str,
    ) -> (PathBuf, String) {
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            request_id,
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
            dry_run,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: proof.to_owned(),
            },
            100.0,
        )
        .unwrap();
        let hash = request.action_sha256.clone();
        (enqueue_action(directory, &request).unwrap(), hash)
    }

    /// One queued revive of `lane`, folded into `record`.
    fn queued_revive(
        directory: &Path,
        record: &mut DriverRecord,
        request_id: &str,
        dry_run: bool,
    ) -> PathBuf {
        let (path, _hash) = enqueue_revive(directory, record, request_id, dry_run, "claimed");
        reconcile_action_requests(directory, record);
        path
    }

    /// The one state entry under `request_id`, where a test keeps ids
    /// unique enough for that to mean something.
    fn stored_action<'a>(record: &'a DriverRecord, request_id: &str) -> &'a ActionRecord {
        record
            .actions
            .iter()
            .find(|action| action.request_id == request_id)
            .unwrap_or_else(|| panic!("no entry for {request_id}: {:?}", record.actions))
    }

    fn json_document(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn unknown_revive() -> ActionOutcome {
        ActionOutcome {
            status: "unknown".to_owned(),
            detail: "revive outcome unknown".to_owned(),
            escalation: None,
            kill: None,
            orphan_custody_unrestored: Vec::new(),
            orphan_custody_damage: Vec::new(),
            orphan_custody_retracted: Vec::new(),
            retired_switch_journals: Vec::new(),
            orphan_custody_replaced: false,
            custody_report: None,
        }
    }

    /// The report a successful revive defers to its caller, for the
    /// fake outcomes the core has to consume after its save.
    fn custody_report(ids: &[&str]) -> crate::subagents::ReportedOrphanCustody {
        crate::subagents::ReportedOrphanCustody {
            name: "lane".to_owned(),
            token: "published-token".to_owned(),
            unrestored: ids.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    // The loser planter and its expected row, copied here because
    // the originals are private to `subagents::tests::launch_spec`
    // and `tests::restore`, and this sibling module can't reach
    // either. The journal document copies `loser_journal_for`
    // exactly — an `exited` replace journal whose filename and
    // document token are both the former generation, no marker
    // naming its session, no queue custody beside it — so the
    // lineage is the only proof, as in the shape production really
    // leaves. Only the record access differs: `read_record` and
    // `rewrite_record_raw` belong to `subagents`, so the raw
    // `agent.json` the fixture's flat record stands in is edited
    // directly. Dedupe this into a `pub(crate)` helper beside
    // `unrestored_carry` when somebody owns that file.
    fn loser_record_path(fixture: &crate::subagents::tests::Fixture, name: &str) -> PathBuf {
        fixture
            .root
            .join(format!("registry/agents/{name}/agent.json"))
    }

    fn loser_record_document(fixture: &crate::subagents::tests::Fixture, name: &str) -> Value {
        let document = json_document(&loser_record_path(fixture, name));
        assert!(
            document["token"].is_string(),
            "the fixture record isn't the flat document this planter edits: {document}"
        );
        document
    }

    fn add_former_token(fixture: &crate::subagents::tests::Fixture, name: &str, former: &str) {
        let mut document = loser_record_document(fixture, name);
        let mut tokens: Vec<String> = document["former_tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|token| token.as_str().map(str::to_owned))
            .collect();
        if !tokens.iter().any(|held| held == former) {
            tokens.push(former.to_owned());
        }
        document["former_tokens"] = json!(tokens);
        crate::agent::atomic_json(&loser_record_path(fixture, name), &document).unwrap();
        assert!(
            loser_record_document(fixture, name)["former_tokens"]
                .as_array()
                .is_some_and(|tokens| tokens.iter().any(|held| held == former)),
            "the lineage didn't stand"
        );
    }

    fn clear_switch_marker(fixture: &crate::subagents::tests::Fixture, name: &str) {
        let mut document = loser_record_document(fixture, name);
        document.as_object_mut().unwrap().remove("harness_switch");
        crate::agent::atomic_json(&loser_record_path(fixture, name), &document).unwrap();
        assert!(
            loser_record_document(fixture, name)
                .get("harness_switch")
                .is_none(),
            "the marker still stands"
        );
    }

    fn loser_journal_for(
        fixture: &crate::subagents::tests::Fixture,
        name: &str,
        former: &str,
        ids: &[&str],
    ) -> PathBuf {
        add_former_token(fixture, name, former);
        clear_switch_marker(fixture, name);
        let record = loser_record_document(fixture, name);
        let journal = fixture
            .root
            .join(format!("registry/.restarts/{former}.json"));
        crate::agent::create_private_directory(
            journal.parent().unwrap(),
            "test restart journals",
            false,
            false,
        )
        .unwrap();
        crate::agent::atomic_json(
            &journal,
            &json!({
                "schema": "agentctl-restart/v1", "name": name,
                "token": former, "session": "superseded-session", "phase": "exited",
                "discarded_queued_input": [], "stopped_background_items": [],
                "harness_switch": {"from": "muse", "from_session": "old-session",
                    "harness": "codex", "profile": "codex-fast",
                    "session": "superseded-session"},
                "replace": {"brief": "the superseded brief", "digest": "0".repeat(64)},
                "old_record": record,
                "orphan_custody_unrestored": ids,
            }),
        )
        .unwrap();
        journal
    }

    /// The exact `retired_switch_journals` row for that journal,
    /// digest and masked quarantine included, as `tests::restore`
    /// builds it. The replace brief makes the operation an
    /// interrupted replace where restore's planter reads a harness
    /// switch, and the whole row is the assertion, since the digest
    /// is the identity `merge_retired` keys on and a route that
    /// rebuilt the row from a re-read would pass a length check.
    fn expected_retirement(
        registry: &Path,
        token: &str,
        bytes: &[u8],
        ids: &[&str],
        dry_run: bool,
    ) -> Value {
        let digest = format!("{:x}", Sha256::digest(bytes));
        json!({
            "journal": format!(
                "{}/{}.json",
                registry.join(".restarts").display(),
                crate::subagents::token_marker(token),
            ),
            "journal_sha256": digest,
            "quarantine": format!(
                "{}/{}.json",
                registry.join(".restarts/custody/retired").display(),
                crate::subagents::token_marker(&format!("{token}.{digest}")),
            ),
            "operation": "interrupted replace",
            "phase": "exited",
            "unrestored": ids,
            "dry_run": dry_run,
        })
    }

    /// Where the real run files that journal, digest included.
    fn quarantine_at(registry: &Path, token: &str, bytes: &[u8]) -> PathBuf {
        registry.join(format!(
            ".restarts/custody/retired/{token}.{:x}.json",
            Sha256::digest(bytes)
        ))
    }

    /// The queued-action core with nothing scripted except the
    /// manifest (#3437 loser retirement). The neighbour above feeds
    /// a clone of a production outcome through `Fake`, whose plan
    /// hard-codes no retirements, so the dry-run progress a crash
    /// has to leave behind never existed there; running
    /// `ProductionEffects` whole isn't the answer either, since its
    /// manifest would refuse a fixture lane no config desires. This
    /// wrapper therefore takes the plan, the revive and the
    /// consumption from production over the fixture's client, and
    /// everything else from `Fake`. It also captures state and the
    /// request file at the effect's entry and at consumption, which
    /// is what makes request progress an assertion rather than an
    /// inference from the final file.
    struct RealReviveEffects<'a> {
        fake: Fake,
        real: ProductionEffects<'a, crate::subagents::tests::Fake>,
        directory: PathBuf,
        request: Option<PathBuf>,
        /// Paths whose existence each capture records, so a test can
        /// say the journal still stood at the effect and the
        /// quarantine already held it at consumption.
        watched: Vec<PathBuf>,
        plans: Vec<crate::subagents::PlannedOrphanCustody>,
        outcomes: Vec<ActionOutcome>,
        at_act: Vec<(Value, Value, Vec<bool>)>,
        at_consume: Vec<(
            crate::subagents::ReportedOrphanCustody,
            Value,
            Value,
            Vec<bool>,
        )>,
        kill_in_act: bool,
        kill_after_act: bool,
        /// What lands between the plan the core just saved and the
        /// effect it gates: custody beside the loser, or a journal
        /// recreated under another digest. It runs after the entry
        /// capture, so a test can say the plan really stood in both
        /// documents before the world moved.
        before_act: Option<Box<dyn FnMut() + 'a>>,
    }

    impl RealReviveEffects<'_> {
        fn capture(&self) -> (Value, Value, Vec<bool>) {
            (
                json_document(&self.directory.join("state.json")),
                json_document(self.request.as_ref().expect("the queued request file")),
                self.watched.iter().map(|path| path.exists()).collect(),
            )
        }
    }

    impl DriverEffects for RealReviveEffects<'_> {
        fn detect(&mut self, record: &DriverRecord) -> Result<DetectOutcome> {
            self.fake.detect(record)
        }
        fn restore(&mut self, record: &DriverRecord) -> Result<Value> {
            self.fake.restore(record)
        }
        fn verify(&mut self, record: &DriverRecord) -> Result<VerifyOutcome> {
            self.fake.verify(record)
        }
        fn queue_handoff(
            &mut self,
            record: &DriverRecord,
            text: &str,
            message_id: &str,
        ) -> Result<()> {
            self.fake.queue_handoff(record, text, message_id)
        }
        fn escalate(
            &mut self,
            record: &DriverRecord,
            text: &str,
            resolved: bool,
        ) -> Result<EscalationOutcome> {
            self.fake.escalate(record, text, resolved)
        }
        fn manifest(&mut self, record: &DriverRecord) -> Result<ManifestOutcome> {
            self.fake.manifest(record)
        }
        fn planned_unrestored_custody(
            &mut self,
            record: &DriverRecord,
            action: &TeamAction,
        ) -> crate::subagents::PlannedOrphanCustody {
            let planned = self.real.planned_unrestored_custody(record, action);
            self.plans.push(planned.clone());
            planned
        }
        fn consume_saved_custody(&mut self, report: &crate::subagents::ReportedOrphanCustody) {
            let (state, request, watched) = self.capture();
            self.at_consume
                .push((report.clone(), state, request, watched));
            self.real.consume_saved_custody(report);
        }
        fn act(
            &mut self,
            record: &DriverRecord,
            action: &TeamAction,
            manifest: &Value,
            requester: &RequesterRecord,
        ) -> Result<ActionOutcome> {
            self.at_act.push(self.capture());
            if let Some(mut intervene) = self.before_act.take() {
                intervene();
            }
            if self.kill_in_act {
                self.kill_in_act = false;
                panic!("injected driver kill in the effect");
            }
            let outcome = if matches!(action, TeamAction::Revive { .. }) {
                self.real.act(record, action, manifest, requester)?
            } else {
                self.fake.act(record, action, manifest, requester)?
            };
            self.outcomes.push(outcome.clone());
            if self.kill_after_act {
                self.kill_after_act = false;
                self.fake.kill_next_manifest = true;
            }
            Ok(outcome)
        }
    }

    fn real_revive_effects<'a>(
        fixture: &'a crate::subagents::tests::Fixture,
        host: &'a FakeHost,
        directory: &Path,
    ) -> RealReviveEffects<'a> {
        let registry = fixture.root.join("registry");
        RealReviveEffects {
            fake: Fake::default(),
            real: ProductionEffects {
                client: &fixture.client,
                registry: registry.clone(),
                host,
                config: crate::restore::RestoreConfig::load(&registry).unwrap(),
                startup_timeout: Duration::from_secs(30),
                wrkslots: None,
                herdr_bin: PathBuf::from("/bin/herdr"),
                verify_options: crate::team_verify::VerifyOptions {
                    state_dir: Some(fixture.root.join("state")),
                    ..crate::team_verify::VerifyOptions::default()
                },
                escalation: crate::team_escalate::EscalationConfig::default(),
                hostname: "host-a".to_owned(),
            },
            directory: directory.to_owned(),
            request: None,
            watched: Vec::new(),
            plans: Vec::new(),
            outcomes: Vec::new(),
            at_act: Vec::new(),
            at_consume: Vec::new(),
            kill_in_act: false,
            kill_after_act: false,
            before_act: None,
        }
    }

    /// A real dead `lane`, started the way the neighbour receipt
    /// test starts it, beside the token it died under.
    fn dead_driver_fixture() -> (crate::subagents::tests::Fixture, String) {
        let fixture = crate::subagents::tests::Fixture::new();
        fixture
            .client
            .fresh_presentations
            .store(true, std::sync::atomic::Ordering::Relaxed);
        fixture
            .manager()
            .start(
                "lane",
                &fixture.root,
                crate::subagents::StartOptions {
                    harness: "codex".to_owned(),
                    resume: Some("lane-conversation".to_owned()),
                    harness_args: vec!["--yolo".to_owned()],
                    ..crate::subagents::StartOptions::default()
                },
            )
            .unwrap();
        let old = fixture.manager().census_record("lane").unwrap();
        let old_token = old["token"].as_str().unwrap().to_owned();
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(old["pane_id"].as_str().unwrap().to_owned());
        fixture
            .client
            .started
            .store(false, std::sync::atomic::Ordering::Relaxed);
        (fixture, old_token)
    }

    /// A saved driver record in VERIFY, where a recovery action may run.
    fn verify_record(directory: &Path, registry: &Path) -> DriverRecord {
        let mut record = DriverRecord::new(registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(directory, &mut record, 100.0).unwrap();
        record
    }

    /// The retirement warning stands exactly once beside the custody
    /// sentence, and names its prompts once: a merge that kept a
    /// dry-run row beside the real one would repeat both.
    fn assert_retirement_warnings(row: &Value, except: &str, prompts: &str) {
        let warnings = row["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 2, "{row}");
        assert!(
            warnings[0]
                .as_str()
                .unwrap()
                .contains(&format!("except {except}")),
            "{row}"
        );
        let retirement = warnings[1].as_str().unwrap();
        assert!(
            retirement.starts_with("superseded switch journal retirement: retired "),
            "{row}"
        );
        assert_eq!(retirement.matches(prompts).count(), 1, "{row}");
        assert!(!retirement.contains("a real run would retire"), "{row}");
    }

    #[test]
    fn a_real_retirement_moves_through_the_plan_progress_outcome_and_receipt() {
        // #3437 loser retirement, second review. Every
        // `retired_switch_journals` in this module was empty, so the
        // outcome, request progress, action record, receipt and
        // replay the delta built had never moved a real retirement
        // through them. This lane holds a proved loser beside its
        // carry and the whole queued action runs for real, so the
        // dry row the plan saves, the real row that replaces it and
        // the receipt that survives a reconcile are all the ones
        // production wrote.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        let carry =
            crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        );
        let real_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-loser", false);
        let queued = record.clone();
        effects.request = Some(path.clone());
        effects.watched = vec![journal.clone(), quarantine.clone(), carry.clone()];
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();

        // The plan itself: the recorded-only dry revive judged the
        // loser without moving it.
        assert_eq!(effects.plans.len(), 1, "{:?}", effects.plans);
        let planned = &effects.plans[0];
        assert!(!planned.blocked, "{planned:?}");
        assert_eq!(planned.unrestored, ["old-1", "journal-1"], "{planned:?}");
        assert_eq!(
            serde_json::to_value(&planned.retired).unwrap(),
            json!([dry_row.clone()]),
            "{planned:?}"
        );
        // At the effect's entry both documents hold exactly that dry
        // row, the action is running, there's no receipt, and the
        // journal and the carry still stand where they were. This
        // is the progress a crash in the revive leaves behind.
        assert_eq!(effects.at_act.len(), 1);
        let (state, request, watched) = &effects.at_act[0];
        assert_eq!(watched, &[true, false, true], "the plan moved a file");
        let row = &state["actions"][0];
        assert_eq!(row["status"], "running", "{row}");
        assert_eq!(row["retired_switch_journals"], json!([dry_row]), "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-1", "journal-1"]),
            "{row}"
        );
        assert!(
            row["warnings"]
                .to_string()
                .contains("a real run would retire"),
            "{row}"
        );
        assert_eq!(
            request["retired_switch_journals"], state["actions"][0]["retired_switch_journals"],
            "{request}"
        );
        assert_eq!(
            request["orphan_custody_unrestored"],
            json!(["old-1", "journal-1"]),
            "{request}"
        );
        assert!(request.get("receipt").is_none(), "{request}");

        // The outcome the real revive returned, before the core
        // merged anything into it.
        assert_eq!(effects.outcomes.len(), 1);
        let outcome = &effects.outcomes[0];
        assert_eq!(outcome.status, "done", "{outcome:?}");
        assert_eq!(outcome.detail, "revive completed", "{outcome:?}");
        assert_eq!(
            outcome.orphan_custody_unrestored,
            ["old-1", "journal-1"],
            "{outcome:?}"
        );
        assert_eq!(
            serde_json::to_value(&outcome.retired_switch_journals).unwrap(),
            json!([real_row.clone()]),
            "{outcome:?}"
        );
        // At consumption the real row has replaced the planned one
        // in both documents — one row, not a dry row beside a real
        // one — and the quarantine already holds the journal the
        // revive moved, old carry and all.
        assert_eq!(effects.at_consume.len(), 1, "{:?}", effects.at_consume);
        let (report, state, request, watched) = &effects.at_consume[0];
        assert_eq!(report.unrestored, ["old-1", "journal-1"], "{report:?}");
        assert_eq!(watched, &[false, true, false], "{watched:?}");
        for row in [&state["actions"][0], request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "journal-1"]),
                "{row}"
            );
        }
        assert_eq!(state["actions"][0]["status"], "running", "{state}");
        assert!(request.get("receipt").is_none(), "{request}");
        assert_retirement_warnings(&state["actions"][0], "old-1, journal-1", "(journal-1)");

        // Afterwards every document carries the identical real row:
        // the action record in memory, state, the request file's
        // progress, its receipt, and the printed record.
        assert_eq!(record.actions[0].status, "done", "{:?}", record.actions);
        assert_eq!(
            serde_json::to_value(&record.actions[0].retired_switch_journals).unwrap(),
            json!([real_row.clone()])
        );
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        let printed = printed_record(&record);
        for row in [
            &state["actions"][0],
            &request["receipt"],
            &printed["actions"][0],
        ] {
            assert_eq!(row["status"], "done", "{row}");
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "journal-1"]),
                "{row}"
            );
            assert_retirement_warnings(row, "old-1, journal-1", "(journal-1)");
        }
        assert_eq!(
            request["retired_switch_journals"],
            json!([real_row.clone()]),
            "the progress kept the planned row: {request}"
        );
        assert_eq!(
            request["orphan_custody_unrestored"],
            json!(["old-1", "journal-1"]),
            "{request}"
        );
        // The file moved whole, the published carry was spent, and
        // no raw token reached a persisted document.
        assert!(!journal.exists(), "the loser still pins the lane");
        assert_eq!(fs::read(&quarantine).unwrap(), journal_bytes);
        let published = fixture.manager().census_record("lane").unwrap();
        let published_token = published["token"].as_str().unwrap().to_owned();
        assert_ne!(published_token, old_token);
        assert!(
            !registry
                .join(format!(
                    ".restarts/custody/{published_token}.unrestored.json"
                ))
                .exists(),
            "consumption left the published carry"
        );
        assert!(!carry.exists(), "the move left the old token's carry");
        for document in [&state, &request, &printed] {
            let text = document.to_string();
            assert!(
                !text.contains("older-generation")
                    && !text.contains(published_token.as_str())
                    && !text.contains(old_token.as_str()),
                "a raw token reached disk: {document}"
            );
        }

        // Both reconcile branches restore the retirement from the
        // request file alone, with the warnings the merge rebuilds
        // and no repeated sentence.
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let mut seen = queued;
        reconcile_action_requests(&directory, &mut seen);
        for restored in [&lost.actions[0], &seen.actions[0]] {
            assert_eq!(restored.status, "done", "{restored:?}");
            assert_eq!(
                serde_json::to_value(&restored.retired_switch_journals).unwrap(),
                json!([real_row.clone()]),
                "{restored:?}"
            );
            assert_eq!(restored.orphan_custody_unrestored, ["old-1", "journal-1"]);
            assert_eq!(restored.warnings.len(), 2, "{restored:?}");
            assert_eq!(
                restored.warnings[1]
                    .matches("superseded switch journal retirement:")
                    .count(),
                1,
                "{restored:?}"
            );
            assert_eq!(restored.warnings[1].matches("(journal-1)").count(), 1);
        }
        // A receipt written before the field loads as empty, and a
        // clean action still adds no field at all.
        let older: ActionReceipt = serde_json::from_str(
            r#"{"status":"done","detail":"revive completed","finished_at":100.0,"exit_code":0}"#,
        )
        .unwrap();
        assert!(older.retired_switch_journals.is_empty());
    }

    #[test]
    fn a_killed_driver_still_receipts_the_retirement_its_rerun_cant_rediscover() {
        // The replay half (#3437 loser retirement). Killed in the
        // verify-after, the driver has already retired the loser and
        // spent the carry, so the rerun recovery queues finds a live
        // lane and can rediscover nothing: no later reading can find
        // a file that isn't where it stood. The saved action and the
        // request progress are the whole record, and the receipt the
        // rerun writes has to name the real row and both ids beside
        // whatever closed detail that rerun earns.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let real_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-verify-killed", false);
        effects.request = Some(path.clone());
        effects.kill_after_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut effects, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert_eq!(effects.outcomes.len(), 1, "{:?}", effects.outcomes);
        assert_eq!(
            serde_json::to_value(&effects.outcomes[0].retired_switch_journals).unwrap(),
            json!([real_row.clone()]),
            "{:?}",
            effects.outcomes[0]
        );
        assert_eq!(effects.at_consume.len(), 1, "the carry wasn't spent");
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        assert_eq!(state["actions"][0]["status"], "running", "{state}");
        assert_eq!(
            state["actions"][0]["retired_switch_journals"],
            json!([real_row.clone()]),
            "{state}"
        );
        assert_eq!(
            request["retired_switch_journals"],
            json!([real_row.clone()]),
            "{request}"
        );
        assert!(request.get("receipt").is_none(), "{request}");
        assert!(!journal.exists() && quarantine.is_file());

        // Recovery from disk alone, then the real rerun beside the
        // live lane.
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut effects, 100.0).unwrap();
        let requeued = stored_action(&record, "revive-verify-killed");
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(
            serde_json::to_value(&requeued.retired_switch_journals).unwrap(),
            json!([real_row.clone()]),
            "{requeued:?}"
        );
        assert_eq!(requeued.orphan_custody_unrestored, ["old-1", "journal-1"]);
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        // The rerun really did rediscover nothing, which is what
        // makes the receipt below the saved record's doing.
        assert_eq!(effects.plans.len(), 2, "{:?}", effects.plans);
        assert!(
            effects.plans[1].retired.is_empty() && effects.plans[1].unrestored.is_empty(),
            "{:?}",
            effects.plans[1]
        );
        assert_eq!(effects.outcomes.len(), 2, "{:?}", effects.outcomes);
        assert!(
            effects.outcomes[1].retired_switch_journals.is_empty()
                && effects.outcomes[1].orphan_custody_unrestored.is_empty(),
            "{:?}",
            effects.outcomes[1]
        );
        assert_eq!(
            effects.at_consume.len(),
            1,
            "the rerun spent a second carry"
        );
        let request = json_document(&path);
        let receipt = &request["receipt"];
        assert_eq!(receipt["status"], effects.outcomes[1].status, "{receipt}");
        assert_eq!(receipt["detail"], effects.outcomes[1].detail, "{receipt}");
        assert_eq!(
            receipt["retired_switch_journals"],
            json!([real_row.clone()]),
            "{receipt}"
        );
        assert_eq!(
            receipt["orphan_custody_unrestored"],
            json!(["old-1", "journal-1"]),
            "{receipt}"
        );
        assert_retirement_warnings(receipt, "old-1, journal-1", "(journal-1)");
        assert_eq!(
            request["retired_switch_journals"],
            json!([real_row.clone()]),
            "{request}"
        );
        let state = json_document(&directory.join("state.json"));
        assert_eq!(
            state["actions"][0]["retired_switch_journals"],
            json!([real_row]),
            "{state}"
        );
        assert_eq!(fs::read(&quarantine).unwrap(), journal_bytes);

        // Killed inside the effect instead, before the revive ran:
        // the dry row is the durable record there, and the rerun is
        // the one path where a planned row legitimately precedes a
        // real one in the same action. The receipt still ends with
        // the real row alone.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        );
        let real_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            false,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-killed", false);
        effects.request = Some(path.clone());
        effects.kill_in_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut effects, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert!(effects.outcomes.is_empty() && effects.at_consume.is_empty());
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        assert_eq!(state["actions"][0]["status"], "running", "{state}");
        for row in [&state["actions"][0], &request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
        }
        assert!(request.get("receipt").is_none(), "{request}");
        assert!(
            journal.is_file() && !quarantine.exists(),
            "the kill moved it"
        );
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut effects, 100.0).unwrap();
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let request = json_document(&path);
        assert_eq!(request["receipt"]["status"], "done", "{request}");
        for row in [&request["receipt"], &request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "the planned row stood beside the real one: {row}"
            );
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "journal-1"]),
                "{row}"
            );
        }
        assert_retirement_warnings(&request["receipt"], "old-1, journal-1", "(journal-1)");
        let state = json_document(&directory.join("state.json"));
        assert_eq!(
            state["actions"][0]["retired_switch_journals"],
            json!([real_row]),
            "{state}"
        );
        assert!(!journal.exists());
        assert_eq!(fs::read(&quarantine).unwrap(), journal_bytes);
    }

    #[test]
    fn an_empty_loser_alone_writes_driver_progress_and_a_dry_run_moves_nothing() {
        // The empty set isn't a weaker version of the test above
        // (#3437 loser retirement). A retirement with no ids left is
        // the only shape that reaches the new clauses in
        // `write_action_custody` and `save_planned_custody`, where
        // the retirement alone has to make both writes happen, and a
        // dry queued action beside it should receipt the planned row
        // while leaving the registry byte for byte as it was.
        fn registry_files(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            fn walk(
                root: &Path,
                directory: &Path,
                files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
            ) {
                for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(root, &path, files);
                    } else if path.is_file() {
                        files.insert(
                            path.strip_prefix(root).unwrap().to_owned(),
                            fs::read(&path).unwrap(),
                        );
                    }
                }
            }
            let mut files = std::collections::BTreeMap::new();
            walk(root, root, &mut files);
            files
        }
        let (fixture, _old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &[]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(&registry, "older-generation", &journal_bytes, &[], true);
        let real_row =
            expected_retirement(&registry, "older-generation", &journal_bytes, &[], false);
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);

        // The dry run first, on the same lane the real one then
        // revives.
        let path = queued_revive(&directory, &mut record, "revive-dry", true);
        effects.request = Some(path.clone());
        let before = registry_files(&registry);
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        assert_eq!(registry_files(&registry), before, "a dry run moved a file");
        assert!(
            effects.at_act.is_empty() && effects.outcomes.is_empty(),
            "a dry run ran an effect"
        );
        assert_eq!(effects.plans.len(), 1, "{:?}", effects.plans);
        assert!(
            effects.plans[0].unrestored.is_empty(),
            "{:?}",
            effects.plans
        );
        assert_eq!(
            serde_json::to_value(&effects.plans[0].retired).unwrap(),
            json!([dry_row.clone()])
        );
        let request = json_document(&path);
        assert_eq!(request["receipt"]["status"], "done", "{request}");
        assert_eq!(
            request["receipt"]["detail"], "dry run: validated, no effect run",
            "{request}"
        );
        for row in [&request["receipt"], &request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
            assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        }
        let warnings = request["receipt"]["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{request}");
        assert!(
            warnings[0]
                .as_str()
                .unwrap()
                .contains("a real run would retire"),
            "{request}"
        );
        assert!(
            warnings[0].as_str().unwrap().contains("(none)"),
            "{request}"
        );

        // The real run: progress before the effect on the retirement
        // alone, and a receipt whose row holds no prompts.
        let path = queued_revive(&directory, &mut record, "revive-empty", false);
        effects.request = Some(path.clone());
        effects.watched = vec![journal.clone(), quarantine.clone()];
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        assert_eq!(effects.at_act.len(), 1);
        let (state, request, watched) = &effects.at_act[0];
        assert_eq!(watched, &[true, false]);
        let row = state["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["request_id"] == "revive-empty")
            .unwrap();
        for row in [row, request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "a retirement alone didn't write progress: {row}"
            );
            assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        }
        assert_eq!(effects.outcomes.len(), 1, "{:?}", effects.outcomes);
        assert_eq!(
            serde_json::to_value(&effects.outcomes[0].retired_switch_journals).unwrap(),
            json!([real_row.clone()]),
            "{:?}",
            effects.outcomes[0]
        );
        assert!(effects.outcomes[0].orphan_custody_unrestored.is_empty());
        assert!(
            effects.at_consume.is_empty(),
            "an empty set still consumed a carry"
        );
        let request = json_document(&path);
        assert_eq!(request["receipt"]["status"], "done", "{request}");
        for row in [&request["receipt"], &request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "{row}"
            );
            assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        }
        assert_eq!(
            request["receipt"]["retired_switch_journals"][0]["unrestored"],
            json!([])
        );
        let warnings = request["receipt"]["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{request}");
        assert!(
            warnings[0]
                .as_str()
                .unwrap()
                .starts_with("superseded switch journal retirement: retired "),
            "{request}"
        );
        assert!(!journal.exists());
        assert_eq!(fs::read(&quarantine).unwrap(), journal_bytes);
        let state = json_document(&directory.join("state.json"));
        let row = state["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["request_id"] == "revive-empty")
            .unwrap();
        assert_eq!(row["retired_switch_journals"], json!([real_row]), "{row}");
        assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        assert!(
            !state.to_string().contains("older-generation")
                && !request.to_string().contains("older-generation"),
            "a raw token reached disk"
        );
    }

    /// No dry-run row and no plan's sentence anywhere in `row`,
    /// nested receipt included, with the outcome flag standing
    /// where `row` is a document that carries one.
    fn assert_answered_without_a_plan(row: &Value) {
        assert_eq!(row["retirement_outcome_known"], true, "{row}");
        let text = row.to_string();
        assert!(
            !text.contains("would retire") && !text.contains("\"dry_run\":true"),
            "a planned retirement stood past its outcome: {row}"
        );
    }

    #[test]
    fn a_loser_another_route_retired_leaves_no_plan_in_the_reruns_receipt() {
        // #3437 loser retirement, third review blocker 3, the
        // switch-rerun sequence through production effects. The
        // plan judges an empty loser and saves the dry row, the
        // driver dies inside the effect, and another route retires
        // that loser while it's down. Recovery requeues the action
        // intact and the second plan finds nothing, so identity
        // merging had nothing to clear the plan with and the
        // receipt promised a retirement of a file already gone.
        // An empty loser is the hard shape on purpose: the entry
        // stood only on its plan, with no ids for any merge to key
        // on, and the clearing has to reach state and the request
        // file even though every custody list ends up empty.
        let (fixture, _old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &[]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(&registry, "older-generation", &journal_bytes, &[], true);
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-gone", false);
        effects.request = Some(path.clone());
        effects.kill_in_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut effects, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert!(effects.outcomes.is_empty());
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        for row in [&state["actions"][0], &request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
            assert!(row.get("retirement_outcome_known").is_none(), "{row}");
        }
        assert!(journal.is_file() && !quarantine.exists());

        // Another route really retires it while the driver is down.
        fixture
            .manager()
            .revive("lane", false, None, Duration::from_secs(30))
            .unwrap();
        assert!(!journal.exists(), "the other route didn't retire it");
        assert_eq!(fs::read(&quarantine).unwrap(), journal_bytes);

        // Recovery from disk alone requeues the action with its
        // plan intact, since no outcome has answered for it yet.
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut effects, 100.0).unwrap();
        let requeued = stored_action(&record, "revive-gone");
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(
            serde_json::to_value(&requeued.retired_switch_journals).unwrap(),
            json!([dry_row.clone()]),
            "{requeued:?}"
        );
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();

        // The second plan really did find nothing, and its clearing
        // was already durable in both documents at the effect's
        // entry, before the outcome could take the credit.
        assert_eq!(effects.plans.len(), 2, "{:?}", effects.plans);
        assert!(
            effects.plans[1].retired.is_empty() && effects.plans[1].unrestored.is_empty(),
            "{:?}",
            effects.plans[1]
        );
        assert_eq!(effects.at_act.len(), 2);
        let (state, request, _watched) = &effects.at_act[1];
        for row in [&state["actions"][0], request] {
            assert!(
                row.get("retired_switch_journals").is_none(),
                "the new plan kept the old one's row: {row}"
            );
        }
        assert_eq!(effects.outcomes.len(), 1, "{:?}", effects.outcomes);
        assert!(
            effects.outcomes[0].retired_switch_journals.is_empty(),
            "{:?}",
            effects.outcomes[0]
        );

        // Every durable document answers with the outcome flag and
        // no retirement at all. The entry itself stands — it's a
        // real request with a real finish — holding nothing the
        // plan invented.
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        let printed = printed_record(&record);
        assert_eq!(request["receipt"]["status"], record.actions[0].status);
        for row in [
            &state["actions"][0],
            &request,
            &request["receipt"],
            &printed["actions"][0],
        ] {
            assert_answered_without_a_plan(row);
            assert!(row.get("retired_switch_journals").is_none(), "{row}");
            assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        }
        assert!(request["receipt"].get("warnings").is_none(), "{request}");

        // Stale progress can't hand the plan back, even where the
        // receipt holds the only copy of the flag: a progress write
        // that failed, or an older writer, leaves exactly this file,
        // and a marker-only reconcile reads it alone.
        let mut stale = request.clone();
        stale["retired_switch_journals"] = json!([dry_row]);
        stale
            .as_object_mut()
            .unwrap()
            .remove("retirement_outcome_known");
        fs::write(&path, serde_json::to_string_pretty(&stale).unwrap()).unwrap();
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let restored = &lost.actions[0];
        assert!(restored.retirement_outcome_known, "{restored:?}");
        assert!(restored.retired_switch_journals.is_empty(), "{restored:?}");
        assert!(restored.warnings.is_empty(), "{restored:?}");
    }

    #[test]
    fn custody_landing_between_the_plan_and_the_effect_takes_the_plan_with_it() {
        // #3437 loser retirement, third review blocker 3, the
        // worse half. Queue custody lands beside the loser after
        // the plan is durable, so the real revive fences the lane
        // and proves it mustn't make that retirement. Its error
        // still returns a structured outcome — production maps the
        // status to `unknown`, which is no reason to treat the lane
        // as unanswered — and no document may go on promising the
        // retirement the outcome refused.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-fenced", false);
        effects.request = Some(path.clone());
        let custody = registry.join(".restarts/custody/older-generation.json");
        let arrived = custody.clone();
        effects.before_act = Some(Box::new(move || {
            crate::agent::create_private_directory(
                arrived.parent().unwrap(),
                "test custody",
                false,
                false,
            )
            .unwrap();
            crate::agent::atomic_json(&arrived, &json!({"prompts": []})).unwrap();
        }));
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();

        // The plan really stood in both documents before the
        // custody landed, and the effect really refused it.
        let (state, request, _watched) = &effects.at_act[0];
        for row in [&state["actions"][0], request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
        }
        assert_eq!(effects.outcomes.len(), 1, "{:?}", effects.outcomes);
        assert_eq!(effects.outcomes[0].status, "unknown");
        assert_eq!(effects.outcomes[0].detail, "revive outcome unknown");
        assert!(effects.outcomes[0].retired_switch_journals.is_empty());
        assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
        assert!(custody.is_file() && !quarantine.exists());

        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        assert_eq!(request["receipt"]["status"], "unknown", "{request}");
        for row in [&state["actions"][0], &request, &request["receipt"]] {
            assert_answered_without_a_plan(row);
            assert!(row.get("retired_switch_journals").is_none(), "{row}");
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "journal-1"]),
                "dropping the plan took the custody ids with it: {row}"
            );
        }
        let warnings = request["receipt"]["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{request}");
        assert!(
            warnings[0]
                .as_str()
                .unwrap()
                .contains("except old-1, journal-1"),
            "{request}"
        );

        // A stale state entry quoting the plan can't revive it at
        // load, where the bound file's flag merges first.
        let mut stale = state.clone();
        stale["actions"][0]["retired_switch_journals"] = json!([dry_row]);
        stale["actions"][0]
            .as_object_mut()
            .unwrap()
            .remove("retirement_outcome_known");
        fs::write(
            directory.join("state.json"),
            serde_json::to_string_pretty(&stale).unwrap(),
        )
        .unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert!(loaded.actions[0].retirement_outcome_known, "{loaded:?}");
        assert!(loaded.actions[0].retired_switch_journals.is_empty());
        assert!(
            !loaded.actions[0]
                .warnings
                .join("\n")
                .contains("would retire"),
            "{loaded:?}"
        );
    }

    #[test]
    fn a_journal_recreated_under_another_digest_leaves_only_the_real_row() {
        // #3437 loser retirement, third review blocker 3. The
        // journal the plan judged is recreated with different
        // bytes before the effect, so the revive retires a file the
        // plan never saw. Identity merging keyed on the digest
        // left the dry row standing beside the real one, in the
        // receipt and in both documents behind it.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let dry_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-recreated", false);
        effects.request = Some(path.clone());
        let recreated = journal.clone();
        effects.before_act = Some(Box::new(move || {
            let mut document = json_document(&recreated);
            document["orphan_custody_unrestored"] = json!(["journal-2"]);
            crate::agent::atomic_json(&recreated, &document).unwrap();
        }));
        run_queued_action(&directory, &mut record, &mut effects, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();

        let (state, request, _watched) = &effects.at_act[0];
        for row in [&state["actions"][0], request] {
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
        }
        // The one file in quarantine is the recreated journal, and
        // the expected row comes from its bytes rather than from
        // anything the driver reported.
        let retired = registry.join(".restarts/custody/retired");
        let quarantined: Vec<PathBuf> = fs::read_dir(&retired)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert_eq!(quarantined.len(), 1, "{quarantined:?}");
        let recreated_bytes = fs::read(&quarantined[0]).unwrap();
        assert_ne!(recreated_bytes, journal_bytes);
        let real_row = expected_retirement(
            &registry,
            "older-generation",
            &recreated_bytes,
            &["journal-2"],
            false,
        );
        assert_eq!(effects.outcomes.len(), 1, "{:?}", effects.outcomes);
        assert_eq!(
            serde_json::to_value(&effects.outcomes[0].retired_switch_journals).unwrap(),
            json!([real_row.clone()]),
            "{:?}",
            effects.outcomes[0]
        );
        // Already at consumption, before any receipt: the outcome
        // save and its progress hold the real row alone.
        assert_eq!(effects.at_consume.len(), 1, "{:?}", effects.at_consume);
        let (_report, state, request, _watched) = &effects.at_consume[0];
        for row in [&state["actions"][0], request] {
            assert_answered_without_a_plan(row);
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "{row}"
            );
        }
        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        for row in [&state["actions"][0], &request, &request["receipt"]] {
            assert_answered_without_a_plan(row);
            assert_eq!(
                row["retired_switch_journals"],
                json!([real_row.clone()]),
                "the dry row stood beside the real one: {row}"
            );
        }
        assert!(!journal.exists());
    }

    #[test]
    fn an_unknown_outcome_keeps_its_plan_as_a_plan_and_nothing_more() {
        // The deliberate half of third review blocker 3. A driver
        // that dies inside the effect returns no outcome, so the
        // dry progress is the only record that a judged loser stood
        // there, and dropping it would make the receipt silent
        // about custody the driver really read. It survives as a
        // plan and nothing more: the closure that receipts this
        // action as unknown plans again first, so the row is the
        // freshest judgement available, it's marked dry, and its
        // sentence claims only what a real run would do.
        let (fixture, old_token) = dead_driver_fixture();
        let registry = fixture.root.join("registry");
        crate::subagents::tests::unrestored_carry(&registry, "lane", &old_token, &["old-1"]);
        let journal = loser_journal_for(&fixture, "lane", "older-generation", &["journal-1"]);
        let journal_bytes = fs::read(&journal).unwrap();
        let quarantine = quarantine_at(&registry, "older-generation", &journal_bytes);
        let dry_row = expected_retirement(
            &registry,
            "older-generation",
            &journal_bytes,
            &["journal-1"],
            true,
        );
        let directory = prepare_driver_dir(&registry, Some(&fixture.root.join("state"))).unwrap();
        let mut record = verify_record(&directory, &registry);
        let host = FakeHost::new(100.0);
        let mut effects = real_revive_effects(&fixture, &host, &directory);
        let path = queued_revive(&directory, &mut record, "revive-unknown", false);
        effects.request = Some(path.clone());
        effects.kill_in_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut effects, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert!(effects.outcomes.is_empty());

        // Expired while running, so recovery can't requeue it and
        // closes it unknown with a fresh plan saved first.
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut effects, 1901.0).unwrap();
        save_record(&directory, &mut record, 1901.0).unwrap();
        assert_eq!(effects.plans.len(), 2, "the closure didn't replan");
        assert!(effects.outcomes.is_empty(), "an effect ran in recovery");

        let state = json_document(&directory.join("state.json"));
        let request = json_document(&path);
        assert_eq!(request["receipt"]["status"], "unknown", "{request}");
        assert_eq!(
            request["receipt"]["detail"], "expired while running",
            "{request}"
        );
        for row in [&state["actions"][0], &request, &request["receipt"]] {
            assert!(
                row.get("retirement_outcome_known").is_none(),
                "no outcome landed, so no flag may claim one: {row}"
            );
            assert_eq!(
                row["retired_switch_journals"],
                json!([dry_row.clone()]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "journal-1"]),
                "{row}"
            );
        }
        let warning = request["receipt"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .find(|warning| warning.starts_with("superseded switch journal retirement:"))
            .expect("the plan's sentence");
        assert!(warning.contains("a real run would retire"), "{warning}");
        for past_tense in ["no longer pins", "stays readable", "now in the carry"] {
            assert!(
                !warning.contains(past_tense),
                "a plan claimed {past_tense:?}: {warning}"
            );
        }
        assert_eq!(fs::read(&journal).unwrap(), journal_bytes);
        assert!(!quarantine.exists());
    }

    #[test]
    fn a_team_revive_receipt_keeps_planned_custody_through_errors_and_crashes() {
        // #3437 review. The driver mapped every revive error to an
        // empty `unknown` outcome, it called every dry run `done`
        // whatever the plan said, and the revive consumed the carry
        // inside the effect while a post-plan prompt existed in its
        // result alone and the outcome save hadn't run yet. A driver
        // that died in any of those windows left recovery to requeue
        // the revive beside a live lane, and the receipt that rerun
        // wrote came out empty or wrong. The core saves the plan and
        // the outcome in state and in the request file now, and it
        // consumes only after the outcome save lands; the production
        // plan and revive themselves are pinned in the test above.
        let root = temp_root("custody-crashes");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        let saved_action = |directory: &Path, request_id: &str| -> Value {
            let state: Value =
                serde_json::from_str(&fs::read_to_string(directory.join("state.json")).unwrap())
                    .unwrap();
            state["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|action| action["request_id"] == request_id)
                .unwrap()
                .clone()
        };
        let receipt = |path: &Path| -> Value {
            let doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            doc["receipt"].clone()
        };

        // A revive error whose own reading held a prompt the plan
        // hadn't seen: the closed unknown detail stands, and the
        // receipt names the union rather than either half. Scripting
        // only `old-2` on the error is what pins that, since a
        // receipt built from the outcome alone would lose `old-1`
        // and one built from the plan alone would lose `old-2`.
        let path = queued_revive(&directory, &mut record, "revive-error", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-2".to_owned()],
            ..unknown_revive()
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["detail"], "revive outcome unknown", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-1", "old-2"]),
            "{row}"
        );
        assert!(
            row["warnings"].to_string().contains("except old-1, old-2"),
            "{row}"
        );
        assert!(
            fake.consumed_custody.is_empty(),
            "an error consumed custody"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // A dry run names the plan's set and runs no effect.
        let path = queued_revive(&directory, &mut record, "revive-dry", true);
        fake.planned_custody.push_back(vec!["old-3".to_owned()]);
        let acted = fake.acted.len();
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(fake.acted.len(), acted, "a dry run ran the revive");
        let row = receipt(&path);
        assert_eq!(row["status"], "done", "{row}");
        assert_eq!(row["exit_code"], 0, "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-3"]), "{row}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // A blocked plan hadn't validated anything, so its dry run
        // refuses at exit 1 with a closed detail, still naming what
        // the plan held and still running no effect.
        let path = queued_revive(&directory, &mut record, "revive-dry-blocked", true);
        fake.planned_custody.push_back(vec!["old-4".to_owned()]);
        fake.planned_blocked.push_back(true);
        let acted = fake.acted.len();
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(fake.acted.len(), acted, "a blocked dry run ran the revive");
        let row = receipt(&path);
        assert_eq!(row["status"], "refused", "{row}");
        assert_eq!(
            row["detail"], "dry run: the revive plan is blocked",
            "{row}"
        );
        assert_eq!(row["exit_code"], 1, "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-4"]), "{row}");
        assert!(
            row["warnings"].to_string().contains("except old-4"),
            "{row}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // The same verdict doesn't stop a real revive, which makes
        // its own refusal: the effect runs and its outcome stands.
        let path = queued_revive(&directory, &mut record, "revive-blocked-real", false);
        fake.planned_custody.push_back(vec!["old-5".to_owned()]);
        fake.planned_blocked.push_back(true);
        fake.act_outcomes.push_back(unknown_revive());
        let acted = fake.acted.len();
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(fake.acted.len(), acted + 1, "a real revive didn't run");
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-5"]), "{row}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Killed inside the revive itself, its drain included. Only
        // the state the driver saved before the effect remains, so
        // that's where this run resumes from: recovery requeues the
        // revive, the second revive finds a live lane and answers
        // unknown with no set of its own, and the receipt still
        // names what the first plan held.
        let path = queued_revive(&directory, &mut record, "revive-killed", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.kill_in_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        let row = saved_action(&directory, "revive-killed");
        assert_eq!(row["status"], "running", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
        assert!(receipt(&path).is_null(), "a killed driver wrote a receipt");
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let requeued = record
            .actions
            .iter()
            .find(|action| action.request_id == "revive-killed")
            .unwrap();
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(requeued.orphan_custody_unrestored, ["old-1"]);
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Killed in the verify-after, after a revive whose own
        // reading held a settle the plan hadn't seen. The outcome
        // was saved before the manifest ran, so the rerun's receipt
        // names the whole set rather than the plan's half. The plan
        // also holds `old-0` alone, which is what tells the report
        // the core consumes apart from the action's union: a planned
        // prompt somebody else consumed and a settle then re-added
        // shouldn't leave on this receipt's authority.
        let path = queued_revive(&directory, &mut record, "revive-verify-killed", false);
        fake.planned_custody
            .push_back(vec!["old-0".to_owned(), "old-1".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-1".to_owned(), "old-2".to_owned()],
            custody_report: Some(custody_report(&["old-1", "old-2"])),
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.kill_after_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        // What consumption itself saw, at the moment the core called
        // it: the whole union already durable in state and as
        // progress in the request file, the action still running,
        // and no receipt yet. The old code consumed inside the
        // effect, where `old-2` existed in the result alone.
        assert_eq!(
            fake.consumed_custody.len(),
            1,
            "{:?}",
            fake.consumed_custody
        );
        let (report, state, request) = &fake.consumed_custody[0];
        assert_eq!(report, &custody_report(&["old-1", "old-2"]), "{report:?}");
        let row = state["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["request_id"] == "revive-verify-killed")
            .unwrap();
        assert_eq!(row["status"], "running", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-0", "old-1", "old-2"]),
            "{row}"
        );
        assert_eq!(
            request["orphan_custody_unrestored"],
            json!(["old-0", "old-1", "old-2"]),
            "{request}"
        );
        assert!(request.get("receipt").is_none(), "{request}");
        assert!(
            !state.to_string().contains("published-token")
                && !request.to_string().contains("published-token"),
            "the deferred report's token reached disk"
        );
        let row = saved_action(&directory, "revive-verify-killed");
        assert_eq!(row["status"], "running", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-0", "old-1", "old-2"]),
            "{row}"
        );
        assert!(
            row["warnings"]
                .to_string()
                .contains("except old-0, old-1, old-2"),
            "{row}"
        );
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-0", "old-1", "old-2"]),
            "{row}"
        );
        assert!(
            row["warnings"]
                .to_string()
                .contains("except old-0, old-1, old-2"),
            "{row}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // The sharpest version of the same window: the outcome save
        // itself fails. The effect replaces `state.json` with a
        // directory, so the atomic rename can't land, and
        // consumption must never run at all. State is saved first
        // now, so the request file still holds only the plan's half;
        // the standing carry is what keeps the post-plan prompt
        // reportable by a later operation, which is the safe side of
        // a save that never landed.
        let path = queued_revive(&directory, &mut record, "revive-save-failed", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-1".to_owned(), "old-2".to_owned()],
            custody_report: Some(custody_report(&["old-1", "old-2"])),
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.break_state_in_act = true;
        let consumed = fake.consumed_custody.len();
        assert!(
            run_queued_action(&directory, &mut record, &mut fake, 100.0).is_err(),
            "the outcome save didn't fail"
        );
        assert_eq!(
            fake.consumed_custody.len(),
            consumed,
            "consumption ran past a failed save"
        );
        let request: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            request["orphan_custody_unrestored"],
            json!(["old-1"]),
            "progress ran ahead of the state save: {request}"
        );
        assert!(request.get("receipt").is_none(), "{request}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_rerun_never_consumes_a_retracted_id_a_settle_reused() {
        // #3437 review. Prompt ids aren't generation-unique, so a
        // retraction a first attempt saved can outlive the prompt it
        // was about: the driver dies in the verify-after, a settle
        // puts a genuinely new prompt under the dead candidate's id,
        // and the rerun strict-reads it. The merge rightly keeps that
        // id out of the saved action, which used to leave consumption
        // spending the outcome's whole report anyway — a prompt no
        // saved document ever named, gone on this receipt's
        // authority. The report gets trimmed to the action's names at
        // consumption time, and trimming only ever takes away: the
        // action also names `old-1`, which the rerun's report doesn't,
        // and it doesn't leave a second time below.
        let root = temp_root("custody-reused-id");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();

        let path = queued_revive(&directory, &mut record, "revive-reused", false);
        fake.planned_custody
            .push_back(vec!["old-1".to_owned(), "candidate-9".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-1".to_owned()],
            orphan_custody_retracted: vec!["candidate-9".to_owned()],
            custody_report: Some(custody_report(&["old-1"])),
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.kill_after_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert_eq!(
            fake.consumed_custody.len(),
            1,
            "{:?}",
            fake.consumed_custody
        );
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let requeued = stored_action(&record, "revive-reused");
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(requeued.orphan_custody_unrestored, ["old-1"]);
        assert_eq!(requeued.orphan_custody_retracted, ["candidate-9"]);

        // Between the attempts a settle reused `candidate-9`, so
        // both the rerun's plan and its strict reading name it beside
        // a prompt nobody had seen before.
        fake.planned_custody
            .push_back(vec!["candidate-9".to_owned(), "old-2".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["candidate-9".to_owned(), "old-2".to_owned()],
            custody_report: Some(custody_report(&["candidate-9", "old-2"])),
            ..done_outcome("revive completed")
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.consumed_custody.len(),
            2,
            "{:?}",
            fake.consumed_custody
        );
        let (report, state, request) = &fake.consumed_custody[1];
        assert_eq!(
            report,
            &custody_report(&["old-2"]),
            "consumption spent an id the saved action refused to name: {report:?}"
        );
        for document in [state, request] {
            let row = if document.get("actions").is_some() {
                document["actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|action| action["request_id"] == "revive-reused")
                    .unwrap()
            } else {
                document
            };
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "old-2"]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_retracted"],
                json!(["candidate-9"]),
                "{row}"
            );
        }
        let document = json_document(&path);
        let receipt = &document["receipt"];
        assert_eq!(receipt["status"], "done", "{receipt}");
        assert_eq!(
            receipt["orphan_custody_unrestored"],
            json!(["old-1", "old-2"]),
            "{receipt}"
        );
        assert!(
            receipt["warnings"]
                .to_string()
                .contains("except old-1, old-2"),
            "{receipt}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // And where the reused id is all the rerun reports, there's
        // nothing left to consume at all.
        let path = queued_revive(&directory, &mut record, "revive-reused-only", false);
        fake.planned_custody
            .push_back(vec!["candidate-7".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_retracted: vec!["candidate-7".to_owned()],
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.kill_after_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        let mut record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        fake.planned_custody
            .push_back(vec!["candidate-7".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["candidate-7".to_owned()],
            custody_report: Some(custody_report(&["candidate-7"])),
            ..done_outcome("revive completed")
        });
        let consumed = fake.consumed_custody.len();
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.consumed_custody.len(),
            consumed,
            "a report the saved action names nothing of still consumed"
        );
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "done", "{document}");
        assert!(
            document["receipt"]
                .get("orphan_custody_unrestored")
                .is_none(),
            "{document}"
        );
        assert_eq!(
            document["receipt"]["orphan_custody_retracted"],
            json!(["candidate-7"]),
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn early_finishes_name_the_carry_and_a_progress_failure_doesnt_wedge_the_driver() {
        // #3437 review, second pass. A manifest that couldn't be
        // built and a validation refusal both finished before any
        // plan had run, so a revive beside a standing carry wrote a
        // bare receipt; and the custody progress write could fail the
        // whole action, which meant an unwritable `actions/` beside
        // a writable `state.json` stopped the revive running, or
        // threw away an outcome state could have held. The early
        // finishes plan now, state is saved first, and progress is
        // best-effort. The terminal receipt stays fatal, so the
        // progress windows below make the ledger writable again
        // before it, while the last two let the receipt itself fail
        // and judge what state already holds.
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("custody-early-progress");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        let document = |path: &Path| -> Value {
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
        };
        let saved_action = |request_id: &str| -> Value {
            let state: Value =
                serde_json::from_str(&fs::read_to_string(directory.join("state.json")).unwrap())
                    .unwrap();
            state["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|action| action["request_id"] == request_id)
                .unwrap()
                .clone()
        };

        // No manifest at all. The refusal stands exactly as it was —
        // planning answers a set rather than a result, so it can't
        // mask it — and the receipt names the carry beside it.
        let path = queued_revive(&directory, &mut record, "revive-no-manifest", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.crash = Some("manifest");
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        let row = &doc["receipt"];
        assert_eq!(row["status"], "failed", "{row}");
        assert_eq!(row["detail"], "manifest unavailable", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
        assert!(
            row["warnings"].to_string().contains("except old-1"),
            "{row}"
        );
        assert!(fake.acted.is_empty(), "a manifest failure ran an effect");
        // Before this test's own save, which used to mask the
        // ordering: state on disk already names the set under the
        // still-running action, and the file's top-level progress
        // holds it too, so the receipt carried status alone.
        let saved = saved_action("revive-no-manifest");
        assert_eq!(saved["status"], "running", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{saved}"
        );
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-1"]), "{doc}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // A refusal the manifest decided, for a lane it doesn't want.
        let path = queued_revive(&directory, &mut record, "revive-refused", false);
        let mut manifest = Fake::fake_manifest(&record, true);
        manifest["desired"] = json!(["coord"]);
        fake.manifests.push_back(manifest);
        fake.planned_custody.push_back(vec!["old-2".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        let row = &doc["receipt"];
        assert_eq!(row["status"], "refused", "{row}");
        assert_eq!(row["detail"], "agent is not in the desired set", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-2"]), "{row}");
        assert!(fake.acted.is_empty(), "a refusal ran an effect");
        let saved = saved_action("revive-refused");
        assert_eq!(saved["status"], "running", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-2"]),
            "{saved}"
        );
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-2"]), "{doc}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Only a revive plans anything. A facts action that loses its
        // manifest leaves the scripted set untouched, which is what
        // tells a revive-only helper apart from one that asks every
        // action and trusts the effect to answer empty.
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "facts-no-manifest",
            &TeamAction::Facts,
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        let path = enqueue_action(&directory, &request).unwrap();
        reconcile_action_requests(&directory, &mut record);
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        fake.crash = Some("manifest");
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        let row = &doc["receipt"];
        assert_eq!(row["status"], "failed", "{row}");
        assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
        assert_eq!(fake.planned_custody.len(), 1, "a facts action planned");
        fake.planned_custody.clear();
        save_record(&directory, &mut record, 100.0).unwrap();

        // The ledger unwritable rather than unreadable, since the
        // helper already tolerates a request it can't read: the
        // request still reads, and only the atomic temporary beside
        // it can't be created. An account that writes anyway, as root
        // does, has no failed progress to judge.
        let actions = actions_dir(&directory);
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o500)).unwrap();
        let probe = fs::write(actions.join("probe"), "x");
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        if probe.is_ok() {
            let _ = fs::remove_file(actions.join("probe"));
            fs::remove_dir_all(&root).unwrap();
            return;
        }

        // Unwritable for the plan's progress, writable again inside
        // the effect. The old code propagated that write, so the
        // revive never ran at all; state had the set either way, and
        // the outcome's progress repairs the file afterwards.
        let path = queued_revive(&directory, &mut record, "revive-progress-before", false);
        fake.planned_custody.push_back(vec!["old-3".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-3".to_owned(), "old-4".to_owned()],
            custody_report: Some(custody_report(&["old-3", "old-4"])),
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.actions_modes_in_manifest = [Some(0o500), None].into_iter().collect();
        fake.actions_mode_in_act = Some(0o700);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(fake.acted.len(), 1, "the revive didn't run");
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "done", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-3", "old-4"]),
            "{doc}"
        );
        assert_eq!(
            doc["orphan_custody_unrestored"],
            json!(["old-3", "old-4"]),
            "{doc}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // Unwritable for the outcome's progress instead, writable
        // again in the verify-after. What consumption saw is the
        // proof: the whole union durable in state, the request file
        // still holding only the plan's half, and the carry consumed
        // anyway, because the state save is the only gate. The
        // ordinary case beside it, where progress does land before
        // consumption, is pinned in the crashes test above.
        let path = queued_revive(&directory, &mut record, "revive-progress-after", false);
        fake.planned_custody.push_back(vec!["old-5".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-5".to_owned(), "old-6".to_owned()],
            custody_report: Some(custody_report(&["old-5", "old-6"])),
            ..done_outcome("revive completed")
        });
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.actions_modes_in_manifest = [None, Some(0o700)].into_iter().collect();
        fake.actions_mode_in_act = Some(0o500);
        let consumed = fake.consumed_custody.len();
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.consumed_custody.len(),
            consumed + 1,
            "a progress failure kept the carry standing"
        );
        let (_, state, request) = fake.consumed_custody.last().unwrap();
        let row = state["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|action| action["request_id"] == "revive-progress-after")
            .unwrap();
        assert_eq!(row["status"], "running", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-5", "old-6"]),
            "{row}"
        );
        assert_eq!(
            request["orphan_custody_unrestored"],
            json!(["old-5"]),
            "the progress write wasn't the one that failed: {request}"
        );
        assert!(request.get("receipt").is_none(), "{request}");
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "done", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-5", "old-6"]),
            "{doc}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // The receipt itself failing, for both early finishes. The
        // plan makes the ledger unwritable on its way out, so the
        // progress can't land and the fatal receipt errors; the old
        // code propagated that error past the caller's state save,
        // and the planned set existed nowhere durable. State has to
        // name it under the still-running action, and recovery then
        // requeues the revive so its rerun receipt carries it.
        let path = queued_revive(&directory, &mut record, "revive-manifest-receipt", false);
        fake.planned_custody.push_back(vec!["old-7".to_owned()]);
        fake.crash = Some("manifest");
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.actions_mode_in_plan = Some(0o500);
        assert!(
            run_queued_action(&directory, &mut record, &mut fake, 100.0).is_err(),
            "the receipt write didn't fail"
        );
        let saved = saved_action("revive-manifest-receipt");
        assert_eq!(saved["status"], "running", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-7"]),
            "{saved}"
        );
        let doc = document(&path);
        assert!(doc.get("receipt").is_none(), "{doc}");
        assert!(doc.get("orphan_custody_unrestored").is_none(), "{doc}");
        assert!(
            action_running_marker_path(&directory, &record.incident, "revive-manifest-receipt")
                .exists(),
            "a failed receipt removed the marker"
        );
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let requeued = record
            .actions
            .iter()
            .find(|action| action.request_id == "revive-manifest-receipt")
            .unwrap();
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(
            requeued.orphan_custody_unrestored,
            ["old-7"],
            "{requeued:?}"
        );
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "unknown", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-7"]),
            "{doc}"
        );
        save_record(&directory, &mut record, 100.0).unwrap();

        // The same window inside a validation refusal.
        let path = queued_revive(&directory, &mut record, "revive-refused-receipt", false);
        let mut manifest = Fake::fake_manifest(&record, true);
        manifest["desired"] = json!(["coord"]);
        fake.manifests.push_back(manifest);
        fake.planned_custody.push_back(vec!["old-8".to_owned()]);
        fake.custody_paths = Some((directory.clone(), path.clone()));
        fake.actions_mode_in_plan = Some(0o500);
        assert!(
            run_queued_action(&directory, &mut record, &mut fake, 100.0).is_err(),
            "the receipt write didn't fail"
        );
        let saved = saved_action("revive-refused-receipt");
        assert_eq!(saved["status"], "running", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-8"]),
            "{saved}"
        );
        let doc = document(&path);
        assert!(doc.get("receipt").is_none(), "{doc}");
        assert!(
            action_running_marker_path(&directory, &record.incident, "revive-refused-receipt")
                .exists(),
            "a failed receipt removed the marker"
        );
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        record = load_record(&directory, &registry).unwrap().unwrap();
        reconcile_action_requests(&directory, &mut record);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let requeued = record
            .actions
            .iter()
            .find(|action| action.request_id == "revive-refused-receipt")
            .unwrap();
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(
            requeued.orphan_custody_unrestored,
            ["old-8"],
            "{requeued:?}"
        );
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-8"]),
            "{doc}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_action_snapshot_merges_state_with_the_request_ledger() {
        // #3437 review. The `team act` caller read `state.json`
        // alone and kept only a status string, so a driver that died
        // between its receipt and its state save left the caller
        // pending, and custody either document held reached nobody.
        // The CLI's decision around this lookup has its own test; the
        // lookup itself has to answer what reconcile would produce
        // without changing anything.
        let root = temp_root("custody-snapshot");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let snapshot = |record: Option<&DriverRecord>, request_id: &str, hash: &str| {
            action_snapshot(&directory, record, &incident, request_id, hash)
        };
        let progress = |action: &ActionRecord, ids: &[&str]| {
            let mut action = action.clone();
            action.orphan_custody_unrestored = ids.iter().map(|id| (*id).to_owned()).collect();
            write_action_custody(&directory, &action).unwrap();
        };
        let with = |action: ActionRecord| {
            let mut record = record.clone();
            record.actions = vec![action];
            record
        };

        // A fresh request with nothing else standing. Its file is
        // also the shape an older writer produced, since empty
        // progress adds no field, and that shape loads as empty.
        let (path, fresh_hash) = enqueue_revive(&directory, &record, "fresh", false, "proved");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("orphan_custody"), "{text}");
        assert!(
            read_action_request(&path)
                .unwrap()
                .orphan_custody_unrestored
                .is_empty(),
            "{text}"
        );
        let fresh = snapshot(Some(&record), "fresh", &fresh_hash).unwrap();
        assert_eq!(fresh.status, "queued", "{fresh:?}");
        assert_eq!(fresh.exit_code, None, "{fresh:?}");
        assert!(fresh.orphan_custody_unrestored.is_empty(), "{fresh:?}");
        assert_eq!(fresh.requester.proof, "claimed", "{fresh:?}");
        assert_eq!(snapshot(None, "fresh", &fresh_hash), Some(fresh.clone()));
        assert_eq!(snapshot(Some(&record), "never-queued", &fresh_hash), None);
        assert_eq!(snapshot(Some(&record), "../fresh", &fresh_hash), None);
        // Neither side naming the enqueued hash means no such
        // request, however the incident and id match.
        assert_eq!(snapshot(None, "fresh", &"0".repeat(64)), None);

        // No state entry at all beside a marker and progress, which
        // is what an older writer's state rewrite leaves behind. The
        // progress sits outside the request hash, so the file still
        // validates, and reading it doesn't remove the marker.
        let (_path, marker_hash) =
            enqueue_revive(&directory, &record, "marker-only", false, "proved");
        let marker = action_running_marker_path(&directory, &incident, "marker-only");
        fs::write(&marker, "marker-only\n").unwrap();
        let entry = snapshot(None, "marker-only", &marker_hash).unwrap();
        progress(&entry, &["old-1"]);
        let found = snapshot(None, "marker-only", &marker_hash).unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-1"], "{found:?}");
        assert!(found.warnings[0].contains("except old-1"), "{found:?}");
        assert_eq!(found.requester.proof, "claimed", "{found:?}");
        assert!(marker.exists(), "a snapshot removed the running marker");

        // An entry state still calls queued, whose custody comes
        // from the progress alone: the marker promotes it and the
        // prompts ride with it.
        let (_path, running_hash) =
            enqueue_revive(&directory, &record, "running-progress", false, "claimed");
        let entry = snapshot(None, "running-progress", &running_hash).unwrap();
        fs::write(
            action_running_marker_path(&directory, &incident, "running-progress"),
            "running-progress\n",
        )
        .unwrap();
        progress(&entry, &["old-2"]);
        let found = snapshot(Some(&with(entry)), "running-progress", &running_hash).unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-2"], "{found:?}");

        // A terminal receipt beside the running entry state never
        // caught up with. The receipt wins the status, and custody
        // unions from state, progress and receipt alike rather than
        // picking one of them.
        let (path, receipt_hash) =
            enqueue_revive(&directory, &record, "receipt-wins", false, "claimed");
        let mut entry = snapshot(None, "receipt-wins", &receipt_hash).unwrap();
        entry.status = "running".to_owned();
        merge_custody_into_action(&mut entry, &["state-1".to_owned()], &[], &[]);
        progress(&entry, &["progress-1"]);
        let mut finished = entry.clone();
        finished.status = "done".to_owned();
        finished.detail = "revive completed".to_owned();
        finished.verify_ok = Some(true);
        finished.finished_at = Some(101.0);
        finished.exit_code = Some(0);
        finished.orphan_custody_unrestored = Vec::new();
        merge_custody_into_action(&mut finished, &["receipt-1".to_owned()], &[], &[]);
        write_action_receipt(&directory, &finished).unwrap();
        let found = snapshot(Some(&with(entry.clone())), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.detail, "revive completed", "{found:?}");
        assert_eq!(found.exit_code, Some(0), "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"],
            "{found:?}"
        );
        assert!(
            found.warnings[0].contains("except state-1, progress-1, receipt-1"),
            "{found:?}"
        );

        // An `unknown` entry is the driver saying nobody can prove
        // whether the effect fired, and the receipt answers exactly
        // that, so a concrete one takes the status back.
        let mut inferred = entry.clone();
        inferred.status = "unknown".to_owned();
        inferred.detail = "epoch changed while running".to_owned();
        inferred.exit_code = Some(1);
        let found = snapshot(Some(&with(inferred)), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.detail, "revive completed", "{found:?}");
        assert_eq!(found.exit_code, Some(0), "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"],
            "{found:?}"
        );

        // A concrete entry stands, as it does in reconcile, though
        // the receipt's prompts still join the set.
        let mut terminal = entry.clone();
        terminal.status = "failed".to_owned();
        terminal.detail = "effect failed".to_owned();
        terminal.exit_code = Some(1);
        let found = snapshot(Some(&with(terminal)), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "failed", "{found:?}");
        assert_eq!(found.exit_code, Some(1), "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"],
            "{found:?}"
        );

        // A terminal entry that never recorded an exit recomputes
        // it from the status that stood, rather than reading as
        // pending. An inconsistent pair — state failed, the receipt
        // done at 0 — therefore reports the failure's own code,
        // since a failure at exit 0 is worse than either document
        // alone. The test below covers the same shapes with no
        // receipt standing beside them at all.
        let mut codeless = finished.clone();
        codeless.exit_code = None;
        let found = snapshot(Some(&with(codeless)), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.exit_code, Some(0), "{found:?}");
        let mut inconsistent = finished;
        inconsistent.status = "failed".to_owned();
        inconsistent.detail = "effect failed".to_owned();
        inconsistent.exit_code = None;
        let found = snapshot(Some(&with(inconsistent)), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "failed", "{found:?}");
        assert_eq!(found.exit_code, Some(1), "{found:?}");

        // The enqueued hash decides which request this is, in both
        // directions over one standing record. State holds a running
        // entry under another hash, while the terminal receipt on
        // disk is the genuine request; the snapshot used to take no
        // hash, so the merge guard left the state entry winning by
        // default. The genuine hash now answers from the file alone,
        // and the zeroed hash answers from state alone — both
        // directions in one place is what shows the hash deciding,
        // rather than a precedence rule.
        let mut mismatched = entry.clone();
        mismatched.action_sha256 = "0".repeat(64);
        let standing = with(mismatched.clone());
        let found = snapshot(Some(&standing), "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.detail, "revive completed", "{found:?}");
        assert_eq!(found.exit_code, Some(0), "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["progress-1", "receipt-1"],
            "{found:?}"
        );
        let found = snapshot(Some(&standing), "receipt-wins", &"0".repeat(64)).unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.exit_code, None, "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["state-1"], "{found:?}");

        // Reconcile compares hashes before it touches the running
        // marker (#3437 review). The merge guard already refused a
        // mismatched file's receipt, but reconcile deleted the marker
        // for that receipt first, so a queued entry whose effect may
        // have started could run again once the one check that stops
        // it was gone. A queued entry makes that visible: nothing
        // merges into it, the marker still stands beside it, and
        // the marker alone promotes it to running.
        let marker = action_running_marker_path(&directory, &incident, "receipt-wins");
        fs::write(&marker, "receipt-wins\n").unwrap();
        mismatched.status = "queued".to_owned();
        let mut standing = with(mismatched);
        reconcile_action_requests(&directory, &mut standing);
        assert!(
            marker.exists(),
            "a mismatched file's receipt deleted the running marker"
        );
        // A live same-id entry keeps the whole guard: the different
        // request doesn't fold beside it either, and it waits until
        // the old one finishes.
        assert_eq!(
            standing
                .actions
                .iter()
                .filter(|action| action.request_id == "receipt-wins")
                .count(),
            1,
            "{:?}",
            standing.actions
        );
        let found = standing
            .actions
            .iter()
            .find(|action| action.request_id == "receipt-wins")
            .unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.exit_code, None, "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["state-1"], "{found:?}");
        // The receipt still clears the marker wherever it does name
        // the request: beside a matching entry, and beside no entry
        // at all, where the file alone describes the action.
        let mut standing = with(entry);
        reconcile_action_requests(&directory, &mut standing);
        assert!(!marker.exists(), "a matching receipt kept the marker");
        let found = standing
            .actions
            .iter()
            .find(|action| action.request_id == "receipt-wins")
            .unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        fs::write(&marker, "receipt-wins\n").unwrap();
        let mut standing = record.clone();
        reconcile_action_requests(&directory, &mut standing);
        assert!(!marker.exists(), "a lone file's receipt kept the marker");
        let found = standing
            .actions
            .iter()
            .find(|action| action.request_id == "receipt-wins")
            .unwrap();
        assert_eq!(found.status, "done", "{found:?}");

        // An identical repeat of that terminal request: enqueue
        // finds the same file, and the snapshot the CLI takes before
        // any kick already holds the recorded receipt and its exit,
        // with no state entry needed.
        assert_eq!(
            enqueue_revive(&directory, &record, "receipt-wins", false, "claimed"),
            (path, receipt_hash.clone())
        );
        let found = snapshot(None, "receipt-wins", &receipt_hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.exit_code, Some(0), "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["progress-1", "receipt-1"],
            "{found:?}"
        );

        // An entry only state holds still answers, so an unreadable
        // request file can't turn a known action pending.
        let mut only = fresh;
        only.request_id = "state-only".to_owned();
        only.status = "running".to_owned();
        merge_custody_into_action(&mut only, &["old-3".to_owned()], &[], &[]);
        let found = snapshot(Some(&with(only)), "state-only", &fresh_hash).unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-3"], "{found:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_exit_code_comes_from_status_not_the_stored_field() {
        // #3437 review. The merge only repaired an exit when a
        // receipt stood beside the entry, the state-only snapshot
        // returned the entry verbatim, and recovery requeued without
        // clearing anything. A codeless terminal therefore read as
        // pending to a caller judging terminal by the code, while a
        // queued entry holding a stale 0 read as finished before it
        // ever ran. Production always derives the code from the
        // status, so every shape here has an exact answer with no
        // receipt standing anywhere.
        let root = temp_root("exit-invariant");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let (path, hash) = enqueue_revive(&directory, &record, "codes", false, "claimed");
        let base = action_snapshot(&directory, None, &incident, "codes", &hash).unwrap();
        let with = |action: ActionRecord| {
            let mut record = record.clone();
            record.actions = vec![action];
            record
        };
        let found = |action: ActionRecord| {
            action_snapshot(&directory, Some(&with(action)), &incident, "codes", &hash).unwrap()
        };
        let shape =
            |status: &str, detail: &str, verify_ok: Option<bool>, exit_code: Option<i32>| {
                let mut action = base.clone();
                action.status = status.to_owned();
                action.detail = detail.to_owned();
                action.verify_ok = verify_ok;
                action.exit_code = exit_code;
                action
            };

        // Beside a receipt-less file. The verify-failed `done`
        // asserts its status and detail beside the 75, since the
        // code alone doesn't separate a terminal report from a
        // pending one, and the wrong stored codes show this is a
        // recomputation rather than a plausibility check.
        for (action, status, detail, code) in [
            (
                shape("done", "revive completed", Some(true), None),
                "done",
                "revive completed",
                Some(0),
            ),
            (
                shape("done", "revive completed", Some(false), None),
                "done",
                "revive completed",
                Some(75),
            ),
            (
                shape("failed", "effect failed", None, None),
                "failed",
                "effect failed",
                Some(1),
            ),
            (
                shape("failed", "effect failed", None, Some(0)),
                "failed",
                "effect failed",
                Some(1),
            ),
            (
                shape("done", "revive completed", Some(true), Some(999)),
                "done",
                "revive completed",
                Some(0),
            ),
            (
                shape("refused", "expired request", None, None),
                "refused",
                "expired request",
                Some(1),
            ),
            (
                shape("unknown", "driver died", None, Some(0)),
                "unknown",
                "driver died",
                Some(1),
            ),
            (shape("queued", "", None, Some(0)), "queued", "", None),
            (shape("running", "", None, Some(0)), "running", "", None),
        ] {
            assert_eq!(terminal_exit(&action), code, "{action:?}");
            let found = found(action);
            assert_eq!(found.status, status, "{found:?}");
            assert_eq!(found.detail, detail, "{found:?}");
            assert_eq!(found.exit_code, code, "{found:?}");
        }

        // A marker promotes the queued shape and changes nothing
        // about the others; no live action carries a code either
        // way.
        let marker = action_running_marker_path(&directory, &incident, "codes");
        fs::write(&marker, "codes\n").unwrap();
        for action in [
            shape("queued", "", None, Some(0)),
            shape("running", "", None, Some(0)),
        ] {
            let found = found(action);
            assert_eq!(found.status, "running", "{found:?}");
            assert_eq!(found.exit_code, None, "{found:?}");
        }
        let found_done = found(shape("done", "revive completed", Some(false), None));
        assert_eq!(found_done.status, "done", "{found_done:?}");
        assert_eq!(found_done.exit_code, Some(75), "{found_done:?}");
        fs::remove_file(&marker).unwrap();

        // With the file deleted outright, so the state-only return
        // has to do the work itself.
        fs::remove_file(&path).unwrap();
        for (action, status, detail, code) in [
            (
                shape("done", "revive completed", Some(true), None),
                "done",
                "revive completed",
                Some(0),
            ),
            (
                shape("done", "revive completed", Some(false), None),
                "done",
                "revive completed",
                Some(75),
            ),
            (
                shape("failed", "effect failed", None, None),
                "failed",
                "effect failed",
                Some(1),
            ),
            (shape("queued", "", None, Some(0)), "queued", "", None),
            (shape("running", "", None, Some(0)), "running", "", None),
        ] {
            let found = found(action);
            assert_eq!(found.status, status, "{found:?}");
            assert_eq!(found.detail, detail, "{found:?}");
            assert_eq!(found.exit_code, code, "{found:?}");
        }

        // Recovery's requeue and reconcile's sweep over entries no
        // file names.
        let mut recovering = with(shape("running", "", None, Some(0)));
        recover_running_actions(&directory, &mut recovering, &mut Fake::default(), 100.0).unwrap();
        assert_eq!(recovering.actions[0].status, "queued");
        assert_eq!(recovering.actions[0].exit_code, None);
        let mut untouched = record.clone();
        let mut queued = shape("queued", "", None, Some(0));
        queued.request_id = "other".to_owned();
        untouched.actions = vec![shape("done", "revive completed", Some(false), None), queued];
        reconcile_action_requests(&directory, &mut untouched);
        assert_eq!(untouched.actions[0].exit_code, Some(75));
        assert_eq!(untouched.actions[1].exit_code, None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn writers_touch_only_their_own_request_and_receipts_are_judged_on_read() {
        // #3437 review. Both writers derived the canonical path from
        // the action and trusted whatever they found there, so a
        // filename holding another request's document took this
        // action's custody and receipt into it — and the receipt
        // writer then removed the marker for a request it hadn't
        // recorded, leaving the receipt invisible to any snapshot.
        // The reader didn't judge the receipt either, though it sits
        // outside the hash, so a `running` receipt at exit 0 read as
        // terminal and could clear the crash proof in reconcile.
        let root = temp_root("bound-writers");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let (path, hash) = enqueue_revive(&directory, &record, "bound", false, "claimed");
        let entry = action_snapshot(&directory, None, &incident, "bound", &hash).unwrap();
        let marker = action_running_marker_path(&directory, &incident, "bound");
        fs::write(&marker, "bound\n").unwrap();
        // Both writes, as the core makes them: custody progress,
        // then a terminal receipt.
        let attempt = |action: &ActionRecord| {
            let mut action = action.clone();
            merge_custody_into_action(&mut action, &["intruder".to_owned()], &[], &[]);
            write_action_custody(&directory, &action).unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.finished_at = Some(101.0);
            write_action_receipt(&directory, &action).unwrap();
        };

        // A different hash under the genuine incident and id.
        let mut other = entry.clone();
        other.action_sha256 = "0".repeat(64);
        let before = fs::read(&path).unwrap();
        attempt(&other);
        assert_eq!(fs::read(&path).unwrap(), before, "another hash wrote here");
        assert!(marker.exists(), "another hash removed the marker");

        // The canonical filename holding another id's document, then
        // another incident's. A valid self-hash means the hash moves
        // with them, which is exactly why the reader checks all
        // three rather than trusting the filename.
        let (other_id, _hash) = enqueue_revive(&directory, &record, "other-id", false, "claimed");
        for source in [other_id, {
            let foreign = new_action_request(
                "0123456789ab",
                record.epoch.clone(),
                "bound",
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            enqueue_action(&directory, &foreign).unwrap()
        }] {
            fs::copy(&source, &path).unwrap();
            let before = fs::read(&path).unwrap();
            attempt(&entry);
            assert_eq!(
                fs::read(&path).unwrap(),
                before,
                "a foreign document took the writes"
            );
            assert!(marker.exists(), "a foreign document cost the marker");
        }
        // The genuine request still writes, so the guard isn't just
        // refusing everything.
        fs::remove_file(&path).unwrap();
        enqueue_revive(&directory, &record, "bound", false, "claimed");
        attempt(&entry);
        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            doc["orphan_custody_unrestored"],
            json!(["intruder"]),
            "{doc}"
        );
        assert_eq!(doc["receipt"]["status"], "done", "{doc}");
        assert!(!marker.exists(), "the genuine receipt kept the marker");

        // Receipts hand-edited on disk, since the writer won't
        // produce these shapes. A nonterminal receipt is dropped
        // while the file and its progress stand, so the marker still
        // describes a running action after reconcile.
        let (path, hash) = enqueue_revive(&directory, &record, "running-receipt", false, "claimed");
        let mut entry =
            action_snapshot(&directory, None, &incident, "running-receipt", &hash).unwrap();
        merge_custody_into_action(&mut entry, &["old-1".to_owned()], &[], &[]);
        write_action_custody(&directory, &entry).unwrap();
        let marker = action_running_marker_path(&directory, &incident, "running-receipt");
        fs::write(&marker, "running-receipt\n").unwrap();
        let edit_receipt = |path: &Path, receipt: Value| {
            let mut doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            doc["receipt"] = receipt;
            fs::write(path, doc.to_string()).unwrap();
        };
        edit_receipt(
            &path,
            json!({"status": "running", "detail": "forged", "finished_at": 101.0, "exit_code": 0}),
        );
        let read = read_action_request(&path).unwrap();
        assert_eq!(read.receipt, None, "{read:?}");
        assert_eq!(read.orphan_custody_unrestored, ["old-1"], "{read:?}");
        let found = action_snapshot(&directory, None, &incident, "running-receipt", &hash).unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.exit_code, None, "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-1"], "{found:?}");
        let mut standing = record.clone();
        reconcile_action_requests(&directory, &mut standing);
        assert!(marker.exists(), "a running receipt cleared the marker");
        let found = standing
            .actions
            .iter()
            .find(|action| action.request_id == "running-receipt")
            .unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.exit_code, None, "{found:?}");

        // A terminal receipt stands, with its exit recomputed.
        // Dropping it over a bad code would be the dangerous
        // version, since its writer already removed the marker.
        let (path, hash) = enqueue_revive(&directory, &record, "bad-codes", false, "claimed");
        edit_receipt(
            &path,
            json!({"status": "failed", "detail": "effect failed", "finished_at": 101.0, "exit_code": 0}),
        );
        let found = action_snapshot(&directory, None, &incident, "bad-codes", &hash).unwrap();
        assert_eq!(found.status, "failed", "{found:?}");
        assert_eq!(found.exit_code, Some(1), "{found:?}");
        edit_receipt(
            &path,
            json!({
                "status": "done", "detail": "revive completed", "verify_ok": false,
                "finished_at": 101.0, "exit_code": 999
            }),
        );
        assert_eq!(
            read_action_request(&path)
                .unwrap()
                .receipt
                .unwrap()
                .exit_code,
            75
        );
        let found = action_snapshot(&directory, None, &incident, "bad-codes", &hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.detail, "revive completed", "{found:?}");
        assert_eq!(found.exit_code, Some(75), "{found:?}");
        // No code at all. The field used to be required, so this
        // receipt made the whole file unreadable before the
        // recomputation could help; the custody beside it shows the
        // file survived as a whole, not just its status.
        edit_receipt(
            &path,
            json!({
                "status": "done", "detail": "revive completed", "verify_ok": false,
                "finished_at": 101.0, "orphan_custody_unrestored": ["old-9"]
            }),
        );
        assert_eq!(
            read_action_request(&path)
                .unwrap()
                .receipt
                .unwrap()
                .exit_code,
            75
        );
        let found = action_snapshot(&directory, None, &incident, "bad-codes", &hash).unwrap();
        assert_eq!(found.status, "done", "{found:?}");
        assert_eq!(found.exit_code, Some(75), "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-9"], "{found:?}");

        // The incident gets the same shape check the request id
        // always had, even when the self-hash agrees with it.
        let mut bad = read_action_request(&path).unwrap();
        bad.incident = "ABCDEF012345".to_owned();
        bad.action_sha256 = action_sha256(
            &bad.incident,
            &bad.epoch,
            &bad.request_id,
            &bad.action,
            bad.dry_run,
            &bad.requester,
        );
        let bad_path = actions_dir(&directory).join("bad-incident.json");
        fs::write(&bad_path, serde_json::to_string(&bad).unwrap()).unwrap();
        assert_eq!(read_action_request(&bad_path), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reconcile_takes_canonical_files_and_a_terminal_entry_doesnt_swallow_a_new_request() {
        // #3437 review. Reconcile folded any `.json` naming this
        // incident, whatever it was called, so a receipt-bearing
        // copy could finish the canonical request and clear its
        // marker. It also found entries by incident and id alone:
        // once the old file was lost and a different request reused
        // the id, the old terminal entry kept the new one from ever
        // running, however honestly the snapshot reported it queued.
        let root = temp_root("canonical-and-reused");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();

        // A finished copy under another name, beside the canonical
        // queued file and its marker.
        let (path, _hash) = enqueue_revive(&directory, &record, "canonical", false, "claimed");
        let mut copy: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        copy["orphan_custody_unrestored"] = json!(["stray-1"]);
        copy["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "finished_at": 101.0, "exit_code": 0, "orphan_custody_unrestored": ["stray-1"]
        });
        fs::write(
            actions_dir(&directory).join("stray-copy.json"),
            copy.to_string(),
        )
        .unwrap();
        let marker = action_running_marker_path(&directory, &incident, "canonical");
        fs::write(&marker, "canonical\n").unwrap();
        let mut standing = record.clone();
        reconcile_action_requests(&directory, &mut standing);
        assert!(marker.exists(), "a stray copy's receipt cleared the marker");
        let found = standing
            .actions
            .iter()
            .find(|action| action.request_id == "canonical")
            .unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.exit_code, None, "{found:?}");
        assert!(found.orphan_custody_unrestored.is_empty(), "{found:?}");
        // The copy alone creates no action at all.
        fs::remove_file(&path).unwrap();
        let mut standing = record.clone();
        reconcile_action_requests(&directory, &mut standing);
        assert!(
            standing
                .actions
                .iter()
                .all(|action| action.request_id != "canonical"),
            "{:?}",
            standing.actions
        );
        assert!(marker.exists());
        fs::remove_file(&marker).unwrap();

        // A different request under a finished id, differing in its
        // requester so it can run for real rather than settle for a
        // dry run's receipt.
        let reuse = |record: &DriverRecord, request_id: &str| {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "other".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            let hash = request.action_sha256.clone();
            (enqueue_action(&directory, &request).unwrap(), hash)
        };
        let finish_in_state = |record: &mut DriverRecord, request_id: &str| {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == request_id)
                .unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.exit_code = None;
            merge_custody_into_action(action, &["old-1".to_owned()], &[], &[]);
            action.action_sha256.clone()
        };

        let path = queued_revive(&directory, &mut record, "reused", false);
        let old_hash = finish_in_state(&mut record, "reused");
        save_record(&directory, &mut record, 100.0).unwrap();
        fs::remove_file(&path).unwrap();
        let (path, new_hash) = reuse(&record, "reused");
        assert_ne!(old_hash, new_hash);
        reconcile_action_requests(&directory, &mut record);
        let same_id: Vec<&ActionRecord> = record
            .actions
            .iter()
            .filter(|action| action.request_id == "reused")
            .collect();
        assert_eq!(same_id.len(), 2, "both entries should stand: {same_id:?}");
        assert_eq!(same_id[0].status, "done", "{same_id:?}");
        assert_eq!(same_id[0].exit_code, Some(0), "{same_id:?}");
        assert_eq!(
            same_id[0].orphan_custody_unrestored,
            ["old-1"],
            "{same_id:?}"
        );
        assert_eq!(same_id[1].status, "queued", "{same_id:?}");
        assert_eq!(same_id[1].action_sha256, new_hash, "{same_id:?}");
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["new-1".to_owned()]);
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.acted,
            [TeamAction::Revive {
                agent: "lane".to_owned()
            }],
            "the new request never ran"
        );
        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["receipt"]["status"], "unknown", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["new-1"]),
            "{doc}"
        );
        // Each hash still answers for its own request alone.
        let old =
            action_snapshot(&directory, Some(&record), &incident, "reused", &old_hash).unwrap();
        assert_eq!(old.status, "done", "{old:?}");
        assert_eq!(old.exit_code, Some(0), "{old:?}");
        assert_eq!(old.orphan_custody_unrestored, ["old-1"], "{old:?}");
        let new =
            action_snapshot(&directory, Some(&record), &incident, "reused", &new_hash).unwrap();
        assert_eq!(new.status, "unknown", "{new:?}");
        assert_eq!(new.orphan_custody_unrestored, ["new-1"], "{new:?}");

        // A leftover marker stays keyed by incident and id, so the
        // new request beside it reads as running and goes through
        // ordinary recovery rather than running on a guess.
        let path = queued_revive(&directory, &mut record, "reused-marker", false);
        finish_in_state(&mut record, "reused-marker");
        fs::remove_file(&path).unwrap();
        let (_path, new_hash) = reuse(&record, "reused-marker");
        fs::write(
            action_running_marker_path(&directory, &incident, "reused-marker"),
            "reused-marker\n",
        )
        .unwrap();
        reconcile_action_requests(&directory, &mut record);
        let new = record
            .actions
            .iter()
            .find(|action| action.action_sha256 == new_hash)
            .unwrap();
        assert_eq!(new.status, "running", "{new:?}");
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let new = record
            .actions
            .iter()
            .find(|action| action.action_sha256 == new_hash)
            .unwrap();
        assert_eq!(new.status, "queued", "{new:?}");
        assert_eq!(new.exit_code, None, "{new:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn finishes_before_the_manifest_name_and_save_the_carry() {
        // #3437 review. Stale-epoch and expired finishes ran no plan
        // at all, and a marker already present had the same shape,
        // so each wrote a receipt naming only whatever the action
        // already carried though the lane's carry stood right there.
        // An invalid action is the one finish that still can't plan,
        // since there's no typed revive to plan with.
        let root = temp_root("custody-before-manifest");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let mut fake = Fake::default();
        let document = |path: &Path| -> Value {
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
        };
        let saved_action = |request_id: &str| -> Value {
            let state: Value =
                serde_json::from_str(&fs::read_to_string(directory.join("state.json")).unwrap())
                    .unwrap();
            state["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|action| action["request_id"] == request_id)
                .unwrap()
                .clone()
        };
        let stale_request = |request_id: &str, action: &TeamAction| {
            let request = new_action_request(
                &incident,
                epoch("boot-a", Some("invocation:m2")).as_json(),
                request_id,
                action,
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            enqueue_action(&directory, &request).unwrap()
        };
        let revive = TeamAction::Revive {
            agent: "lane".to_owned(),
        };

        // The manager moved under the same boot, so the request
        // shares the current incident and reaches the queue. It
        // finishes without `running` and without a marker, with the
        // set in state, progress and receipt alike.
        let path = stale_request("revive-stale", &revive);
        reconcile_action_requests(&directory, &mut record);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.planned_blocked.push_back(true);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "refused", "{doc}");
        assert_eq!(doc["receipt"]["detail"], "stale epoch", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{doc}"
        );
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-1"]), "{doc}");
        let saved = saved_action("revive-stale");
        assert_eq!(saved["status"], "queued", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{saved}"
        );
        assert!(
            !action_running_marker_path(&directory, &incident, "revive-stale").exists(),
            "a stale refusal created a marker"
        );
        assert!(fake.acted.is_empty(), "a stale refusal ran an effect");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Expiry, which no test covered anywhere: the queued revive
        // was asked for at 100 and the driver reaches it past 1900.
        let path = queued_revive(&directory, &mut record, "revive-expired", false);
        fake.planned_custody.push_back(vec!["old-2".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 1901.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "refused", "{doc}");
        assert_eq!(doc["receipt"]["detail"], "expired request", "{doc}");
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-2"]),
            "{doc}"
        );
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-2"]), "{doc}");
        let saved = saved_action("revive-expired");
        assert_eq!(saved["status"], "queued", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-2"]),
            "{saved}"
        );
        assert!(
            !action_running_marker_path(&directory, &incident, "revive-expired").exists(),
            "an expired refusal created a marker"
        );
        assert!(fake.acted.is_empty(), "an expired refusal ran an effect");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Only a revive plans, here as everywhere.
        let path = stale_request("facts-stale", &TeamAction::Facts);
        reconcile_action_requests(&directory, &mut record);
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["detail"], "stale epoch", "{doc}");
        assert!(
            doc["receipt"].get("orphan_custody_unrestored").is_none(),
            "{doc}"
        );
        assert_eq!(fake.planned_custody.len(), 1, "a facts action planned");
        fake.planned_custody.clear();
        save_record(&directory, &mut record, 100.0).unwrap();

        // A marker that appeared after reconcile, so the action is
        // still queued in state when the create-only open finds it.
        let path = queued_revive(&directory, &mut record, "revive-marker", false);
        let marker = action_running_marker_path(&directory, &incident, "revive-marker");
        fs::write(&marker, "revive-marker\n").unwrap();
        fake.planned_custody.push_back(vec!["old-3".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "unknown", "{doc}");
        assert_eq!(
            doc["receipt"]["detail"], "running marker already present",
            "{doc}"
        );
        assert_eq!(
            doc["receipt"]["orphan_custody_unrestored"],
            json!(["old-3"]),
            "{doc}"
        );
        assert_eq!(doc["orphan_custody_unrestored"], json!(["old-3"]), "{doc}");
        let saved = saved_action("revive-marker");
        assert_eq!(saved["status"], "running", "{saved}");
        assert_eq!(
            saved["orphan_custody_unrestored"],
            json!(["old-3"]),
            "{saved}"
        );
        assert!(!marker.exists(), "the receipt kept the marker it judged");
        assert!(fake.acted.is_empty());
        save_record(&directory, &mut record, 100.0).unwrap();

        // An invalid action can't plan, and the scripted set staying
        // put is what proves nobody asked.
        let path = queued_revive(&directory, &mut record, "revive-invalid", false);
        record
            .actions
            .iter_mut()
            .find(|action| action.request_id == "revive-invalid")
            .unwrap()
            .action = json!({"action": "bogus"});
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let doc = document(&path);
        assert_eq!(doc["receipt"]["status"], "refused", "{doc}");
        assert_eq!(doc["receipt"]["detail"], "invalid action", "{doc}");
        assert!(
            doc["receipt"].get("orphan_custody_unrestored").is_none(),
            "{doc}"
        );
        assert_eq!(fake.planned_custody.len(), 1, "an invalid action planned");
        assert!(
            !action_running_marker_path(&directory, &incident, "revive-invalid").exists(),
            "an invalid refusal created a marker"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_new_epoch_closeout_names_the_carry_before_it_prunes() {
        // The closeout had the early finishes' shape too, and it's
        // the one place the entry doesn't survive at all: the prune
        // leaves the request file as the only record, so its
        // progress and receipt have to name what the lane held.
        let root = temp_root("custody-new-epoch");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let queued_path = queued_revive(&directory, &mut record, "old-queued", false);
        let running_path = queued_revive(&directory, &mut record, "old-running", false);
        record
            .actions
            .iter_mut()
            .find(|action| action.request_id == "old-running")
            .unwrap()
            .status = "running".to_owned();
        let marker = action_running_marker_path(&directory, &record.incident, "old-running");
        fs::write(&marker, "old-running\n").unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        // An `--enqueue-only` revive from before the reboot, which
        // no driver ever reconciled: the file stands alone, state
        // holds no entry for it. Folding before the epoch
        // comparison is what lets the closeout plan it, receipt it
        // and prune it in the transition itself.
        let (unseen_path, _hash) =
            enqueue_revive(&directory, &record, "old-unseen", false, "claimed");
        assert!(
            record
                .actions
                .iter()
                .all(|action| action.request_id != "old-unseen"),
            "the unseen revive was already folded"
        );
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.planned_custody.push_back(vec!["old-2".to_owned()]);
        fake.planned_custody.push_back(vec!["old-3".to_owned()]);
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.boot_id, "boot-a", "{record:?}");
        assert!(
            record.actions.is_empty(),
            "the old entries weren't pruned: {record:?}"
        );
        assert!(fake.acted.is_empty(), "a dead epoch's action ran");
        for (path, status, detail, ids) in [
            (&queued_path, "refused", "stale epoch", "old-1"),
            (
                &running_path,
                "unknown",
                "epoch changed while running",
                "old-2",
            ),
            (&unseen_path, "refused", "stale epoch", "old-3"),
        ] {
            let doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(doc["receipt"]["status"], status, "{doc}");
            assert_eq!(doc["receipt"]["detail"], detail, "{doc}");
            assert_eq!(
                doc["receipt"]["orphan_custody_unrestored"],
                json!([ids]),
                "{doc}"
            );
            assert_eq!(doc["orphan_custody_unrestored"], json!([ids]), "{doc}");
        }
        assert!(!marker.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_marked_request_landing_mid_run_finishes_in_that_run() {
        // #3437 review. Recovery ran once, before the loop, while
        // the loop reconciled again and `Exit` looked only for
        // queued work. A reused-id request that landed beside a
        // standing marker during the run therefore folded as
        // `running` and stayed there, with its caller polling to a
        // deadline however often it kicked again. Calling both
        // steps by hand wouldn't prove the wiring, so this drives
        // the whole run and has the request land inside an effect,
        // after every startup fold has already passed it by.
        let root = temp_root("mid-run-marked");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let facts = |record: &DriverRecord, request_id: &str, label: &str| {
            new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                &TeamAction::Facts,
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: label.to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap()
        };
        // A finished entry whose file was lost, so its id is free
        // for a different request, and queued work to give the run
        // an effect to land that request inside.
        let old_path = enqueue_action(&directory, &facts(&record, "reused", "test")).unwrap();
        reconcile_action_requests(&directory, &mut record);
        record.actions[0].status = "done".to_owned();
        record.actions[0].detail = "facts done".to_owned();
        record.actions[0].exit_code = Some(0);
        save_record(&directory, &mut record, 100.0).unwrap();
        fs::remove_file(&old_path).unwrap();
        enqueue_action(&directory, &facts(&record, "first", "test")).unwrap();
        let reused = facts(&record, "reused", "other");
        let new_hash = reused.action_sha256.clone();
        let mut fake = Fake {
            marked_request_in_act: Some((directory.clone(), reused)),
            ..Fake::default()
        };
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(
            fake.acted,
            [TeamAction::Facts, TeamAction::Facts],
            "the mid-run request never ran: {record:?}"
        );
        let same_id: Vec<&ActionRecord> = record
            .actions
            .iter()
            .filter(|action| action.request_id == "reused")
            .collect();
        assert_eq!(same_id.len(), 2, "{same_id:?}");
        assert!(
            same_id.iter().all(|action| action.status == "done"),
            "{same_id:?}"
        );
        let new = same_id
            .iter()
            .find(|action| action.action_sha256 == new_hash)
            .unwrap();
        assert_eq!(new.exit_code, Some(0), "{new:?}");
        assert!(
            !action_running_marker_path(&directory, &record.incident, "reused").exists(),
            "the marker still stands"
        );
        let doc: Value = serde_json::from_str(&fs::read_to_string(&old_path).unwrap()).unwrap();
        assert_eq!(doc["receipt"]["status"], "done", "{doc}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn loading_judges_action_entries_without_refusing_legitimate_ones() {
        // #3437 review. Validation checked only the top level, so
        // an exact duplicate could run twice or overwrite a `done`,
        // a bogus status held its id forever, and the kick report
        // printed codeless and stale codes raw because it never
        // merges anything. Duplicates refuse the record, which
        // `team act` reads as unreadable state while the request
        // file answers; an unreadable status becomes `unknown`
        // instead, since refusing it would block the whole team
        // over one entry nobody can prove fired.
        let root = temp_root("load-actions");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "same", false);
        let mut finished = record.actions[0].clone();
        finished.status = "done".to_owned();
        finished.detail = "revive completed".to_owned();
        finished.verify_ok = Some(false);
        finished.exit_code = None;
        merge_custody_into_action(&mut finished, &["old-1".to_owned()], &[], &[]);

        // Both same-id entries are legal under different hashes, and
        // their codes come back judged, in the printed record too.
        let mut reused = finished.clone();
        reused.action_sha256 = "0".repeat(64);
        reused.status = "queued".to_owned();
        reused.detail = String::new();
        reused.verify_ok = None;
        reused.exit_code = Some(0);
        reused.orphan_custody_unrestored = Vec::new();
        reused.warnings = Vec::new();
        record.actions = vec![finished.clone(), reused];
        save_record(&directory, &mut record, 100.0).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions.len(), 2, "{loaded:?}");
        assert_eq!(loaded.actions[0].exit_code, Some(75), "{loaded:?}");
        assert_eq!(loaded.actions[1].exit_code, None, "{loaded:?}");
        let printed = printed_record(&loaded);
        assert_eq!(printed["actions"][0]["exit_code"], 75, "{printed}");
        assert!(
            printed["actions"][1].get("exit_code").is_none(),
            "{printed}"
        );

        // Closed statuses with hand-damaged custody. Load recomputed
        // only the exit for these, so the kick report quoted a prompt
        // the entry's own retractions had taken back, beside warnings
        // naming a set that no longer stood. The lists go through
        // their rule now and the sentences come back derived, while
        // the exit keeps coming from the status alone.
        let mut damaged = finished.clone();
        damaged.exit_code = Some(0);
        damaged.orphan_custody_unrestored = vec![
            "old-1".to_owned(),
            "candidate-9".to_owned(),
            "old-1".to_owned(),
        ];
        damaged.orphan_custody_damage = vec![
            "the only copy couldn't be read".to_owned(),
            "the only copy couldn't be read".to_owned(),
        ];
        damaged.orphan_custody_retracted = vec!["candidate-9".to_owned()];
        damaged.warnings = vec![
            "queue custody settled first, except old-1, candidate-9, old-1".to_owned(),
            "a warning nobody rebuilt".to_owned(),
        ];
        let mut queued = damaged.clone();
        queued.action_sha256 = "0".repeat(64);
        queued.status = "queued".to_owned();
        queued.verify_ok = None;
        queued.orphan_custody_unrestored = vec!["candidate-9".to_owned()];
        queued.orphan_custody_damage = Vec::new();
        record.actions = vec![damaged, queued];
        save_record(&directory, &mut record, 100.0).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        let action = &loaded.actions[0];
        assert_eq!(action.status, "done", "{action:?}");
        assert_eq!(action.exit_code, Some(75), "the stored 0 stood: {action:?}");
        assert_eq!(action.orphan_custody_unrestored, ["old-1"], "{action:?}");
        assert_eq!(
            action.orphan_custody_damage,
            ["the only copy couldn't be read"],
            "{action:?}"
        );
        assert_eq!(action.orphan_custody_retracted, ["candidate-9"]);
        assert_eq!(action.warnings.len(), 2, "{action:?}");
        assert!(action.warnings[0].contains("except old-1,"), "{action:?}");
        assert!(
            !action.warnings.iter().any(
                |warning| warning.contains("candidate-9") || warning.contains("nobody rebuilt")
            ),
            "a stale warning stood: {action:?}"
        );
        assert!(
            action.warnings[1].contains("may stand unnamed"),
            "{action:?}"
        );
        let queued = &loaded.actions[1];
        assert_eq!(queued.status, "queued", "{queued:?}");
        assert_eq!(queued.exit_code, None, "{queued:?}");
        assert!(queued.orphan_custody_unrestored.is_empty(), "{queued:?}");
        assert!(queued.warnings.is_empty(), "{queued:?}");
        let printed = printed_record(&loaded);
        assert_eq!(
            printed["actions"][0]["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{printed}"
        );
        assert!(
            !printed["actions"][0]["warnings"]
                .to_string()
                .contains("candidate-9"),
            "{printed}"
        );

        // An exact duplicate is the corruption no merge can judge.
        record.actions = vec![finished.clone(), finished.clone()];
        save_record(&directory, &mut record, 100.0).unwrap();
        let error = load_record(&directory, &registry).unwrap_err().to_string();
        assert!(
            error.contains("duplicate entries for request same"),
            "{error}"
        );

        // A bogus status, alone, with a stale code and custody.
        let mut bogus = finished;
        bogus.status = "sideways".to_owned();
        bogus.exit_code = Some(0);
        record.actions = vec![bogus];
        save_record(&directory, &mut record, 100.0).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions[0].status, "unknown", "{loaded:?}");
        assert_eq!(
            loaded.actions[0].detail, "unreadable action status in driver state",
            "{loaded:?}"
        );
        assert_eq!(loaded.actions[0].exit_code, Some(1), "{loaded:?}");
        assert_eq!(
            loaded.actions[0].orphan_custody_unrestored,
            ["old-1"],
            "{loaded:?}"
        );

        // And it doesn't own the id in the driver: a different
        // request under the same id runs in a real run, while the
        // unknown entry keeps its custody beside it.
        fs::remove_file(&path).unwrap();
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "same",
            &TeamAction::Facts,
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "other".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        enqueue_action(&directory, &request).unwrap();
        let mut fake = Fake::default();
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        assert_eq!(record.actions.len(), 2, "{record:?}");
        assert_eq!(record.actions[0].status, "unknown", "{record:?}");
        assert_eq!(
            record.actions[0].orphan_custody_unrestored,
            ["old-1"],
            "{record:?}"
        );
        assert_eq!(record.actions[1].status, "done", "{record:?}");

        // Past the loader's bound the refusal names the limit,
        // rather than truncating the record into a JSON error.
        fs::write(
            directory.join("state.json"),
            " ".repeat(DRIVER_DOCUMENT_LIMIT + 1),
        )
        .unwrap();
        let error = load_record(&directory, &registry).unwrap_err().to_string();
        assert!(error.contains("driver state limit"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn marker_only_reconcile_keeps_custody_into_the_rerun_receipt() {
        // #3437 review, the low beside the crashes above. Marker-only
        // reconcile rebuilt an action with an empty set, so a rerun
        // beside a lane that had already come back — a plan that
        // skips, then an error naming nothing the driver kept — wrote
        // an empty receipt, emptier still once the first run had
        // consumed the carry. The progress in the request file is
        // what survives the state rewrite, for the plan's half and
        // for the outcome's.
        let root = temp_root("custody-marker-only");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        let receipt = |path: &Path| -> Value {
            let doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            doc["receipt"].clone()
        };
        // An older writer rewrote `state.json` from a snapshot taken
        // before this action folded: the request file and its marker
        // stand, the state entry doesn't.
        let lose_entry = |record: &DriverRecord, request_id: &str| {
            let mut record = record.clone();
            record
                .actions
                .retain(|action| action.request_id != request_id);
            save_record(&directory, &mut record, 100.0).unwrap();
            record
        };

        // Killed inside the revive, so only the plan was durable.
        let path = queued_revive(&directory, &mut record, "marker-plan", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.kill_in_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        let saved = load_record(&directory, &registry).unwrap().unwrap();
        let mut record = lose_entry(&saved, "marker-plan");
        assert!(
            action_running_marker_path(&directory, &record.incident, "marker-plan").exists(),
            "the marker didn't stand"
        );
        reconcile_action_requests(&directory, &mut record);
        let found = record
            .actions
            .iter()
            .find(|action| action.request_id == "marker-plan")
            .unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(found.orphan_custody_unrestored, ["old-1"], "{found:?}");
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let requeued = record
            .actions
            .iter()
            .find(|action| action.request_id == "marker-plan")
            .unwrap();
        assert_eq!(requeued.status, "queued", "{requeued:?}");
        assert_eq!(
            requeued.orphan_custody_unrestored,
            ["old-1"],
            "{requeued:?}"
        );
        // No planned custody is scripted for the rerun, as it would
        // answer once the carry had gone, and its error names none
        // either: the progress alone has to carry the set.
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(row["orphan_custody_unrestored"], json!(["old-1"]), "{row}");
        save_record(&directory, &mut record, 100.0).unwrap();

        // Killed in the verify-after instead, after the outcome and
        // its consumption: the carry is gone, so the progress is the
        // only place the post-plan prompt still stands.
        let path = queued_revive(&directory, &mut record, "marker-outcome", false);
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-1".to_owned(), "old-2".to_owned()],
            custody_report: Some(custody_report(&["old-1", "old-2"])),
            ..done_outcome("revive completed")
        });
        fake.kill_after_act = true;
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_queued_action(&directory, &mut record, &mut fake, 100.0)
        }));
        assert!(crashed.is_err(), "the kill didn't land");
        assert_eq!(
            fake.consumed_custody.len(),
            1,
            "{:?}",
            fake.consumed_custody
        );
        let saved = load_record(&directory, &registry).unwrap().unwrap();
        let mut record = lose_entry(&saved, "marker-outcome");
        reconcile_action_requests(&directory, &mut record);
        let found = record
            .actions
            .iter()
            .find(|action| action.request_id == "marker-outcome")
            .unwrap();
        assert_eq!(found.status, "running", "{found:?}");
        assert_eq!(
            found.orphan_custody_unrestored,
            ["old-1", "old-2"],
            "{found:?}"
        );
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let row = receipt(&path);
        assert_eq!(row["status"], "unknown", "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["old-1", "old-2"]),
            "{row}"
        );
        assert!(
            row["warnings"].to_string().contains("except old-1, old-2"),
            "{row}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_closeout_prunes_only_what_the_ledger_holds() {
        // #3437 review. Both bound writers treated a missing or
        // mismatched request file as success, and the prune then kept
        // only the new incident, so a queued old-epoch revive whose
        // file was lost saved its custody to state and lost that copy
        // in the same transition. Terminal state-only entries had the
        // same shape. Blocked reuse lost two requests at once, since
        // reconcile skips a different request B beside live A and
        // later reconciles filtered B out as another incident. Every
        // case here goes through a real boot change, because calling
        // the loop by hand wouldn't prove the run wires it in.
        let root = temp_root("closeout-state-only");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let bound_path = queued_revive(&directory, &mut record, "bound-queued", false);
        let missing_path = queued_revive(&directory, &mut record, "missing-queued", false);
        fs::remove_file(&missing_path).unwrap();
        let running_path = queued_revive(&directory, &mut record, "missing-running", false);
        record
            .actions
            .iter_mut()
            .find(|action| action.request_id == "missing-running")
            .unwrap()
            .status = "running".to_owned();
        let marker = action_running_marker_path(&directory, &record.incident, "missing-running");
        fs::write(&marker, "missing-running\n").unwrap();
        fs::remove_file(&running_path).unwrap();
        let terminal_path = queued_revive(&directory, &mut record, "missing-terminal", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "missing-terminal")
                .unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.finished_at = Some(101.0);
            merge_custody_into_action(
                action,
                &["terminal-1".to_owned()],
                &["the terminal copy couldn't be read".to_owned()],
                &[],
            );
        }
        fs::remove_file(&terminal_path).unwrap();

        // State and a bound receipt that disagree concretely. The
        // merge keeps the entry's reading for a caller, with the
        // receipt's custody unioned in, but nothing in either
        // document proves which finish was real — so the writer won't
        // use that precedence to overwrite the audit copy, and the
        // entry stays beside it.
        let mismatch_path = queued_revive(&directory, &mut record, "mismatch-terminal", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "mismatch-terminal")
                .unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.finished_at = Some(101.0);
            merge_custody_into_action(action, &["mismatch-state".to_owned()], &[], &[]);
        }
        let mut mismatch = json_document(&mismatch_path);
        mismatch["receipt"] = json!({
            "status": "failed", "detail": "effect failed",
            "finished_at": 101.0, "exit_code": 1,
            "orphan_custody_unrestored": ["mismatch-receipt"]
        });
        fs::write(&mismatch_path, mismatch.to_string()).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();

        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["bound-1".to_owned()]);
        fake.planned_custody
            .push_back(vec!["missing-queued-1".to_owned()]);
        fake.planned_custody
            .push_back(vec!["missing-running-1".to_owned()]);
        fake.planned_damage.push_back(Vec::new());
        fake.planned_damage.push_back(Vec::new());
        fake.planned_damage
            .push_back(vec!["the running copy couldn't be read".to_owned()]);
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.boot_id, "boot-a", "{record:?}");
        assert!(fake.acted.is_empty(), "a dead epoch's action ran");
        // Bound old work still prunes; the state-only entries and the
        // disagreement stay.
        let kept: Vec<&str> = record
            .actions
            .iter()
            .map(|action| action.request_id.as_str())
            .collect();
        assert_eq!(
            kept,
            [
                "missing-queued",
                "missing-running",
                "missing-terminal",
                "mismatch-terminal"
            ],
            "{record:?}"
        );
        let bound = json_document(&bound_path);
        assert_eq!(bound["receipt"]["status"], "refused", "{bound}");
        assert_eq!(
            bound["receipt"]["orphan_custody_unrestored"],
            json!(["bound-1"]),
            "{bound}"
        );
        // The ledger still holds the receipt as it was written, while
        // the retained entry carries the custody from both halves.
        let standing = json_document(&mismatch_path);
        assert_eq!(
            standing["receipt"]["status"], "failed",
            "the repair overwrote a receipt state disagreed with: {standing}"
        );
        assert_eq!(standing["receipt"]["exit_code"], 1, "{standing}");
        assert_eq!(
            standing["receipt"]["orphan_custody_unrestored"],
            json!(["mismatch-receipt"]),
            "{standing}"
        );
        let mismatch = stored_action(&record, "mismatch-terminal");
        assert_eq!(mismatch.status, "done", "{mismatch:?}");
        assert_eq!(
            mismatch.orphan_custody_unrestored,
            ["mismatch-state", "mismatch-receipt"],
            "{mismatch:?}"
        );
        assert!(marker.exists(), "an unbound finish removed the marker");
        // The returned record and a fresh load answer the same way, so
        // retention isn't an in-memory courtesy the next save undoes.
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        for standing in [&record, &loaded] {
            let queued = stored_action(standing, "missing-queued");
            assert_eq!(queued.status, "refused", "{queued:?}");
            assert_eq!(queued.detail, "stale epoch", "{queued:?}");
            assert_eq!(queued.exit_code, Some(1), "{queued:?}");
            assert_eq!(queued.orphan_custody_unrestored, ["missing-queued-1"]);
            assert!(
                queued.warnings[0].contains("except missing-queued-1"),
                "{queued:?}"
            );
            let running = stored_action(standing, "missing-running");
            assert_eq!(running.status, "unknown", "{running:?}");
            assert_eq!(running.detail, "epoch changed while running");
            assert_eq!(running.orphan_custody_unrestored, ["missing-running-1"]);
            assert_eq!(
                running.orphan_custody_damage,
                ["the running copy couldn't be read"],
                "{running:?}"
            );
            assert_eq!(running.warnings.len(), 2, "{running:?}");
            assert!(
                running.warnings[1].contains("may stand unnamed"),
                "{running:?}"
            );
            let terminal = stored_action(standing, "missing-terminal");
            assert_eq!(terminal.status, "done", "{terminal:?}");
            assert_eq!(terminal.exit_code, Some(0), "{terminal:?}");
            assert_eq!(terminal.orphan_custody_unrestored, ["terminal-1"]);
            assert_eq!(
                terminal.orphan_custody_damage,
                ["the terminal copy couldn't be read"],
                "{terminal:?}"
            );
        }
        fs::remove_dir_all(&root).unwrap();

        // A bound terminal entry whose repair can't land. Retention is
        // the answer, not an error: an unwritable `actions/` shouldn't
        // newly wedge the whole driver over work that's already done.
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("closeout-unwritable");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "unwritable-terminal", false);
        record.actions[0].status = "done".to_owned();
        record.actions[0].detail = "revive completed".to_owned();
        record.actions[0].verify_ok = Some(true);
        record.actions[0].finished_at = Some(101.0);
        merge_custody_into_action(
            &mut record.actions[0],
            &["unwritable-1".to_owned()],
            &[],
            &[],
        );
        save_record(&directory, &mut record, 100.0).unwrap();
        // An account that writes anyway, as root does, has no failed
        // repair to judge — the same probe the progress-failure test
        // makes before it trusts an unwritable `actions/`.
        let actions = actions_dir(&directory);
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o500)).unwrap();
        let probe = fs::write(actions.join("probe"), "x");
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        if probe.is_ok() {
            let _ = fs::remove_file(actions.join("probe"));
            fs::remove_dir_all(&root).unwrap();
            return;
        }
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o500)).unwrap();
        let mut fake = Fake::default();
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(record.actions.len(), 1, "{record:?}");
        assert_eq!(
            record.actions[0].orphan_custody_unrestored,
            ["unwritable-1"]
        );
        assert!(
            json_document(&path).get("receipt").is_none(),
            "the repair landed after all"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_receipt_that_becomes_readable_answers_the_retained_unknown() {
        // #3437 review. A kill writes its `done` receipt and its
        // evidence, dies before saving state, and its file becomes
        // unreadable before the next boot, so that closeout correctly
        // retains `unknown`. The prune check has to merge the bound
        // file for itself, because the repair used to replace the
        // receipt with the inferred
        // `unknown` once somebody fixed the permissions, and the
        // prune then removed the entry that was supposed to protect
        // it. The revive beside it carries the custody half, split
        // across state, progress and receipt, and it needs a repair
        // the kill doesn't. That split is what lets the readable boot
        // prove both halves at once: the ledger answers the kill
        // alone, while the revive stays until its union can land.
        use std::os::unix::fs::PermissionsExt;

        fn queued_kill(
            directory: &Path,
            record: &mut DriverRecord,
            request_id: &str,
            boot: &str,
        ) -> PathBuf {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                &TeamAction::KillPid {
                    pid: 4242,
                    expect_cmdline: "lane".to_owned(),
                    expect_start: "777".to_owned(),
                    boot_id: boot.to_owned(),
                    signal: None,
                },
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            let path = enqueue_action(directory, &request).unwrap();
            reconcile_action_requests(directory, record);
            path
        }
        let evidence = json!({
            "matched_comm": "lane",
            "matched_cmdline_sha256": "a".repeat(64),
            "matched_start": 777,
            "matched_cwd": "/work/lane",
            "kill_log": "/state/kill.log"
        });

        let root = temp_root("closeout-readable-again");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let kill_path = queued_kill(&directory, &mut record, "old-kill", "boot-old");
        let revive_path = queued_revive(&directory, &mut record, "old-revive", false);
        for action in &mut record.actions {
            action.status = "running".to_owned();
            action.started_at = Some(100.0);
            if action.request_id == "old-revive" {
                merge_custody_into_action(
                    action,
                    &["state-1".to_owned(), "candidate-9".to_owned()],
                    &["the state copy couldn't be read".to_owned()],
                    &[],
                );
            }
        }
        let mut kill = json_document(&kill_path);
        kill["receipt"] = json!({
            "status": "done", "detail": "process signalled", "verify_ok": true,
            "explicit_yes": false, "started_at": 100.0, "finished_at": 101.0,
            "exit_code": 0
        });
        for (key, value) in evidence.as_object().unwrap() {
            kill["receipt"][key] = value.clone();
        }
        fs::write(&kill_path, kill.to_string()).unwrap();
        let mut revive = json_document(&revive_path);
        revive["orphan_custody_unrestored"] = json!(["progress-1", "candidate-9"]);
        revive["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "explicit_yes": false, "started_at": 100.0, "finished_at": 101.0,
            "exit_code": 0,
            "orphan_custody_unrestored": ["receipt-1"],
            "orphan_custody_damage": ["the receipt copy couldn't be read"],
            "orphan_custody_retracted": ["candidate-9"]
        });
        fs::write(&revive_path, revive.to_string()).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        for path in [&kill_path, &revive_path] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        // An account that reads or writes anyway, as root does, has
        // no unreadable file or failed repair to judge. This test
        // leans on both, so it probes both, on the terms the
        // progress-failure test sets.
        let actions = actions_dir(&directory);
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o500)).unwrap();
        let probe = fs::write(actions.join("probe"), "x");
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        if probe.is_ok() || fs::read(&kill_path).is_ok() {
            let _ = fs::remove_file(actions.join("probe"));
            for path in [&kill_path, &revive_path] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            }
            fs::remove_dir_all(&root).unwrap();
            return;
        }

        let mut fake = Fake::default();
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert_eq!(record.boot_id, "boot-a", "{record:?}");
        assert_eq!(
            record.actions.len(),
            2,
            "an unreadable entry went: {record:?}"
        );
        for request_id in ["old-kill", "old-revive"] {
            let action = stored_action(&record, request_id);
            assert_eq!(action.status, "unknown", "{action:?}");
            assert_eq!(action.detail, "epoch changed while running", "{action:?}");
            assert_eq!(action.exit_code, Some(1), "{action:?}");
        }
        assert_eq!(stored_action(&record, "old-kill").matched_comm, None);

        // The permissions get repaired, but the ledger can't take a
        // write on this boot. The kill needs none, since the merged
        // entry is its receipt exactly, so it may go behind a ledger
        // that already answers whole. The revive's union exists in
        // no single document yet, so its entry has to stay — merged,
        // not as the `unknown` the last boot inferred.
        for path in [&kill_path, &revive_path] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let actions = actions_dir(&directory);
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o500)).unwrap();
        let host = FakeHost {
            boot: "boot-b".to_owned(),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        fs::set_permissions(&actions, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(record.boot_id, "boot-b", "{record:?}");
        let kill = json_document(&kill_path);
        assert_eq!(
            kill["receipt"]["status"], "done",
            "the inferred unknown overwrote the kill: {kill}"
        );
        assert_eq!(kill["receipt"]["detail"], "process signalled", "{kill}");
        assert_eq!(kill["receipt"]["exit_code"], 0, "{kill}");
        for (key, value) in evidence.as_object().unwrap() {
            assert_eq!(&kill["receipt"][key], value, "kill evidence went: {kill}");
        }
        assert_eq!(
            record.actions.len(),
            1,
            "the revive was pruned before its repair landed: {record:?}"
        );
        let revive = stored_action(&record, "old-revive");
        assert_eq!(revive.status, "done", "{revive:?}");
        assert_eq!(revive.detail, "revive completed", "{revive:?}");
        assert_eq!(revive.exit_code, Some(0), "{revive:?}");
        assert_eq!(revive.finished_at, Some(101.0), "{revive:?}");
        assert_eq!(
            revive.orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"],
            "{revive:?}"
        );
        assert_eq!(
            revive.orphan_custody_damage,
            [
                "the state copy couldn't be read",
                "the receipt copy couldn't be read"
            ],
            "{revive:?}"
        );
        assert_eq!(revive.orphan_custody_retracted, ["candidate-9"]);
        assert_eq!(revive.warnings.len(), 2, "{revive:?}");
        assert!(
            revive.warnings[0].contains("except state-1, progress-1, receipt-1"),
            "{revive:?}"
        );
        // The ledger still holds only its own half, which is exactly
        // why the entry couldn't go.
        let standing = json_document(&revive_path);
        assert_eq!(
            standing["receipt"]["orphan_custody_unrestored"],
            json!(["receipt-1"]),
            "{standing}"
        );
        // And a fresh load answers the same way, so the merged entry
        // really is what's on disk.
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions, record.actions, "{loaded:?}");

        // A boot that can write repairs the union into the ledger,
        // and only then does the entry go.
        let host = FakeHost {
            boot: "boot-c".to_owned(),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert!(record.actions.is_empty(), "{record:?}");
        assert!(fake.acted.is_empty(), "a dead epoch's action ran");
        let revive = json_document(&revive_path);
        assert_eq!(revive["receipt"]["status"], "done", "{revive}");
        assert_eq!(revive["receipt"]["exit_code"], 0, "{revive}");
        assert_eq!(
            revive["receipt"]["orphan_custody_unrestored"],
            json!(["state-1", "progress-1", "receipt-1"]),
            "{revive}"
        );
        assert_eq!(
            revive["receipt"]["orphan_custody_damage"],
            json!([
                "the state copy couldn't be read",
                "the receipt copy couldn't be read"
            ]),
            "{revive}"
        );
        assert_eq!(
            revive["receipt"]["orphan_custody_retracted"],
            json!(["candidate-9"]),
            "{revive}"
        );
        assert!(
            revive["receipt"]["warnings"]
                .to_string()
                .contains("except state-1, progress-1, receipt-1"),
            "{revive}"
        );
        let kill = json_document(&kill_path);
        assert_eq!(kill["receipt"]["status"], "done", "{kill}");
        assert_eq!(kill["receipt"]["matched_comm"], "lane", "{kill}");
        fs::remove_dir_all(&root).unwrap();

        // The same-incident half, which reconcile does reach. It
        // merged a terminal receipt's custody and nothing else, so a
        // `done` entry that never recorded what its kill verified
        // kept the answer without the proof, and a later repair
        // would have written that emptier receipt back.
        let root = temp_root("closeout-same-incident-evidence");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_kill(&directory, &mut record, "current-kill", "boot-a");
        record.actions[0].status = "done".to_owned();
        record.actions[0].detail = "process signalled".to_owned();
        let mut document = json_document(&path);
        document["receipt"] = json!({
            "status": "done", "detail": "process signalled", "verify_ok": true,
            "explicit_yes": false, "started_at": 100.0, "finished_at": 101.0,
            "exit_code": 0
        });
        for (key, value) in evidence.as_object().unwrap() {
            document["receipt"][key] = value.clone();
        }
        fs::write(&path, document.to_string()).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let action = stored_action(&record, "current-kill");
        assert_eq!(action.status, "done", "{action:?}");
        assert_eq!(action.verify_ok, Some(true), "{action:?}");
        assert_eq!(action.finished_at, Some(101.0), "{action:?}");
        assert_eq!(action.exit_code, Some(0), "{action:?}");
        assert_eq!(action.matched_comm.as_deref(), Some("lane"), "{action:?}");
        assert_eq!(
            action.matched_cmdline_sha256.as_deref(),
            Some("a".repeat(64).as_str()),
            "{action:?}"
        );
        assert_eq!(action.matched_start, Some(777), "{action:?}");
        assert_eq!(action.matched_cwd.as_deref(), Some("/work/lane"));
        assert_eq!(action.kill_log.as_deref(), Some("/state/kill.log"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_closeout_folds_blocked_reuse_until_no_pass_closes_anything() {
        // #3437 review, the reuse half above. Four ids, each holding a
        // different request B in the canonical file: queued B beside
        // live A, marked B beside live A, queued B beside terminal A,
        // and a B that already holds a terminal receipt beside live A
        // and a marker. Only the third folds before the transition.
        // The ids are alphabetical on purpose, since reconcile folds
        // in that order and the scripted plans below name each request
        // in the order the passes reach it.
        let root = temp_root("closeout-reuse");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let mut paths = Vec::new();
        for request_id in ["a-queued", "b-marked", "c-terminal", "d-done"] {
            paths.push(queued_revive(&directory, &mut record, request_id, false));
        }
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "c-terminal")
                .unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.finished_at = Some(101.0);
            merge_custody_into_action(action, &["c-old".to_owned()], &[], &[]);
        }
        let old_hashes: Vec<String> = record
            .actions
            .iter()
            .map(|action| action.action_sha256.clone())
            .collect();
        save_record(&directory, &mut record, 100.0).unwrap();
        // Each old file was lost, which is what let a different
        // request take the id.
        for path in &paths {
            fs::remove_file(path).unwrap();
        }
        let mut replacement_paths = Vec::new();
        for request_id in ["a-queued", "b-marked", "c-terminal", "d-done"] {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "other".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            assert!(!old_hashes.contains(&request.action_sha256));
            replacement_paths.push(enqueue_action(&directory, &request).unwrap());
        }
        for request_id in ["b-marked", "d-done"] {
            fs::write(
                action_running_marker_path(&directory, &incident, request_id),
                format!("{request_id}\n"),
            )
            .unwrap();
        }
        let mut done = json_document(&replacement_paths[3]);
        done["orphan_custody_unrestored"] = json!(["d-new"]);
        done["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "finished_at": 101.0, "exit_code": 0,
            "orphan_custody_unrestored": ["d-new"]
        });
        fs::write(&replacement_paths[3], done.to_string()).unwrap();

        // Pass one reaches live A a, b and d, then the c replacement
        // that folded beside terminal A; the fold after it brings in
        // a and b, which pass two closes. The d replacement needs no
        // plan, since its receipt already answers for it.
        let mut fake = Fake::default();
        for ids in ["a-old", "b-old", "d-old", "c-new", "a-new", "b-new"] {
            fake.planned_custody.push_back(vec![ids.to_owned()]);
        }
        let host = FakeHost::new(100.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert!(fake.acted.is_empty(), "a dead epoch's action ran");
        assert!(
            fake.planned_custody.is_empty(),
            "a request went unplanned: {:?}",
            fake.planned_custody
        );
        // Every A stays, because the canonical file names B and state
        // is the only copy A has; every B prunes behind its own receipt.
        let kept: Vec<(&str, &str)> = record
            .actions
            .iter()
            .map(|action| (action.request_id.as_str(), action.action_sha256.as_str()))
            .collect();
        assert_eq!(kept.len(), 4, "{record:?}");
        for (index, (request_id, hash)) in kept.iter().enumerate() {
            assert_eq!(*hash, old_hashes[index], "{request_id} isn't A: {record:?}");
        }
        for (request_id, status, ids) in [
            ("a-queued", "refused", "a-old"),
            ("b-marked", "unknown", "b-old"),
            ("c-terminal", "done", "c-old"),
            ("d-done", "unknown", "d-old"),
        ] {
            let action = stored_action(&record, request_id);
            assert_eq!(action.status, status, "{action:?}");
            assert_eq!(action.orphan_custody_unrestored, [ids], "{action:?}");
        }
        // Each B has its own file receipt and its own custody. The
        // marked one closes unknown, since a marker nobody can
        // attribute is still proof an effect may have started, and
        // the finished one's receipt stands as it was written.
        for (path, status, detail, ids) in [
            (&replacement_paths[0], "refused", "stale epoch", "a-new"),
            (
                &replacement_paths[1],
                "unknown",
                "epoch changed while running",
                "b-new",
            ),
            (&replacement_paths[2], "refused", "stale epoch", "c-new"),
            (&replacement_paths[3], "done", "revive completed", "d-new"),
        ] {
            let document = json_document(path);
            assert_eq!(document["receipt"]["status"], status, "{document}");
            assert_eq!(document["receipt"]["detail"], detail, "{document}");
            assert_eq!(
                document["receipt"]["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
            assert_eq!(
                document["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
            assert!(
                document["receipt"]["warnings"]
                    .to_string()
                    .contains(&format!("except {ids}")),
                "{document}"
            );
        }
        for request_id in ["b-marked", "d-done"] {
            assert!(
                !action_running_marker_path(&directory, &incident, request_id).exists(),
                "the {request_id} marker still stands"
            );
        }
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions, record.actions, "{loaded:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn loading_a_bogus_status_merges_its_bound_file_before_judging_it() {
        // #3437 review. Load normalized every action, which turned a
        // bogus status into terminal `unknown` before any merge could
        // run, so the merge's receipt branch — it needs a nonterminal
        // entry — never got its chance and the next save made
        // `unknown` permanent. The comments at the merge site promised
        // the opposite order, and reconcile already followed it. Load
        // still doesn't reconcile the whole ledger, though: an unseen
        // file stays unseen and no marker clears, because a reader
        // shouldn't change what an already-running driver owns.
        let root = temp_root("load-bogus");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();

        // Everything folds first, since a reconcile after the damage
        // below would repair in memory exactly what load has to judge.
        let done_path = queued_revive(&directory, &mut record, "bogus-done", false);
        queued_revive(&directory, &mut record, "bogus-marker", false);
        queued_revive(&directory, &mut record, "bogus-mismatch", false);
        let dropped_path = queued_revive(&directory, &mut record, "bogus-dropped", false);

        // A bound done receipt, with custody split across state, the
        // file's progress and the receipt, plus damage only the
        // receipt knows. Its stored exit is wrong on purpose.
        let entry = stored_action(&record, "bogus-done").clone();
        let mut progress = entry.clone();
        merge_custody_into_action(&mut progress, &["progress-1".to_owned()], &[], &[]);
        write_action_custody(&directory, &progress).unwrap();
        let mut finished = entry;
        finished.status = "done".to_owned();
        finished.detail = "revive completed".to_owned();
        finished.verify_ok = Some(false);
        finished.finished_at = Some(101.0);
        merge_custody_into_action(
            &mut finished,
            &["receipt-1".to_owned()],
            &["the receipt copy couldn't be read".to_owned()],
            &[],
        );
        assert!(write_action_receipt(&directory, &finished).unwrap());
        let mut document = json_document(&done_path);
        document["receipt"]["exit_code"] = json!(0);
        fs::write(&done_path, document.to_string()).unwrap();
        let done_marker = action_running_marker_path(&directory, &incident, "bogus-done");
        fs::write(&done_marker, "bogus-done\n").unwrap();
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "bogus-done")
                .unwrap();
            action.status = "sideways".to_owned();
            action.exit_code = Some(0);
            merge_custody_into_action(action, &["state-1".to_owned()], &[], &[]);
        }

        // A marker alone can't say whether the effect fired, a
        // mismatched file answers for another request, and a
        // nonterminal receipt is dropped on read while its progress
        // still merges.
        fs::write(
            action_running_marker_path(&directory, &incident, "bogus-marker"),
            "bogus-marker\n",
        )
        .unwrap();
        let mut other = stored_action(&record, "bogus-mismatch").clone();
        other.status = "done".to_owned();
        other.detail = "revive completed".to_owned();
        other.verify_ok = Some(true);
        other.finished_at = Some(101.0);
        merge_custody_into_action(&mut other, &["other-1".to_owned()], &[], &[]);
        assert!(write_action_receipt(&directory, &other).unwrap());
        let mut progress = stored_action(&record, "bogus-dropped").clone();
        merge_custody_into_action(&mut progress, &["dropped-progress".to_owned()], &[], &[]);
        write_action_custody(&directory, &progress).unwrap();
        let mut document = json_document(&dropped_path);
        document["receipt"] = json!({
            "status": "running", "detail": "", "finished_at": 101.0, "exit_code": 0,
            "orphan_custody_unrestored": ["dropped-receipt"]
        });
        fs::write(&dropped_path, document.to_string()).unwrap();
        for (request_id, ids) in [
            ("bogus-marker", "marker-1"),
            ("bogus-mismatch", "mismatch-1"),
            ("bogus-dropped", "dropped-state"),
        ] {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == request_id)
                .unwrap();
            action.status = "sideways".to_owned();
            action.exit_code = Some(0);
            if request_id == "bogus-mismatch" {
                action.action_sha256 = "0".repeat(64);
            }
            merge_custody_into_action(action, &[ids.to_owned()], &[], &[]);
        }
        save_record(&directory, &mut record, 100.0).unwrap();
        // Enqueued after the last reconcile, so only a whole-ledger
        // fold inside load could find it.
        enqueue_revive(&directory, &record, "unseen", false, "claimed");

        let mut loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(
            loaded.actions.len(),
            4,
            "load folded the ledger: {loaded:?}"
        );
        assert!(done_marker.exists(), "load cleared a running marker");
        let done = stored_action(&loaded, "bogus-done");
        assert_eq!(done.status, "done", "{done:?}");
        assert_eq!(done.detail, "revive completed", "{done:?}");
        assert_eq!(done.exit_code, Some(75), "the stored 0 stood: {done:?}");
        assert_eq!(
            done.orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"],
            "{done:?}"
        );
        assert_eq!(
            done.orphan_custody_damage,
            ["the receipt copy couldn't be read"],
            "{done:?}"
        );
        assert!(
            done.warnings[0].contains("except state-1, progress-1, receipt-1"),
            "{done:?}"
        );
        assert!(done.warnings[1].contains("may stand unnamed"), "{done:?}");
        let printed = printed_record(&loaded);
        let row = printed["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["request_id"] == "bogus-done")
            .unwrap();
        assert_eq!(row["status"], "done", "{row}");
        assert_eq!(row["exit_code"], 75, "{row}");
        assert_eq!(
            row["orphan_custody_unrestored"],
            json!(["state-1", "progress-1", "receipt-1"]),
            "{row}"
        );
        assert!(
            row["warnings"].to_string().contains("may stand unnamed"),
            "{row}"
        );

        for (request_id, ids) in [
            ("bogus-marker", vec!["marker-1"]),
            ("bogus-mismatch", vec!["mismatch-1"]),
            ("bogus-dropped", vec!["dropped-state", "dropped-progress"]),
        ] {
            let action = stored_action(&loaded, request_id);
            assert_eq!(action.status, "unknown", "{action:?}");
            assert_eq!(action.detail, "unreadable action status in driver state");
            assert_eq!(action.exit_code, Some(1), "{action:?}");
            assert_eq!(action.orphan_custody_unrestored, ids, "{action:?}");
        }
        // Saving what load judged makes done permanent, where the old
        // order made unknown permanent instead.
        save_record(&directory, &mut loaded, 100.0).unwrap();
        let reloaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(stored_action(&reloaded, "bogus-done").status, "done");
        assert_eq!(
            stored_action(&reloaded, "bogus-done").orphan_custody_unrestored,
            ["state-1", "progress-1", "receipt-1"]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_partial_kill_entry_fills_missing_fields_and_an_unknown_load_prints_done() {
        // #3437 review. Both evidence guards compared statuses alone
        // while the fill treated any one standing field as the whole
        // set, so an entry holding only `matched_comm` never picked
        // up the bound receipt's other four and a repair wrote the
        // thinner copy back. Applying a receipt had the mirror
        // problem, overwriting a verify result and an explicit
        // judgement with the gaps in the receipt. Load merged a bound
        // file only for a bogus status, too, so a stored `unknown`
        // beside a readable `done` still printed as `unknown` in
        // every kick report a reader took.
        fn queued_kill(directory: &Path, record: &mut DriverRecord, request_id: &str) -> PathBuf {
            let request = new_action_request(
                &record.incident,
                record.epoch.clone(),
                request_id,
                &TeamAction::KillPid {
                    pid: 4242,
                    expect_cmdline: "lane".to_owned(),
                    expect_start: "777".to_owned(),
                    boot_id: "boot-a".to_owned(),
                    signal: None,
                },
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap();
            let path = enqueue_action(directory, &request).unwrap();
            reconcile_action_requests(directory, record);
            path
        }
        fn edit_receipt(path: &Path, receipt: Value) {
            let mut document = json_document(path);
            document["receipt"] = receipt;
            fs::write(path, document.to_string()).unwrap();
        }

        let root = temp_root("partial-kill-evidence");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let same_path = queued_kill(&directory, &mut record, "same-kill");
        let disagree_path = queued_kill(&directory, &mut record, "disagree-kill");
        let full = json!({
            "status": "done", "detail": "process signalled", "verify_ok": true,
            "explicit_yes": false, "started_at": 100.0, "finished_at": 101.0,
            "exit_code": 0, "matched_comm": "lane",
            "matched_cmdline_sha256": "a".repeat(64), "matched_start": 777,
            "matched_cwd": "/work/lane", "kill_log": "/state/kill.log"
        });
        edit_receipt(&same_path, full.clone());
        edit_receipt(&disagree_path, full);
        for (request_id, status) in [("same-kill", "done"), ("disagree-kill", "failed")] {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == request_id)
                .unwrap();
            action.status = status.to_owned();
            action.detail = "the state's own detail".to_owned();
            action.matched_comm = Some("state-lane".to_owned());
        }
        reconcile_action_requests(&directory, &mut record);

        // Same status, bound file: each missing field fills, while a
        // field both documents hold keeps the state's value, as a
        // concrete entry does everywhere else in a reading.
        let same = stored_action(&record, "same-kill");
        assert_eq!(same.status, "done", "{same:?}");
        assert_eq!(same.detail, "the state's own detail", "{same:?}");
        assert_eq!(same.verify_ok, Some(true), "{same:?}");
        assert_eq!(same.explicit_yes, Some(false), "{same:?}");
        assert_eq!(same.exit_code, Some(0), "{same:?}");
        assert_eq!(same.matched_comm.as_deref(), Some("state-lane"), "{same:?}");
        assert_eq!(
            same.matched_cmdline_sha256.as_deref(),
            Some("a".repeat(64).as_str()),
            "{same:?}"
        );
        assert_eq!(same.matched_start, Some(777), "{same:?}");
        assert_eq!(same.matched_cwd.as_deref(), Some("/work/lane"), "{same:?}");
        assert_eq!(
            same.kill_log.as_deref(),
            Some("/state/kill.log"),
            "{same:?}"
        );
        // A disagreement borrows nothing, however full the receipt is.
        let disagree = stored_action(&record, "disagree-kill");
        assert_eq!(disagree.status, "failed", "{disagree:?}");
        assert_eq!(disagree.verify_ok, None, "{disagree:?}");
        assert_eq!(disagree.matched_comm.as_deref(), Some("state-lane"));
        assert_eq!(disagree.matched_cmdline_sha256, None, "{disagree:?}");
        assert_eq!(disagree.matched_start, None, "{disagree:?}");
        assert_eq!(disagree.matched_cwd, None, "{disagree:?}");
        assert_eq!(disagree.kill_log, None, "{disagree:?}");

        // The unknown half, through load and the report a kick
        // prints. The receipt settles the status and the fields it
        // carries, and its gaps keep what state recorded: the verify
        // result, the explicit judgement, the start and the working
        // directory all survive, which is also why the exit is 0
        // rather than the 75 a codeless verify would report.
        let unknown_path = queued_kill(&directory, &mut record, "unknown-kill");
        edit_receipt(
            &unknown_path,
            json!({
                "status": "done", "detail": "process signalled",
                "finished_at": 101.0, "exit_code": 75, "matched_comm": "lane",
                "matched_cmdline_sha256": "a".repeat(64), "matched_start": 777,
                "kill_log": "/state/kill.log"
            }),
        );
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "unknown-kill")
                .unwrap();
            action.status = "unknown".to_owned();
            action.detail = "epoch changed while running".to_owned();
            action.verify_ok = Some(true);
            action.explicit_yes = Some(false);
            action.started_at = Some(99.0);
            action.finished_at = Some(100.0);
            action.exit_code = Some(1);
            action.matched_comm = Some("state-lane".to_owned());
            action.matched_cwd = Some("/work/state".to_owned());
        }
        save_record(&directory, &mut record, 100.0).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        let done = stored_action(&loaded, "unknown-kill");
        assert_eq!(done.status, "done", "{done:?}");
        assert_eq!(done.detail, "process signalled", "{done:?}");
        assert_eq!(done.verify_ok, Some(true), "a gap erased it: {done:?}");
        assert_eq!(done.explicit_yes, Some(false), "a gap erased it: {done:?}");
        assert_eq!(done.started_at, Some(99.0), "{done:?}");
        assert_eq!(done.finished_at, Some(101.0), "{done:?}");
        assert_eq!(done.exit_code, Some(0), "{done:?}");
        assert_eq!(done.matched_comm.as_deref(), Some("lane"), "{done:?}");
        assert_eq!(
            done.matched_cmdline_sha256.as_deref(),
            Some("a".repeat(64).as_str()),
            "{done:?}"
        );
        assert_eq!(done.matched_start, Some(777), "{done:?}");
        assert_eq!(done.matched_cwd.as_deref(), Some("/work/state"), "{done:?}");
        assert_eq!(
            done.kill_log.as_deref(),
            Some("/state/kill.log"),
            "{done:?}"
        );
        let report = kick_report("started-unit", &loaded, &directory);
        let row = report["state"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["request_id"] == "unknown-kill")
            .unwrap();
        assert_eq!(row["status"], "done", "kick still prints unknown: {row}");
        assert_eq!(row["exit_code"], 0, "{row}");
        assert_eq!(row["matched_cwd"], "/work/state", "{row}");

        // And none of it happens for a file that isn't this
        // request's, however well the statuses agree.
        let mut unbound = stored_action(&loaded, "same-kill").clone();
        unbound.action_sha256 = "0".repeat(64);
        unbound.verify_ok = None;
        unbound.matched_cmdline_sha256 = None;
        unbound.matched_start = None;
        unbound.matched_cwd = None;
        unbound.kill_log = None;
        assert_eq!(merge_bound_action_request(&directory, &mut unbound), None);
        assert_eq!(unbound.verify_ok, None, "{unbound:?}");
        assert_eq!(unbound.matched_start, None, "{unbound:?}");
        assert_eq!(unbound.kill_log, None, "{unbound:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_document_past_the_readers_bound_is_never_written() {
        // #3437 review. The request reader stopped at 1 MiB while
        // both writers wrote whatever the custody union and its
        // rebuilt warnings came to, and the receipt writer answered
        // `Ok(true)` without reading anything back — which the prune
        // then took as proof, so it removed the only readable copy
        // behind a file no reader could see. State had the same
        // shape without the destruction, since the loader refused
        // past the bound and `save_record` didn't know it existed.
        // One long string stands in for a huge custody list here,
        // because the bound is on bytes and the fixture doesn't have
        // to be expensive to cross it.
        let root = temp_root("document-limit");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();

        // A bound file sitting just under the bound, beside a state
        // entry whose damage the file hasn't seen. Folding that
        // damage and its warning in is what crosses the limit.
        let path = queued_revive(&directory, &mut record, "near-limit", false);
        let mut action = record.actions[0].clone();
        let mut document = json_document(&path);
        document["receipt"] = json!({
            "status": "done", "detail": "", "verify_ok": true,
            "finished_at": 101.0, "exit_code": 0
        });
        let padding = "x".repeat(DRIVER_DOCUMENT_LIMIT - 512 - document.to_string().len());
        document["receipt"]["detail"] = json!(padding);
        fs::write(&path, document.to_string()).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(before.len(), DRIVER_DOCUMENT_LIMIT - 512);
        assert!(
            read_action_request(&path).is_some(),
            "the fixture can't read"
        );
        let marker = action_running_marker_path(&directory, &record.incident, "near-limit");
        fs::write(&marker, "near-limit\n").unwrap();
        action.status = "done".to_owned();
        action.detail = padding;
        action.verify_ok = Some(true);
        action.finished_at = Some(101.0);
        action.exit_code = Some(0);
        merge_custody_into_action(&mut action, &[], &["y".repeat(2048)], &[]);

        // Progress refuses by name, and the file it would have
        // replaced is byte for byte what it was.
        let error = write_action_custody(&directory, &action)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("team act request limit"), "{error}");
        assert!(fs::read(&path).unwrap() == before, "progress overwrote it");
        // So the prune has no proof and the entry stays, marker and
        // all, while the receipt that did land still reads whole.
        assert!(
            !terminal_receipt_in_ledger(&directory, &mut action, false),
            "an oversized union licensed a prune"
        );
        assert_eq!(action.orphan_custody_damage.len(), 1);
        assert!(
            fs::read(&path).unwrap() == before,
            "the repair overwrote it"
        );
        assert!(marker.exists(), "a refused receipt removed the marker");
        let standing = read_bound_action_request(
            &directory,
            &action.incident,
            &action.request_id,
            &action.action_sha256,
        )
        .unwrap()
        .receipt
        .unwrap();
        assert_eq!(standing.status, "done");
        assert!(standing.orphan_custody_damage.is_empty());

        // Size isn't the only way a candidate can fail the reader: a
        // timestamp JSON can't carry becomes `null`, and the writer
        // has to notice before it writes rather than after.
        let (path, hash) = enqueue_revive(&directory, &record, "nonfinite", false, "claimed");
        let mut action =
            action_snapshot(&directory, None, &record.incident, "nonfinite", &hash).unwrap();
        action.status = "done".to_owned();
        action.detail = "revive completed".to_owned();
        action.verify_ok = Some(true);
        action.finished_at = Some(f64::NAN);
        let marker = action_running_marker_path(&directory, &record.incident, "nonfinite");
        fs::write(&marker, "nonfinite\n").unwrap();
        let before = fs::read(&path).unwrap();
        assert!(!write_action_receipt(&directory, &action).unwrap());
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "an unreadable receipt landed"
        );
        assert!(marker.exists(), "an unreadable receipt removed the marker");
        assert_eq!(read_action_request(&path).unwrap().receipt, None);

        // A fresh request can cross the bound on its unbounded
        // requester alone, and creating it would leave the caller
        // polling a file no snapshot can see.
        let request = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "too-large",
            &TeamAction::Facts,
            false,
            RequesterRecord {
                kind: "other".to_owned(),
                label: "z".repeat(DRIVER_DOCUMENT_LIMIT),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        let error = enqueue_action(&directory, &request)
            .unwrap_err()
            .to_string();
        assert!(error.contains("team act request limit"), "{error}");
        assert!(
            !action_request_path(&directory, &record.incident, "too-large").exists(),
            "the oversized request was created"
        );

        // State saves exactly at the bound and loads back, then one
        // byte more refuses by name and leaves that record standing.
        let mut exact = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        exact.last_error = Some(String::new());
        exact.sync_mirrors(100.0);
        let value = serde_json::to_value(&exact).unwrap();
        let padding = DRIVER_DOCUMENT_LIMIT - driver_document_len(&value).unwrap();
        exact.last_error = Some("x".repeat(padding));
        save_record(&directory, &mut exact, 100.0).unwrap();
        let state = directory.join("state.json");
        let before = fs::read(&state).unwrap();
        assert_eq!(before.len(), DRIVER_DOCUMENT_LIMIT);
        assert_eq!(
            load_record(&directory, &registry)
                .unwrap()
                .unwrap()
                .last_error
                .map(|error| error.len()),
            Some(padding)
        );
        exact.last_error.as_mut().unwrap().push('x');
        let error = save_record(&directory, &mut exact, 100.0)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&state.display().to_string()), "{error}");
        assert!(error.contains("driver state limit"), "{error}");
        assert!(fs::read(&state).unwrap() == before, "the save overwrote it");
        assert_eq!(
            load_record(&directory, &registry)
                .unwrap()
                .unwrap()
                .last_error
                .map(|error| error.len()),
            Some(padding),
            "the prior state no longer loads"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_same_boot_manager_restart_closes_stale_epoch_work() {
        // #3437 review. Incident identity is boot-scoped, so closeout
        // skipped every action after a user-manager restart, recovery
        // requeued a marked running revive, and the queue refused it
        // for a stale epoch — a claim that the effect never fired,
        // although nobody can prove that. The target is incident and
        // epoch together now, and recovery learned the same rule,
        // because a marked request can arrive after another driver
        // has already moved the epoch.
        let facts = |incident: &str, epoch: Value, request_id: &str| {
            new_action_request(
                incident,
                epoch,
                request_id,
                &TeamAction::Facts,
                false,
                RequesterRecord {
                    kind: "agent".to_owned(),
                    label: "test".to_owned(),
                    proof: "claimed".to_owned(),
                },
                100.0,
            )
            .unwrap()
        };
        let root = temp_root("manager-restart");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record =
            DriverRecord::new(&registry, &epoch("boot-a", Some("invocation:m1")), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let queued_path = queued_revive(&directory, &mut record, "old-queued", false);
        let running_path = queued_revive(&directory, &mut record, "old-running", false);
        record
            .actions
            .iter_mut()
            .find(|action| action.request_id == "old-running")
            .unwrap()
            .status = "running".to_owned();
        let marker = action_running_marker_path(&directory, &incident, "old-running");
        fs::write(&marker, "old-running\n").unwrap();
        queued_revive(&directory, &mut record, "old-terminal", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "old-terminal")
                .unwrap();
            action.status = "done".to_owned();
            action.detail = "revive completed".to_owned();
            action.verify_ok = Some(true);
            action.finished_at = Some(101.0);
            merge_custody_into_action(action, &["terminal-1".to_owned()], &[], &[]);
        }
        // Bound and receipted, so staying put is the same-incident
        // rule rather than a ledger that couldn't answer.
        let terminal = stored_action(&record, "old-terminal").clone();
        assert!(write_action_receipt(&directory, &terminal).unwrap());
        save_record(&directory, &mut record, 100.0).unwrap();
        // Current-epoch work in the same incident: the one shape a
        // transition mustn't close.
        let current = epoch("boot-a", Some("invocation:m2"));
        enqueue_action(
            &directory,
            &facts(&incident, current.as_json(), "current-facts"),
        )
        .unwrap();

        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["queued-1".to_owned()]);
        fake.planned_custody.push_back(vec!["running-1".to_owned()]);
        fake.planned_damage.push_back(Vec::new());
        fake.planned_damage
            .push_back(vec!["the running copy couldn't be read".to_owned()]);
        let host = FakeHost {
            user_manager: Some("invocation:m2".to_owned()),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.incident, incident, "the incident moved: {record:?}");
        assert_eq!(record.boot_id, "boot-a", "{record:?}");
        assert_eq!(record.epoch, current.as_json(), "{record:?}");
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        let queued = stored_action(&record, "old-queued");
        assert_eq!(queued.status, "refused", "{queued:?}");
        assert_eq!(queued.detail, "stale epoch", "{queued:?}");
        assert_eq!(queued.orphan_custody_unrestored, ["queued-1"]);
        let running = stored_action(&record, "old-running");
        assert_eq!(running.status, "unknown", "{running:?}");
        assert_eq!(running.detail, "epoch changed while running", "{running:?}");
        assert_eq!(running.orphan_custody_unrestored, ["running-1"]);
        assert_eq!(
            running.orphan_custody_damage,
            ["the running copy couldn't be read"],
            "{running:?}"
        );
        assert_eq!(running.warnings.len(), 2, "{running:?}");
        let terminal = stored_action(&record, "old-terminal");
        assert_eq!(terminal.status, "done", "{terminal:?}");
        assert_eq!(terminal.orphan_custody_unrestored, ["terminal-1"]);
        assert_eq!(stored_action(&record, "current-facts").status, "done");
        assert!(!marker.exists());
        for (path, status, ids) in [
            (&queued_path, "refused", "queued-1"),
            (&running_path, "unknown", "running-1"),
        ] {
            let document = json_document(path);
            assert_eq!(document["receipt"]["status"], status, "{document}");
            assert_eq!(
                document["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
            assert_eq!(
                document["receipt"]["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
        }
        let document = json_document(&running_path);
        assert_eq!(
            document["receipt"]["orphan_custody_damage"],
            json!(["the running copy couldn't be read"]),
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();

        // The same marked revive arriving after the transition, inside
        // an effect, so no closeout ever sees it and only recovery can
        // answer. A stale entry too damaged to type stands beside it:
        // it can't plan, and its stored custody still rides along.
        let root = temp_root("manager-restart-mid-run");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record =
            DriverRecord::new(&registry, &epoch("boot-a", Some("invocation:m2")), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        enqueue_action(&directory, &facts(&incident, record.epoch.clone(), "first")).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let mut invalid = record.actions[0].clone();
        invalid.request_id = "stale-invalid".to_owned();
        invalid.epoch = epoch("boot-a", Some("invocation:m1")).as_json();
        invalid.action = json!({"action": "revive", "agent": ""});
        invalid.status = "running".to_owned();
        merge_custody_into_action(
            &mut invalid,
            &["stored-1".to_owned()],
            &["the stored copy couldn't be read".to_owned()],
            &[],
        );
        record.actions.push(invalid);
        save_record(&directory, &mut record, 100.0).unwrap();
        let stale = new_action_request(
            &incident,
            epoch("boot-a", Some("invocation:m1")).as_json(),
            "stale-marked",
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        let stale_path = action_request_path(&directory, &incident, "stale-marked");
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["stale-1".to_owned()]);
        fake.planned_damage
            .push_back(vec!["the stale copy couldn't be read".to_owned()]);
        fake.marked_request_in_act = Some((directory.clone(), stale));
        let host = FakeHost {
            user_manager: Some("invocation:m2".to_owned()),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        let stale = stored_action(&record, "stale-marked");
        assert_eq!(stale.status, "unknown", "{stale:?}");
        assert_eq!(stale.detail, "epoch changed while running", "{stale:?}");
        assert_eq!(stale.orphan_custody_unrestored, ["stale-1"]);
        assert_eq!(
            stale.orphan_custody_damage,
            ["the stale copy couldn't be read"]
        );
        let document = json_document(&stale_path);
        assert_eq!(document["receipt"]["status"], "unknown", "{document}");
        assert_eq!(
            document["orphan_custody_unrestored"],
            json!(["stale-1"]),
            "{document}"
        );
        assert_eq!(
            document["receipt"]["orphan_custody_damage"],
            json!(["the stale copy couldn't be read"]),
            "{document}"
        );
        assert!(!action_running_marker_path(&directory, &incident, "stale-marked").exists());
        let invalid = stored_action(&record, "stale-invalid");
        assert_eq!(invalid.status, "unknown", "{invalid:?}");
        assert_eq!(invalid.detail, "epoch changed while running", "{invalid:?}");
        assert_eq!(invalid.orphan_custody_unrestored, ["stored-1"]);
        assert_eq!(
            invalid.orphan_custody_damage,
            ["the stored copy couldn't be read"],
            "{invalid:?}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reconcile_judges_request_names_before_opening_them() {
        // #3437 review. Reconcile read every directory entry and only
        // then asked whether the name was canonical, so a stray FIFO
        // blocked the driver outright. A name check alone wouldn't
        // have covered a canonical FIFO, which snapshots, both
        // writers, the enqueue-conflict check and the
        // load merge all open too, so the reader opens nonblocking and
        // requires a regular file through that descriptor. There's no
        // timeout here on purpose: returning is the condition.
        let root = temp_root("canonical-names");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        // A genuine dotted id, which lives at `<incident>-a.json.json`
        // and proves the name parser didn't trade the hang for a
        // narrower grammar than enqueue accepts.
        let (dotted_path, dotted_hash) =
            enqueue_revive(&directory, &record, "a.json", false, "claimed");
        assert!(
            dotted_path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-a.json.json"),
            "{dotted_path:?}"
        );
        let actions = actions_dir(&directory);
        let make_fifo = |path: &Path| {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: `name` is a valid NUL-terminated path, and mkfifo
            // only creates the node.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
        };
        let other = if incident.starts_with('0') {
            "111111111111"
        } else {
            "000000000000"
        };
        make_fifo(&actions.join("stray.json"));
        make_fifo(&actions.join(format!("{other}-stray.json")));
        make_fifo(&action_request_path(&directory, &incident, "pipe"));
        std::os::unix::fs::symlink(
            action_request_path(&directory, &incident, "pipe"),
            action_request_path(&directory, &incident, "linked-pipe"),
        )
        .unwrap();
        fs::create_dir(action_request_path(&directory, &incident, "directory")).unwrap();
        // Canonical in name, another request in contents.
        fs::copy(
            &dotted_path,
            action_request_path(&directory, &incident, "impostor"),
        )
        .unwrap();
        fs::write(
            action_running_marker_path(&directory, &incident, "a.json"),
            "a.json\n",
        )
        .unwrap();

        let mut standing = record.clone();
        reconcile_action_requests(&directory, &mut standing);
        assert_eq!(standing.actions.len(), 1, "{standing:?}");
        assert_eq!(standing.actions[0].request_id, "a.json", "{standing:?}");
        assert_eq!(standing.actions[0].action_sha256, dotted_hash);
        assert_eq!(standing.actions[0].status, "running", "{standing:?}");
        // The other readers of a canonical pipe answer rather than wait.
        assert_eq!(
            action_snapshot(&directory, None, &incident, "pipe", &dotted_hash),
            None
        );
        assert_eq!(
            action_snapshot(&directory, None, &incident, "directory", &dotted_hash),
            None
        );
        let pipe_request = new_action_request(
            &incident,
            record.epoch.clone(),
            "pipe",
            &TeamAction::Facts,
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        assert!(
            enqueue_action(&directory, &pipe_request).is_err(),
            "a canonical FIFO accepted a request"
        );
        // And the bound merge load makes for every entry doesn't move the
        // hang there: the bound file isn't a request, so the entry
        // judges unknown on its own.
        let mut bogus = standing.actions[0].clone();
        bogus.request_id = "pipe".to_owned();
        bogus.status = "sideways".to_owned();
        record.actions = vec![bogus];
        save_record(&directory, &mut record, 100.0).unwrap();
        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(loaded.actions[0].status, "unknown", "{loaded:?}");

        // The state file itself was the reader this rule hadn't
        // reached. A pipe under its name refuses by name rather than
        // waiting for a writer or reading as no record at all, which
        // a fresh driver would then replace silently. A directory
        // and a link to a pipe answer the same way, while a link to
        // the regular record still loads and a dangling one is just
        // absence.
        let state = directory.join("state.json");
        let saved = directory.join("state.saved");
        fs::rename(&state, &saved).unwrap();
        make_fifo(&state);
        let error = load_record(&directory, &registry).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_file(&state).unwrap();
        std::os::unix::fs::symlink(action_request_path(&directory, &incident, "pipe"), &state)
            .unwrap();
        let error = load_record(&directory, &registry).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_file(&state).unwrap();
        fs::create_dir(&state).unwrap();
        let error = load_record(&directory, &registry).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_dir(&state).unwrap();
        std::os::unix::fs::symlink(&saved, &state).unwrap();
        assert_eq!(
            load_record(&directory, &registry).unwrap().unwrap().actions,
            loaded.actions
        );
        fs::remove_file(&state).unwrap();
        std::os::unix::fs::symlink(directory.join("never-written"), &state).unwrap();
        assert_eq!(load_record(&directory, &registry).unwrap(), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn retracted_custody_stays_retracted_and_damage_survives_without_ids() {
        // #3437 review. The driver saves a plan's union durably before
        // the revive runs, the dead candidate's copy included, and
        // every merge unioned ids back in — so an abandonment couldn't
        // take that candidate out of the receipt by any means, on
        // success or on failure. Damage had nowhere to go at all,
        // since the plan, the standing reading and the outcome each
        // kept only ids. Damage and retractions persist in state, in
        // the request file's progress and in the receipt now, and one
        // merge rule filters and rebuilds them for every source.
        let root = temp_root("custody-retracted");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();

        // Damage with no ids at all. The progress write used to return
        // early on an empty set, so this is the case that proves it
        // writes: the receipt writer never touches progress, which
        // leaves the top-level sentences with only one way in.
        let path = queued_revive(&directory, &mut record, "damage-only", true);
        fake.planned_custody.push_back(Vec::new());
        fake.planned_damage
            .push_back(vec!["the only carry copy couldn't be read".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let action = stored_action(&record, "damage-only");
        assert!(action.orphan_custody_unrestored.is_empty(), "{action:?}");
        assert_eq!(
            action.orphan_custody_damage,
            ["the only carry copy couldn't be read"],
            "{action:?}"
        );
        assert_eq!(action.warnings.len(), 1, "{action:?}");
        assert!(
            action.warnings[0].contains("may stand unnamed"),
            "{action:?}"
        );
        assert!(!action.warnings[0].contains("except"), "{action:?}");
        let document = json_document(&path);
        assert_eq!(
            document["orphan_custody_damage"],
            json!(["the only carry copy couldn't be read"]),
            "damage-only progress didn't write: {document}"
        );
        assert!(
            document.get("orphan_custody_unrestored").is_none(),
            "{document}"
        );
        assert_eq!(
            document["receipt"]["orphan_custody_damage"],
            json!(["the only carry copy couldn't be read"]),
            "{document}"
        );
        assert!(
            document["receipt"]["warnings"]
                .to_string()
                .contains("may stand unnamed"),
            "{document}"
        );

        // A plan that saved the candidate, then a revive that abandoned
        // it, found a settle the plan hadn't seen, and met damage from
        // both readings, one sentence of it twice.
        let path = queued_revive(&directory, &mut record, "abandoned", false);
        fake.planned_custody
            .push_back(vec!["old-1".to_owned(), "candidate-9".to_owned()]);
        fake.planned_damage
            .push_back(vec!["the journal list couldn't be read".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_unrestored: vec!["old-1".to_owned(), "old-2".to_owned()],
            orphan_custody_damage: vec![
                "the journal list couldn't be read".to_owned(),
                "the record couldn't be read".to_owned(),
            ],
            orphan_custody_retracted: vec!["candidate-9".to_owned()],
            custody_report: Some(custody_report(&["old-1", "old-2"])),
            ..done_outcome("revive completed")
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let action = stored_action(&record, "abandoned");
        assert_eq!(action.status, "done", "{action:?}");
        assert_eq!(action.orphan_custody_unrestored, ["old-1", "old-2"]);
        assert_eq!(
            action.orphan_custody_damage,
            [
                "the journal list couldn't be read",
                "the record couldn't be read"
            ],
            "{action:?}"
        );
        assert_eq!(action.orphan_custody_retracted, ["candidate-9"]);
        assert_eq!(action.warnings.len(), 2, "{action:?}");
        assert!(
            action.warnings[0].contains("except old-1, old-2"),
            "{action:?}"
        );
        assert!(!action.warnings[0].contains("candidate-9"), "{action:?}");
        assert!(
            action.warnings[1].contains("may stand unnamed"),
            "{action:?}"
        );
        let document = json_document(&path);
        for row in [&document, &document["receipt"]] {
            assert_eq!(
                row["orphan_custody_unrestored"],
                json!(["old-1", "old-2"]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_retracted"],
                json!(["candidate-9"]),
                "{row}"
            );
            assert_eq!(
                row["orphan_custody_damage"],
                json!([
                    "the journal list couldn't be read",
                    "the record couldn't be read"
                ]),
                "{row}"
            );
        }

        // The progress write after the outcome is best-effort, so a
        // failed one leaves the plan's progress standing in the file
        // beside a receipt that retracts part of it. Putting that
        // exact stale progress back is what proves the receipt's
        // retraction filters the file, rather than the progress write
        // having quietly done the work first.
        let hash = stored_action(&record, "abandoned").action_sha256.clone();
        let incident = record.incident.clone();
        let mut stale = json_document(&path);
        stale["orphan_custody_unrestored"] = json!(["old-1", "candidate-9"]);
        stale["orphan_custody_damage"] = json!(["the journal list couldn't be read"]);
        stale
            .as_object_mut()
            .unwrap()
            .remove("orphan_custody_retracted");
        fs::write(&path, stale.to_string()).unwrap();
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let rebuilt = stored_action(&lost, "abandoned");
        assert_eq!(
            rebuilt.orphan_custody_unrestored,
            ["old-1", "old-2"],
            "the candidate came back from the request file: {rebuilt:?}"
        );
        assert_eq!(rebuilt.orphan_custody_retracted, ["candidate-9"]);
        assert_eq!(rebuilt.orphan_custody_damage.len(), 2, "{rebuilt:?}");
        assert!(!rebuilt.warnings[0].contains("candidate-9"), "{rebuilt:?}");
        // A snapshot answers the same way, and so does a merge into an
        // entry that still holds the candidate, since both go through
        // the one rule.
        let snapshot = action_snapshot(&directory, None, &incident, "abandoned", &hash).unwrap();
        assert_eq!(snapshot.orphan_custody_unrestored, ["old-1", "old-2"]);
        let mut holding = snapshot;
        holding.status = "running".to_owned();
        holding.orphan_custody_unrestored = vec!["candidate-9".to_owned()];
        holding.orphan_custody_damage = Vec::new();
        holding.orphan_custody_retracted = Vec::new();
        holding.warnings = Vec::new();
        let mut standing = record.clone();
        standing.actions = vec![holding];
        let merged =
            action_snapshot(&directory, Some(&standing), &incident, "abandoned", &hash).unwrap();
        assert_eq!(
            merged.orphan_custody_unrestored,
            ["old-1", "old-2"],
            "{merged:?}"
        );
        assert_eq!(merged.warnings.len(), 2, "{merged:?}");

        // A retraction that empties the set doesn't take the damage
        // with it, in state, in progress or in the receipt a lost
        // entry rebuilds from.
        let path = queued_revive(&directory, &mut record, "emptied", false);
        fake.planned_custody
            .push_back(vec!["candidate-7".to_owned()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_damage: vec!["the old copy couldn't be read".to_owned()],
            orphan_custody_retracted: vec!["candidate-7".to_owned()],
            ..unknown_revive()
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let document = json_document(&path);
        assert!(
            document.get("orphan_custody_unrestored").is_none(),
            "{document}"
        );
        assert_eq!(
            document["orphan_custody_damage"],
            json!(["the old copy couldn't be read"]),
            "{document}"
        );
        assert_eq!(document["orphan_custody_retracted"], json!(["candidate-7"]));
        let mut lost = record.clone();
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        for standing in [&record, &lost] {
            let action = stored_action(standing, "emptied");
            assert_eq!(action.status, "unknown", "{action:?}");
            assert!(action.orphan_custody_unrestored.is_empty(), "{action:?}");
            assert_eq!(
                action.orphan_custody_damage,
                ["the old copy couldn't be read"]
            );
            assert_eq!(action.orphan_custody_retracted, ["candidate-7"]);
            assert_eq!(action.warnings.len(), 1, "{action:?}");
            assert!(
                action.warnings[0].contains("may stand unnamed"),
                "{action:?}"
            );
        }

        // A lane that moved to another generation while the revive
        // ran. Its answer names no ids and no damage of its own, and
        // its retractions cover only the dead candidate, so a plain
        // union would leave the rest of the planned set standing
        // beside the winner. The core retracts everything the action
        // holds instead, which is also what makes the effect durable
        // once the in-memory flag is gone. Planned damage stays,
        // and a real carry sentence names the prompt it choked on,
        // so this one does too: an assertion that the warnings
        // don't mention `old-1` would only prove the fake was polite.
        // No persisted list could retract a sentence, and clearing
        // it would only let stale progress return it below. What the
        // replacement does clear is the structured set and the note
        // quoting prompts as unrestored.
        let damage = "the unrestored replace queue custody carry \
                      /registry/custody/sha256:0123456789ab.unrestored.json can't be used \
                      (prompt old-1 stands in it twice); it stands as it was, \
                      and nothing finished past it"
            .to_owned();
        let path = queued_revive(&directory, &mut record, "replaced", false);
        fake.planned_custody
            .push_back(vec!["old-1".to_owned(), "candidate-9".to_owned()]);
        fake.planned_damage.push_back(vec![damage.clone()]);
        fake.act_outcomes.push_back(ActionOutcome {
            orphan_custody_retracted: vec!["candidate-9".to_owned()],
            orphan_custody_replaced: true,
            ..unknown_revive()
        });
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let action = stored_action(&record, "replaced");
        assert_eq!(action.status, "unknown", "{action:?}");
        assert!(
            action.orphan_custody_unrestored.is_empty(),
            "the planned set stood beside the winner: {action:?}"
        );
        assert_eq!(action.orphan_custody_retracted, ["candidate-9", "old-1"]);
        assert_eq!(
            action.orphan_custody_damage,
            [damage.as_str()],
            "{action:?}"
        );
        assert_eq!(action.warnings.len(), 1, "{action:?}");
        assert!(
            action.warnings[0].contains("may stand unnamed"),
            "{action:?}"
        );
        // No note quotes a prompt as unrestored, while the damage
        // sentence keeps naming the one it choked on.
        assert!(
            !action.warnings[0].contains("settled first, except"),
            "{action:?}"
        );
        assert!(
            action.warnings[0].contains("prompt old-1 stands in it twice"),
            "{action:?}"
        );
        let document = json_document(&path);
        for row in [&document, &document["receipt"]] {
            assert!(row.get("orphan_custody_unrestored").is_none(), "{row}");
            assert_eq!(
                row["orphan_custody_retracted"],
                json!(["candidate-9", "old-1"]),
                "{row}"
            );
            assert_eq!(row["orphan_custody_damage"], json!([damage]), "{row}");
        }
        assert!(
            !document["receipt"]["warnings"]
                .to_string()
                .contains("settled first, except"),
            "{document}"
        );
        assert!(
            document["receipt"]["warnings"]
                .to_string()
                .contains("prompt old-1 stands in it twice"),
            "{document}"
        );

        // The failed-progress shape again: the plan's progress stands
        // in the file, with no retractions of its own, beside a
        // receipt that retracts all of it. Neither reconcile nor a
        // snapshot may bring a prompt back.
        let hash = stored_action(&record, "replaced").action_sha256.clone();
        let mut stale = json_document(&path);
        stale["orphan_custody_unrestored"] = json!(["old-1", "candidate-9"]);
        stale
            .as_object_mut()
            .unwrap()
            .remove("orphan_custody_retracted");
        fs::write(&path, stale.to_string()).unwrap();
        let mut lost = record;
        lost.actions.clear();
        reconcile_action_requests(&directory, &mut lost);
        let rebuilt = stored_action(&lost, "replaced");
        assert!(
            rebuilt.orphan_custody_unrestored.is_empty(),
            "stale progress returned the planned set: {rebuilt:?}"
        );
        assert_eq!(rebuilt.orphan_custody_retracted, ["candidate-9", "old-1"]);
        assert_eq!(
            rebuilt.orphan_custody_damage,
            [damage.as_str()],
            "{rebuilt:?}"
        );
        assert_eq!(rebuilt.warnings.len(), 1, "{rebuilt:?}");
        let snapshot = action_snapshot(&directory, None, &incident, "replaced", &hash).unwrap();
        assert!(
            snapshot.orphan_custody_unrestored.is_empty(),
            "{snapshot:?}"
        );
        assert_eq!(snapshot.orphan_custody_retracted, ["candidate-9", "old-1"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[derive(Default)]
    struct Fake {
        missing: bool,
        lead_up: bool,
        detect_calls: usize,
        restore_calls: usize,
        verifies: VecDeque<VerifyOutcome>,
        queued: Vec<(String, String)>,
        queue_fails: bool,
        escalations: VecDeque<EscalationOutcome>,
        escalate_calls: Vec<bool>,
        manifests: VecDeque<Value>,
        manifest_verifies: VecDeque<Value>,
        act_outcomes: VecDeque<ActionOutcome>,
        acted: Vec<TeamAction>,
        crash: Option<&'static str>,
        /// A crash to arm once an action has run, so a test can fail
        /// the verify-after rather than the manifest before it.
        crash_after_act: Option<&'static str>,
        /// What each action's dry-run plan names as unrestored.
        planned_custody: VecDeque<Vec<String>>,
        /// What each plan's readings couldn't use, beside the set
        /// above on the same terms.
        planned_damage: VecDeque<Vec<String>>,
        /// Whether each action's plan was blocked, beside the set
        /// above so existing pushes keep meaning an ordinary plan.
        planned_blocked: VecDeque<bool>,
        /// The driver directory and request file consumption should
        /// read at the moment the core calls it.
        custody_paths: Option<(PathBuf, PathBuf)>,
        /// Each report the core handed back, with `state.json` and
        /// the request file as they stood at that moment. Asserting
        /// only that consumption happened wouldn't distinguish
        /// consuming after the save from consuming inside the effect.
        consumed_custody: Vec<(crate::subagents::ReportedOrphanCustody, Value, Value)>,
        /// Make the outcome save fail from inside the next effect, by
        /// replacing `state.json` with a directory the atomic rename
        /// can't land on.
        break_state_in_act: bool,
        /// The mode each manifest should leave `actions/` in, one
        /// entry per call, so a test can make the ledger unwritable
        /// for exactly the progress write that follows and writable
        /// again for the terminal receipt.
        actions_modes_in_manifest: VecDeque<Option<u32>>,
        /// The same, from inside the next effect.
        actions_mode_in_act: Option<u32>,
        /// The same, from inside the next plan. A manifest failure
        /// crashes before its mode applies, so this is the only hook
        /// that can make the ledger unwritable between an early
        /// finish's plan and its terminal receipt.
        actions_mode_in_plan: Option<u32>,
        /// Kill the driver outright inside the next effect, as a
        /// reboot during a revive or its drain would: no error
        /// return, no receipt, and only the saved state remains.
        kill_in_act: bool,
        /// The same kill, armed by the effect for the manifest that
        /// follows it, so it lands in the verify-after.
        kill_after_act: bool,
        kill_next_manifest: bool,
        /// Enqueue this request, marker and all, from inside the
        /// next effect: a request that lands after the run's
        /// startup reconcile, so only a later fold ever sees it.
        marked_request_in_act: Option<(PathBuf, ActionRequestFile)>,
        /// The same landing for several requests at once, each with
        /// whether a marker stands beside it, so an old incident's
        /// queued and marked work can arrive inside one effect.
        requests_in_act: Vec<(PathBuf, ActionRequestFile, bool)>,
        /// The host's two clocks, with the seconds one action and
        /// one plan each take: how a bounded run's in-flight unit
        /// overruns its deadline without any real time passing.
        /// Taking time moves both, as it would on a real host.
        clock: Option<std::rc::Rc<Cell<f64>>>,
        elapsed: Option<std::rc::Rc<Cell<Duration>>>,
        advance_in_act: f64,
        advance_in_plan: f64,
        /// A wall-clock jump inside the next action, spent once.
        /// Elapsed time doesn't notice it, so neither should a
        /// bounded run's deadline.
        wall_clock_jump_in_act: f64,
    }
    impl Fake {
        fn fake_manifest(record: &DriverRecord, ok: bool) -> Value {
            json!({
                "schema": "agentctl-team-manifest/v1",
                "registry": record.registry,
                "coordinator": "coord",
                "desired": ["coord", "lane"],
                "ok": ok,
                "agents": [
                    {"name": "coord", "native_session_present": true},
                    {"name": "lane", "native_session_present": true},
                ],
                "units": [{"name": "bridge.service", "active": ok, "held": false}],
                "verify": {
                    "schema": "agentctl-team-verify/v1",
                    "ok": ok,
                    "desired": ["coord", "lane"],
                    "checks": [
                        {"name": "desired-live", "status": if ok { "pass" } else { "fail" }, "subject": "coord"},
                        {"name": "units-bridges", "status": if ok { "pass" } else { "fail" }, "subject": "bridge chat"},
                        {"name": "pane-at-prompt", "status": "pass", "subject": "lane"},
                        {"name": "coordinator-ack", "status": if ok { "pass" } else { "fail" }, "subject": "coord"},
                    ],
                },
            })
        }

        fn maybe_crash(&mut self, name: &'static str) -> Result<()> {
            if self.crash == Some(name) {
                self.crash = None;
                return Err(fail("simulated crash"));
            }
            Ok(())
        }

        fn advance(&self, seconds: f64) {
            if let Some(clock) = &self.clock {
                clock.set(clock.get() + seconds);
            }
            if let Some(elapsed) = &self.elapsed {
                elapsed.set(elapsed.get() + Duration::from_secs_f64(seconds));
            }
        }

        fn chmod_actions(&self, mode: Option<u32>) {
            use std::os::unix::fs::PermissionsExt;

            let Some(mode) = mode else { return };
            let directory = self
                .custody_paths
                .as_ref()
                .expect("the directory whose actions should change mode")
                .0
                .clone();
            fs::set_permissions(actions_dir(&directory), fs::Permissions::from_mode(mode)).unwrap();
        }
    }
    impl DriverEffects for Fake {
        fn detect(&mut self, _record: &DriverRecord) -> Result<DetectOutcome> {
            self.detect_calls += 1;
            Ok(DetectOutcome {
                missing: self.missing,
                lead_up: self.lead_up,
                detail: if self.missing {
                    "missing".to_owned()
                } else {
                    String::new()
                },
            })
        }
        fn restore(&mut self, _record: &DriverRecord) -> Result<Value> {
            self.maybe_crash("restore")?;
            self.restore_calls += 1;
            self.missing = false;
            Ok(json!({"complete": true}))
        }
        fn verify(&mut self, _record: &DriverRecord) -> Result<VerifyOutcome> {
            self.maybe_crash("verify")?;
            Ok(self.verifies.pop_front().expect("scripted verify outcome"))
        }
        fn queue_handoff(&mut self, _record: &DriverRecord, text: &str, id: &str) -> Result<()> {
            self.maybe_crash("queue")?;
            if self.queue_fails {
                return Err(fail("queue refused"));
            }
            self.queued.push((id.to_owned(), text.to_owned()));
            Ok(())
        }
        fn escalate(
            &mut self,
            _record: &DriverRecord,
            _text: &str,
            resolved: bool,
        ) -> Result<EscalationOutcome> {
            self.maybe_crash("escalate")?;
            self.escalate_calls.push(resolved);
            Ok(self
                .escalations
                .pop_front()
                .unwrap_or(EscalationOutcome::Delivered))
        }
        fn manifest(&mut self, record: &DriverRecord) -> Result<ManifestOutcome> {
            if self.kill_next_manifest {
                self.kill_next_manifest = false;
                panic!("injected driver kill in the verify-after");
            }
            self.maybe_crash("manifest")?;
            let mode = self.actions_modes_in_manifest.pop_front().flatten();
            self.chmod_actions(mode);
            let manifest = self
                .manifests
                .pop_front()
                .unwrap_or_else(|| Self::fake_manifest(record, !self.missing));
            let verify = self
                .manifest_verifies
                .pop_front()
                .unwrap_or_else(|| manifest["verify"].clone());
            Ok(ManifestOutcome { manifest, verify })
        }
        fn planned_unrestored_custody(
            &mut self,
            _record: &DriverRecord,
            _action: &TeamAction,
        ) -> crate::subagents::PlannedOrphanCustody {
            self.advance(self.advance_in_plan);
            let mode = self.actions_mode_in_plan.take();
            self.chmod_actions(mode);
            crate::subagents::PlannedOrphanCustody {
                unrestored: self.planned_custody.pop_front().unwrap_or_default(),
                damage: self.planned_damage.pop_front().unwrap_or_default(),
                blocked: self.planned_blocked.pop_front().unwrap_or_default(),
                retired: Vec::new(),
            }
        }
        fn consume_saved_custody(&mut self, report: &crate::subagents::ReportedOrphanCustody) {
            let (state, request) = match &self.custody_paths {
                Some((directory, request)) => {
                    let read = |path: &Path| -> Value {
                        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
                    };
                    (read(&directory.join("state.json")), read(request))
                }
                None => (Value::Null, Value::Null),
            };
            self.consumed_custody.push((report.clone(), state, request));
        }
        fn act(
            &mut self,
            _record: &DriverRecord,
            action: &TeamAction,
            _manifest: &Value,
            _requester: &RequesterRecord,
        ) -> Result<ActionOutcome> {
            self.maybe_crash("act")?;
            self.advance(self.advance_in_act);
            let jump = std::mem::take(&mut self.wall_clock_jump_in_act);
            if let Some(clock) = &self.clock {
                clock.set(clock.get() + jump);
            }
            self.acted.push(action.clone());
            let mode = self.actions_mode_in_act.take();
            self.chmod_actions(mode);
            if self.kill_in_act {
                self.kill_in_act = false;
                panic!("injected driver kill in the effect");
            }
            if self.break_state_in_act {
                self.break_state_in_act = false;
                let directory = self
                    .custody_paths
                    .as_ref()
                    .expect("the directory whose state should break")
                    .0
                    .clone();
                fs::remove_file(directory.join("state.json")).unwrap();
                fs::create_dir(directory.join("state.json")).unwrap();
            }
            if self.kill_after_act {
                self.kill_after_act = false;
                self.kill_next_manifest = true;
            }
            if let Some(crash) = self.crash_after_act.take() {
                self.crash = Some(crash);
            }
            if let Some((directory, request)) = self.marked_request_in_act.take() {
                enqueue_action(&directory, &request).unwrap();
                fs::write(
                    action_running_marker_path(&directory, &request.incident, &request.request_id),
                    format!("{}\n", request.request_id),
                )
                .unwrap();
            }
            for (directory, request, marked) in std::mem::take(&mut self.requests_in_act) {
                enqueue_action(&directory, &request).unwrap();
                if marked {
                    fs::write(
                        action_running_marker_path(
                            &directory,
                            &request.incident,
                            &request.request_id,
                        ),
                        format!("{}\n", request.request_id),
                    )
                    .unwrap();
                }
            }
            Ok(self
                .act_outcomes
                .pop_front()
                .unwrap_or_else(|| ActionOutcome {
                    status: "done".to_owned(),
                    detail: "fake action done".to_owned(),
                    escalation: None,
                    kill: None,
                    orphan_custody_unrestored: Vec::new(),
                    orphan_custody_damage: Vec::new(),
                    orphan_custody_retracted: Vec::new(),
                    retired_switch_journals: Vec::new(),
                    orphan_custody_replaced: false,
                    custody_report: None,
                }))
        }
    }

    fn vreport(fails: &[&str], held: bool) -> Value {
        let mut checks: Vec<Value> = fails
            .iter()
            .map(|name| json!({"name": name, "status": "fail", "subject": "lane", "evidence": "bad", "fix": "fix it"}))
            .collect();
        if held {
            checks.push(json!({"name": "units-bridges", "status": "held", "subject": "unit", "evidence": "held (pin: window)", "fix": null}));
        }
        json!({"schema": "agentctl-team-verify/v1", "ok": fails.is_empty(), "checks": checks})
    }
    fn vpass(lead_up: bool) -> VerifyOutcome {
        VerifyOutcome {
            report: vreport(&[], false),
            lead_up,
            ack_deadline: None,
        }
    }
    fn vfail(names: &[&str], lead_up: bool, ack_deadline: Option<f64>) -> VerifyOutcome {
        VerifyOutcome {
            report: vreport(names, false),
            lead_up,
            ack_deadline,
        }
    }
    fn test_options(root: &Path) -> DriverOptions {
        DriverOptions {
            state_dir: Some(root.join("state")),
            lead: Some("coord".to_owned()),
            hostname: "host-a".to_owned(),
            wake_argv: vec![
                "/bin/agentctl".to_owned(),
                "team".to_owned(),
                "kick".to_owned(),
            ],
            ..DriverOptions::default()
        }
    }
    fn run(root: &Path, host: &FakeHost, fake: &mut Fake) -> Result<DriverRecord> {
        run_until(root, host, fake, None)
    }
    /// Run with a budget of the host's fake elapsed time, counted
    /// from this call. A wall time wouldn't do here any more than
    /// it does in production, since a case has to be able to jump
    /// that clock without moving the deadline.
    fn run_until(
        root: &Path,
        host: &FakeHost,
        fake: &mut Fake,
        budget: Option<Duration>,
    ) -> Result<DriverRecord> {
        // A run that finds the driver lock still held reports the stale
        // record and consumes no effects, so retrying until this run
        // actually drove the machine is safe — and necessary when a
        // just-released lock is not yet visible as free. The guard only
        // reports a hang; having run is the condition.
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut options = test_options(root);
        options.run_deadline = budget.map(|budget| {
            let elapsed = host.elapsed.clone();
            let started = elapsed.get();
            RunDeadline::from_elapsed(
                budget,
                Rc::new(move || elapsed.get().saturating_sub(started)),
            )
        });
        loop {
            let (record, action) = run_with_effects(&root.join("registry"), host, fake, &options)?;
            if action == RunAction::Ran || std::time::Instant::now() >= deadline {
                assert_eq!(action, RunAction::Ran, "the run never drove the machine");
                return Ok(record);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn driver_healthy_noop_then_happy_restore() {
        let root = temp_root("happy");
        let registry = root.join("registry");
        let host = FakeHost::new(1000.0);
        let mut fake = Fake {
            lead_up: true,
            ..Fake::default()
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HEALTHY");
        assert_eq!(fake.restore_calls, 0);
        fake.missing = true;
        fake.verifies.push_back(vpass(true));
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HEALTHY");
        assert_eq!(fake.restore_calls, 1);
        assert_eq!(exit_code(&record), 0);
        let _ = registry;
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_released_driver_lock_is_free_though_a_descriptor_copy_survives() {
        // A child forked while the driver holds its lock shares the
        // lock's open file description until its exec, exactly as a
        // dup'd descriptor does here. Releasing by closing the
        // holder's descriptor alone would keep the flock held for as
        // long as that copy lives, and this test's second try would
        // find it busy; the explicit unlock on drop frees it at once.
        use std::os::fd::AsRawFd;

        let root = temp_root("lock-release");
        let directory = root.join("registry");
        let lock = try_acquire_lock(&directory)
            .expect("acquire")
            .expect("the lock is free");
        let copy = unsafe { libc::dup(lock._file.as_raw_fd()) };
        assert!(copy >= 0, "dup the lock descriptor");
        drop(lock);
        let again = try_acquire_lock(&directory).expect("try again");
        assert!(
            again.is_some(),
            "a surviving descriptor copy still holds the released lock"
        );
        drop(again);
        unsafe { libc::close(copy) };
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_ack_waits_expires_hands_off_then_progresses() {
        let root = temp_root("ack");
        let host = FakeHost::new(1000.0);
        let mut fake = Fake {
            missing: true,
            lead_up: true,
            verifies: VecDeque::from([
                vfail(&["coordinator-ack"], true, Some(2800.0)),
                vfail(&["coordinator-ack"], true, None),
                vpass(true),
                vpass(true),
            ]),
            ..Fake::default()
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "VERIFY");
        assert_eq!(record.deadline, Some(2800.0));
        assert_eq!(exit_code(&record), 75);
        host.now.set(2800.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HANDOFF");
        assert_eq!(record.deadline, Some(4600.0));
        assert_eq!(fake.queued.len(), 1);
        host.now.set(4600.0);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HEALTHY");
        assert_eq!(fake.queued.len(), 1, "one checklist per incident version");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_no_lead_escalates_then_resolves() {
        let root = temp_root("escalate");
        let host = FakeHost::new(1000.0);
        let mut fake = Fake {
            missing: true,
            lead_up: false,
            verifies: VecDeque::from([vfail(&["desired-live"], false, None), vpass(false)]),
            escalations: VecDeque::from([
                EscalationOutcome::Delivered,
                EscalationOutcome::Delivered,
            ]),
            ..Fake::default()
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "ESCALATE");
        assert!(record.escalation.delivered_at.is_some());
        host.now.set(record.deadline.unwrap());
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HEALTHY");
        assert!(record.escalation.resolved_at.is_some());
        assert_eq!(fake.escalate_calls, [false, true]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_handoff_deadline_escalates_with_alarm() {
        let root = temp_root("alarm");
        let host = FakeHost::new(1000.0);
        let mut fake = Fake {
            missing: true,
            lead_up: true,
            verifies: VecDeque::from([
                vfail(&["desired-live"], true, None),
                vfail(&["desired-live"], true, None),
                vfail(&["desired-live"], true, None),
            ]),
            escalations: VecDeque::from([
                EscalationOutcome::Failed("route down".to_owned()),
                EscalationOutcome::Delivered,
            ]),
            ..Fake::default()
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HANDOFF");
        host.now.set(record.deadline.unwrap());
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "ESCALATE");
        let directory =
            prepare_driver_dir(&root.join("registry"), Some(&root.join("state"))).unwrap();
        assert!(
            directory.join("alarm.json").exists(),
            "undelivered writes the alarm"
        );
        host.now.set(record.deadline.unwrap());
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "ESCALATE");
        assert!(record.escalation.delivered_at.is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_alarm_past_its_cap_fails_the_effect_and_stays_pending() {
        // #3043 changed this writer, not the driver's readers: an
        // undelivered detail the alarm cap refuses is the effect's
        // error, with no unreadable alarm completed in its place and
        // the effect still pending for whoever bounds the detail.
        let root = temp_root("alarm-cap");
        let host = FakeHost::new(1000.0);
        let mut fake = Fake {
            missing: true,
            lead_up: true,
            verifies: VecDeque::from([
                vfail(&["desired-live"], true, None),
                vfail(&["desired-live"], true, None),
            ]),
            // The alarm quotes the detail in its text and records it
            // beside that text, so half its cap already crosses it
            // while the driver's own state still reads back.
            escalations: VecDeque::from([EscalationOutcome::Failed("x".repeat(
                usize::try_from(crate::team_escalate::MAX_ALARM_BYTES).unwrap() / 2 + 1024,
            ))]),
            ..Fake::default()
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HANDOFF");
        host.now.set(record.deadline.unwrap());
        let error = run(&root, &host, &mut fake).unwrap_err().to_string();
        assert!(
            error.contains(&format!("{}-byte", crate::team_escalate::MAX_ALARM_BYTES)),
            "{error}"
        );
        let directory =
            prepare_driver_dir(&root.join("registry"), Some(&root.join("state"))).unwrap();
        assert!(
            !directory.join("alarm.json").exists(),
            "no alarm no reader takes"
        );
        let saved = load_record(&directory, &root.join("registry"))
            .unwrap()
            .unwrap();
        assert_eq!(saved.pending_effects.first(), Some(&Effect::WriteAlarm));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_crash_resumes_and_second_runner_only_reports() {
        let root = temp_root("crash");
        let registry = root.join("registry");
        let host = FakeHost::new(1000.0);
        let options = test_options(&root);
        let directory = prepare_driver_dir(&registry, options.state_dir.as_deref()).unwrap();
        // A held lock makes the invocation a pure state report.
        let fresh = DriverRecord::new(&registry, &epoch("boot-a", None), 1000.0);
        let mut fresh = fresh;
        save_record(&directory, &mut fresh, 1000.0).unwrap();
        let held = try_acquire_lock(&directory).unwrap().unwrap();
        let mut fake = Fake::default();
        let (reported, action) = run_with_effects(&registry, &host, &mut fake, &options).unwrap();
        assert_eq!(action, RunAction::AlreadyRunning);
        assert_eq!(fake.detect_calls, 0);
        drop(held);
        // Crash inside restore: the persisted pending launch resumes.
        let mut fake = Fake {
            missing: true,
            lead_up: true,
            verifies: VecDeque::from([vpass(true)]),
            crash: Some("restore"),
            ..Fake::default()
        };
        assert!(run(&root, &host, &mut fake).is_err());
        let saved = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(saved.state, "RESTORE");
        assert_eq!(saved.pending_effects, [Effect::LaunchRestore]);
        let record = run(&root, &host, &mut fake).unwrap();
        assert_eq!(record.state, "HEALTHY");
        assert_eq!(fake.restore_calls, 1);
        let _ = reported;
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn driver_refuses_a_descendant_pid_namespace() {
        let root = temp_root("namespace");
        let host = FakeHost {
            initial_namespace: false,
            ..FakeHost::new(1000.0)
        };
        let mut fake = Fake::default();
        let error = run(&root, &host, &mut fake).unwrap_err().to_string();
        assert!(error.contains("host namespace"), "{error}");
        assert!(!root.join("state/team-drivers").exists());
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn a_marker_without_a_bound_file_closes_unknown_at_closeout() {
        // #3437 review. The marker check sat behind the bound-file
        // read, so queued work beside a marker and a file nobody
        // could bind refused as merely stale. Each shape here goes
        // through a real boot change in its own root, which keeps the
        // scripted plan honest and proves the entry and its marker
        // both stay when the ledger couldn't take the receipt.
        for case in ["missing", "corrupt", "other-id"] {
            let root = temp_root(&format!("marker-unbound-{case}"));
            let registry = root.join("registry");
            let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
            let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
            save_record(&directory, &mut record, 100.0).unwrap();
            let path = queued_revive(&directory, &mut record, "marked", false);
            let incident = record.incident.clone();
            let hash = record.actions[0].action_sha256.clone();
            let marker = action_running_marker_path(&directory, &incident, "marked");
            fs::write(&marker, "marked\n").unwrap();
            match case {
                "missing" => fs::remove_file(&path).unwrap(),
                "corrupt" => fs::write(&path, "{not json").unwrap(),
                _ => {
                    let other = new_action_request(
                        &record.incident,
                        record.epoch.clone(),
                        "other",
                        &TeamAction::Revive {
                            agent: "lane".to_owned(),
                        },
                        false,
                        RequesterRecord {
                            kind: "agent".to_owned(),
                            label: "test".to_owned(),
                            proof: "claimed".to_owned(),
                        },
                        100.0,
                    )
                    .unwrap();
                    fs::write(&path, serde_json::to_string(&other).unwrap()).unwrap();
                }
            }
            save_record(&directory, &mut record, 100.0).unwrap();
            let found =
                action_snapshot(&directory, Some(&record), &incident, "marked", &hash).unwrap();
            assert_eq!(found.status, "running", "{case}: {found:?}");

            let mut fake = Fake::default();
            fake.planned_custody.push_back(vec!["old-1".to_owned()]);
            fake.planned_damage
                .push_back(vec!["the marked copy couldn't be read".to_owned()]);
            let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
            assert!(fake.acted.is_empty(), "{case}: a dead epoch's action ran");
            assert_eq!(record.actions.len(), 1, "{case}: {record:?}");
            let action = &record.actions[0];
            assert_eq!(action.status, "unknown", "{case}: {action:?}");
            assert_eq!(action.detail, "epoch changed while running", "{case}");
            assert_eq!(action.orphan_custody_unrestored, ["old-1"], "{case}");
            assert_eq!(
                action.orphan_custody_damage,
                ["the marked copy couldn't be read"],
                "{case}"
            );
            assert_eq!(action.warnings.len(), 2, "{case}: {action:?}");
            assert!(
                marker.exists(),
                "{case}: an unbound finish removed the marker"
            );
            fs::remove_dir_all(&root).unwrap();
        }

        // A bound terminal receipt still wins over the marker, and
        // nobody plans work that's already finished.
        let root = temp_root("marker-bound-receipt");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "finished", false);
        let marker = action_running_marker_path(&directory, &record.incident, "finished");
        fs::write(&marker, "finished\n").unwrap();
        let mut document = json_document(&path);
        document["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "finished_at": 101.0, "exit_code": 0,
            "orphan_custody_unrestored": ["receipt-1"]
        });
        fs::write(&path, document.to_string()).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert_eq!(fake.planned_custody.len(), 1, "finished work planned");
        assert!(
            record.actions.is_empty(),
            "the bound receipt didn't prune: {record:?}"
        );
        assert!(!marker.exists(), "a matching receipt kept the marker");
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "done", "{document}");
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["receipt-1"]),
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn marked_work_never_refuses_for_a_stale_epoch_or_expiry() {
        // #3437 review. The queue refused invalid, stale and
        // expired work before its marker check, and recovery deleted
        // an expired marked revive's marker so the queue could refuse
        // it anyway. Direct queue cases cover a marker appearing
        // after reconcile; the whole run below is what falsifies a
        // queue-only fix.
        let root = temp_root("marked-queue");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let incident = record.incident.clone();
        let mut fake = Fake::default();
        let mark = |request_id: &str| {
            let marker = action_running_marker_path(&directory, &incident, request_id);
            fs::write(&marker, format!("{request_id}\n")).unwrap();
            marker
        };

        let stale = new_action_request(
            &incident,
            epoch("boot-a", Some("invocation:m2")).as_json(),
            "stale-marked",
            &TeamAction::Revive {
                agent: "lane".to_owned(),
            },
            false,
            RequesterRecord {
                kind: "agent".to_owned(),
                label: "test".to_owned(),
                proof: "claimed".to_owned(),
            },
            100.0,
        )
        .unwrap();
        let stale_path = enqueue_action(&directory, &stale).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let marker = mark("stale-marked");
        fake.planned_custody.push_back(vec!["stale-1".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let document = json_document(&stale_path);
        assert_eq!(document["receipt"]["status"], "unknown", "{document}");
        assert_eq!(
            document["receipt"]["detail"], "running marker already present",
            "{document}"
        );
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["stale-1"]),
            "{document}"
        );
        assert!(!marker.exists(), "the bound receipt kept the marker");

        let expired_path = queued_revive(&directory, &mut record, "expired-marked", false);
        let marker = mark("expired-marked");
        fake.planned_custody.push_back(vec!["expired-1".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 1901.0).unwrap();
        let document = json_document(&expired_path);
        assert_eq!(document["receipt"]["status"], "unknown", "{document}");
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["expired-1"]),
            "{document}"
        );
        assert!(!marker.exists());

        // An invalid action can't plan, though its marker still
        // stops the refusal and its stored custody still rides along.
        let invalid_path = queued_revive(&directory, &mut record, "invalid-marked", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "invalid-marked")
                .unwrap();
            action.action = json!({"action": "bogus"});
            merge_custody_into_action(action, &["stored-1".to_owned()], &[], &[]);
        }
        mark("invalid-marked");
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        let document = json_document(&invalid_path);
        assert_eq!(document["receipt"]["status"], "unknown", "{document}");
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["stored-1"]),
            "{document}"
        );
        assert_eq!(fake.planned_custody.len(), 1, "an invalid action planned");
        fake.planned_custody.clear();
        assert!(fake.acted.is_empty(), "marked work ran: {:?}", fake.acted);

        // Running work too damaged to type isn't rerunnable, so
        // recovery doesn't drop its marker either.
        queued_revive(&directory, &mut record, "invalid-running", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "invalid-running")
                .unwrap();
            action.action = json!({"action": "revive", "agent": ""});
            action.status = "running".to_owned();
            merge_custody_into_action(action, &["stored-2".to_owned()], &[], &[]);
        }
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        let invalid = stored_action(&record, "invalid-running");
        assert_eq!(invalid.status, "unknown", "{invalid:?}");
        assert_eq!(invalid.detail, "driver died while running", "{invalid:?}");
        assert_eq!(invalid.orphan_custody_unrestored, ["stored-2"]);

        // Unexpired rerunnable marked work still requeues and runs.
        queued_revive(&directory, &mut record, "rerun", false);
        mark("rerun");
        reconcile_action_requests(&directory, &mut record);
        assert_eq!(stored_action(&record, "rerun").status, "running");
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(stored_action(&record, "rerun").status, "queued");
        fake.planned_custody.push_back(vec!["rerun-1".to_owned()]);
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.acted,
            [TeamAction::Revive {
                agent: "lane".to_owned()
            }]
        );
        fs::remove_dir_all(&root).unwrap();

        // The readable expired marked revive through a whole run:
        // reconcile folds it running, and recovery has to close it
        // unknown rather than deleting the marker into an expiry
        // refusal.
        let root = temp_root("marked-expired-run");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "expired", false);
        let marker = action_running_marker_path(&directory, &record.incident, "expired");
        fs::write(&marker, "expired\n").unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.planned_damage
            .push_back(vec!["the expired copy couldn't be read".to_owned()]);
        let record = run(&root, &FakeHost::new(1901.0), &mut fake).unwrap();
        assert!(fake.acted.is_empty(), "expired marked work ran");
        let action = stored_action(&record, "expired");
        assert_eq!(action.status, "unknown", "{action:?}");
        assert_eq!(action.detail, "expired while running", "{action:?}");
        assert_eq!(action.orphan_custody_unrestored, ["old-1"]);
        assert!(!marker.exists(), "the bound receipt kept the marker");
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "unknown", "{document}");
        assert_eq!(
            document["receipt"]["detail"], "expired while running",
            "{document}"
        );
        assert_eq!(
            document["orphan_custody_unrestored"],
            json!(["old-1"]),
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_bound_merge_adopts_the_canonical_request_fields() {
        // #3437 review. The file's hash validates its own request
        // fields while state's hash is only compared as stored, yet
        // the merge left state's copy standing. Hand-damaged state
        // therefore chose the epoch, action, dry-run flag, requester
        // and request time the queue acted on.
        let root = temp_root("canonical-fields");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        let (path, _hash) = enqueue_revive(&directory, &record, "canonical", true, "proved");
        let mut document = json_document(&path);
        document["orphan_custody_unrestored"] = json!(["progress-1"]);
        fs::write(&path, document.to_string()).unwrap();
        reconcile_action_requests(&directory, &mut record);
        let canonical_epoch = record.epoch.clone();
        let damaged_epoch = epoch("boot-a", Some("invocation:m2")).as_json();
        {
            let action = &mut record.actions[0];
            action.epoch = damaged_epoch.clone();
            action.action = json!({"action": "declare-done"});
            action.dry_run = false;
            action.requester = RequesterRecord {
                kind: "other".to_owned(),
                label: "human@host".to_owned(),
                proof: "proved".to_owned(),
            };
            action.requested_at = 9999.0;
            merge_custody_into_action(action, &["state-1".to_owned()], &[], &[]);
        }
        let damaged = record.actions[0].clone();
        let file = read_action_request(&path).unwrap();

        // A terminal entry recomputes its exit from the canonical
        // dry run, and a different hash adopts nothing at all.
        let mut terminal = damaged.clone();
        terminal.status = "done".to_owned();
        terminal.verify_ok = Some(false);
        // The damaged declare-done exits 1 without an explicit YES,
        // so this can't pass on damage the way facts at 0 could.
        assert_eq!(terminal_exit(&terminal), Some(1), "{terminal:?}");
        merge_action_request(&mut terminal, &file, true);
        assert_eq!(terminal.status, "done", "{terminal:?}");
        assert_eq!(terminal.exit_code, Some(0), "{terminal:?}");
        let mut unbound = damaged;
        unbound.action_sha256 = "0".repeat(64);
        merge_action_request(&mut unbound, &file, false);
        assert_eq!(unbound.epoch, damaged_epoch, "{unbound:?}");
        assert_eq!(
            unbound.action,
            json!({"action": "declare-done"}),
            "{unbound:?}"
        );
        assert!(!unbound.dry_run, "{unbound:?}");
        assert_eq!(unbound.requested_at, 9999.0, "{unbound:?}");

        reconcile_action_requests(&directory, &mut record);
        let action = &record.actions[0];
        assert_eq!(action.epoch, canonical_epoch, "{action:?}");
        assert_eq!(
            action.action,
            json!({"action": "revive", "agent": "lane"}),
            "{action:?}"
        );
        assert!(action.dry_run, "{action:?}");
        assert_eq!(action.requester.kind, "agent", "{action:?}");
        assert_eq!(action.requester.label, "test", "{action:?}");
        assert_eq!(action.requester.proof, "claimed", "{action:?}");
        assert_eq!(action.requested_at, 100.0, "{action:?}");
        assert_eq!(
            action.orphan_custody_unrestored,
            ["progress-1", "state-1"],
            "{action:?}"
        );

        // The ledger's dry run is what finishes, with custody from
        // progress, state and the plan beside it.
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["planned-1".to_owned()]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert!(fake.acted.is_empty(), "a dry run ran an effect");
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "done", "{document}");
        assert_eq!(
            document["receipt"]["detail"], "dry run: validated, no effect run",
            "{document}"
        );
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["progress-1", "state-1", "planned-1"]),
            "{document}"
        );

        // Adoption isn't only the safe direction: a real revive
        // whose state says facts and dry still runs as recorded.
        queued_revive(&directory, &mut record, "real", false);
        {
            let action = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "real")
                .unwrap();
            action.action = json!({"action": "facts"});
            action.dry_run = true;
        }
        reconcile_action_requests(&directory, &mut record);
        fake.act_outcomes.push_back(unknown_revive());
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(
            fake.acted,
            [TeamAction::Revive {
                agent: "lane".to_owned()
            }]
        );

        // The canonical request time decides expiry too.
        let expiry_path = queued_revive(&directory, &mut record, "expiry", false);
        record
            .actions
            .iter_mut()
            .find(|action| action.request_id == "expiry")
            .unwrap()
            .requested_at = 9999.0;
        reconcile_action_requests(&directory, &mut record);
        run_queued_action(&directory, &mut record, &mut fake, 1901.0).unwrap();
        let document = json_document(&expiry_path);
        assert_eq!(document["receipt"]["status"], "refused", "{document}");
        assert_eq!(
            document["receipt"]["detail"], "expired request",
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();

        // A state epoch edited to the new one doesn't sail past a
        // same-boot closeout, because live entries merge their bound
        // file before the verdict sees them.
        let root = temp_root("canonical-closeout");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record =
            DriverRecord::new(&registry, &epoch("boot-a", Some("invocation:m1")), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "old-queued", false);
        record.actions[0].epoch = epoch("boot-a", Some("invocation:m2")).as_json();
        record.actions[0].dry_run = true;
        save_record(&directory, &mut record, 100.0).unwrap();
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        let host = FakeHost {
            user_manager: Some("invocation:m2".to_owned()),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert!(
            fake.acted.is_empty(),
            "stale work ran under a damaged epoch"
        );
        let action = stored_action(&record, "old-queued");
        assert_eq!(action.status, "refused", "{action:?}");
        assert_eq!(action.detail, "stale epoch", "{action:?}");
        assert!(!action.dry_run, "{action:?}");
        assert_eq!(action.orphan_custody_unrestored, ["old-1"]);
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "refused", "{document}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_old_incident_request_arriving_after_closeout_still_gets_a_receipt() {
        // #3437 review. The CLI binds a request to the state it
        // read, so a concurrent closeout can move the incident
        // before the enqueue lands, and every later fold then
        // filtered the request out. These requests land inside an
        // effect and after the run ends, which are the two windows a
        // startup-only sweep would miss.
        let root = temp_root("stranded-old");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let old = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        let requester = || RequesterRecord {
            kind: "agent".to_owned(),
            label: "test".to_owned(),
            proof: "claimed".to_owned(),
        };
        let old_revive = |request_id: &str, requested_at: f64| {
            new_action_request(
                &old.incident,
                old.epoch.clone(),
                request_id,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                false,
                requester(),
                requested_at,
            )
            .unwrap()
        };

        // A pruned terminal file beside them: the sweep opens it,
        // and it must neither resurrect nor plan.
        let pruned_path = enqueue_action(&directory, &old_revive("old-pruned", 90.0)).unwrap();
        let mut pruned = json_document(&pruned_path);
        pruned["orphan_custody_unrestored"] = json!(["pruned-1"]);
        pruned["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "finished_at": 91.0, "exit_code": 0,
            "orphan_custody_unrestored": ["pruned-1"]
        });
        fs::write(&pruned_path, pruned.to_string()).unwrap();
        let pruned_before = fs::read(&pruned_path).unwrap();

        let first = new_action_request(
            &record.incident,
            record.epoch.clone(),
            "first",
            &TeamAction::Facts,
            false,
            requester(),
            100.0,
        )
        .unwrap();
        enqueue_action(&directory, &first).unwrap();
        let queued = old_revive("old-queued", 100.0);
        let queued_hash = queued.action_sha256.clone();
        let queued_path = action_request_path(&directory, &old.incident, "old-queued");
        let marked = old_revive("old-marked", 101.0);
        let marked_path = action_request_path(&directory, &old.incident, "old-marked");
        let marked_marker = action_running_marker_path(&directory, &old.incident, "old-marked");
        let mut fake = Fake {
            requests_in_act: vec![
                (directory.clone(), queued, false),
                (directory.clone(), marked, true),
            ],
            ..Fake::default()
        };
        fake.planned_custody.push_back(vec!["queued-1".to_owned()]);
        fake.planned_custody.push_back(vec!["marked-1".to_owned()]);
        fake.planned_damage.push_back(Vec::new());
        fake.planned_damage
            .push_back(vec!["the marked copy couldn't be read".to_owned()]);
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        assert!(
            fake.planned_custody.is_empty(),
            "a stranded request went unplanned or the pruned one planned"
        );
        assert!(
            record
                .actions
                .iter()
                .all(|action| action.request_id != "old-pruned"),
            "a pruned receipt resurrected: {record:?}"
        );
        assert!(fs::read(&pruned_path).unwrap() == pruned_before);
        assert!(!marked_marker.exists(), "the bound receipt kept the marker");
        for (path, status, detail, ids) in [
            (&queued_path, "refused", "stale epoch", "queued-1"),
            (
                &marked_path,
                "unknown",
                "epoch changed while running",
                "marked-1",
            ),
        ] {
            let document = json_document(path);
            assert_eq!(document["receipt"]["status"], status, "{document}");
            assert_eq!(document["receipt"]["detail"], detail, "{document}");
            assert_eq!(
                document["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
            assert_eq!(
                document["receipt"]["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
        }
        // The ordinary sweep retains its entries for a transition's
        // prune, and the caller's snapshot answers by the old hash.
        assert_eq!(stored_action(&record, "old-queued").status, "refused");
        assert_eq!(stored_action(&record, "old-marked").status, "unknown");
        let found = action_snapshot(
            &directory,
            Some(&record),
            &old.incident,
            "old-queued",
            &queued_hash,
        )
        .unwrap();
        assert_eq!(found.status, "refused", "{found:?}");
        assert_eq!(found.exit_code, Some(1), "{found:?}");

        // After the run ends, as an enqueue-only caller leaves it:
        // the next run receipts it without acting on anything.
        let later_path = enqueue_action(&directory, &old_revive("old-later", 102.0)).unwrap();
        fake.planned_custody.push_back(vec!["later-1".to_owned()]);
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert_eq!(fake.acted, [TeamAction::Facts], "{record:?}");
        assert_eq!(stored_action(&record, "old-later").status, "refused");
        let document = json_document(&later_path);
        assert_eq!(document["receipt"]["status"], "refused", "{document}");
        assert_eq!(
            document["receipt"]["orphan_custody_unrestored"],
            json!(["later-1"]),
            "{document}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_closeout_folds_blocked_reuse_older_than_the_recorded_incident() {
        // #3437 review. The fixpoint's fold read only the recorded
        // incident, so a replacement blocked beside live work from
        // an older boot never got a receipt at the next transition
        // either. Queued, marked and already-finished replacements
        // each need their own pass to become visible.
        let requester = |label: &str| RequesterRecord {
            kind: "agent".to_owned(),
            label: label.to_owned(),
            proof: "claimed".to_owned(),
        };
        let replacement = |old: &DriverRecord, request_id: &str| {
            new_action_request(
                &old.incident,
                old.epoch.clone(),
                request_id,
                &TeamAction::Revive {
                    agent: "lane".to_owned(),
                },
                false,
                requester("other"),
                100.0,
            )
            .unwrap()
        };

        let root = temp_root("blocked-older-closeout");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut old = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut old, 100.0).unwrap();
        let mut paths = Vec::new();
        for request_id in ["a-blocked", "b-blocked", "c-done"] {
            paths.push(queued_revive(&directory, &mut old, request_id, false));
        }
        let old_hashes: Vec<String> = old
            .actions
            .iter()
            .map(|action| action.action_sha256.clone())
            .collect();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.actions = old.actions.clone();
        save_record(&directory, &mut record, 100.0).unwrap();
        for path in &paths {
            fs::remove_file(path).unwrap();
        }
        let mut replacement_paths = Vec::new();
        for request_id in ["a-blocked", "b-blocked", "c-done"] {
            let request = replacement(&old, request_id);
            assert!(!old_hashes.contains(&request.action_sha256));
            replacement_paths.push(enqueue_action(&directory, &request).unwrap());
        }
        for request_id in ["b-blocked", "c-done"] {
            fs::write(
                action_running_marker_path(&directory, &old.incident, request_id),
                format!("{request_id}\n"),
            )
            .unwrap();
        }
        let mut done = json_document(&replacement_paths[2]);
        done["orphan_custody_unrestored"] = json!(["c-new"]);
        done["receipt"] = json!({
            "status": "done", "detail": "revive completed", "verify_ok": true,
            "finished_at": 101.0, "exit_code": 0,
            "orphan_custody_unrestored": ["c-new"]
        });
        fs::write(&replacement_paths[2], done.to_string()).unwrap();

        let mut fake = Fake::default();
        for ids in ["a-old", "b-old", "c-old", "a-new", "b-new"] {
            fake.planned_custody.push_back(vec![ids.to_owned()]);
        }
        let host = FakeHost {
            boot: "boot-b".to_owned(),
            ..FakeHost::new(100.0)
        };
        let record = run(&root, &host, &mut fake).unwrap();
        assert!(fake.acted.is_empty(), "a dead epoch's action ran");
        assert!(fake.planned_custody.is_empty(), "a request went unplanned");
        // Every A stays under its own hash and every B prunes behind
        // its own receipt, exactly as the recorded incident's reuse
        // already did. Marked A entries close unknown, since nobody
        // can attribute the shared marker to B alone.
        assert_eq!(record.actions.len(), 3, "{record:?}");
        for (index, (request_id, status, ids)) in [
            ("a-blocked", "refused", "a-old"),
            ("b-blocked", "unknown", "b-old"),
            ("c-done", "unknown", "c-old"),
        ]
        .iter()
        .enumerate()
        {
            let action = &record.actions[index];
            assert_eq!(action.request_id, *request_id, "{record:?}");
            assert_eq!(action.action_sha256, old_hashes[index], "{action:?}");
            assert_eq!(action.status, *status, "{action:?}");
            assert_eq!(action.orphan_custody_unrestored, [*ids], "{action:?}");
        }
        for (path, status, detail, ids) in [
            (&replacement_paths[0], "refused", "stale epoch", "a-new"),
            (
                &replacement_paths[1],
                "unknown",
                "epoch changed while running",
                "b-new",
            ),
            (&replacement_paths[2], "done", "revive completed", "c-new"),
        ] {
            let document = json_document(path);
            assert_eq!(document["receipt"]["status"], status, "{document}");
            assert_eq!(document["receipt"]["detail"], detail, "{document}");
            assert_eq!(
                document["receipt"]["orphan_custody_unrestored"],
                json!([ids]),
                "{document}"
            );
        }
        for request_id in ["b-blocked", "c-done"] {
            assert!(
                !action_running_marker_path(&directory, &old.incident, request_id).exists(),
                "the {request_id} marker still stands"
            );
        }
        fs::remove_dir_all(&root).unwrap();

        // Without a transition, the ordinary sweep reaches the same
        // blocked replacement and retains both entries for a later
        // prune rather than judging the ledger itself.
        let root = temp_root("blocked-older-sweep");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut old = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut old, 100.0).unwrap();
        let path = queued_revive(&directory, &mut old, "blocked", false);
        let old_hash = old.actions[0].action_sha256.clone();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.actions = old.actions.clone();
        save_record(&directory, &mut record, 100.0).unwrap();
        fs::remove_file(&path).unwrap();
        let request = replacement(&old, "blocked");
        let new_hash = request.action_sha256.clone();
        let path = enqueue_action(&directory, &request).unwrap();
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        fake.planned_custody.push_back(vec!["new-1".to_owned()]);
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert!(fake.acted.is_empty(), "stranded work ran");
        let same_id: Vec<&ActionRecord> = record
            .actions
            .iter()
            .filter(|action| action.request_id == "blocked")
            .collect();
        assert_eq!(same_id.len(), 2, "{same_id:?}");
        assert_eq!(same_id[0].action_sha256, old_hash);
        assert_eq!(same_id[0].status, "refused", "{same_id:?}");
        assert_eq!(same_id[0].orphan_custody_unrestored, ["old-1"]);
        assert_eq!(same_id[1].action_sha256, new_hash);
        assert_eq!(same_id[1].status, "refused", "{same_id:?}");
        assert_eq!(same_id[1].orphan_custody_unrestored, ["new-1"]);
        let document = json_document(&path);
        assert_eq!(document["receipt"]["status"], "refused", "{document}");
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn an_unstatable_marker_and_a_damaged_identity_cant_wedge_the_driver() {
        // #3437 review, round 2. `Path::exists` reads a dangling
        // symlink as absent, and a damaged request id fell through
        // to filesystem paths built from it. The marker cases judge
        // the helper directly and then through a closeout; the
        // identity cases name no safe path at all.
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = temp_root("unstatable-marker");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let absent = directory.join("absent.running");
        assert!(!marker_stands(&absent));
        let dangling = directory.join("dangling.running");
        symlink(directory.join("never-existed"), &dangling).unwrap();
        assert!(!dangling.exists(), "the fixture isn't dangling");
        assert!(marker_stands(&dangling));
        let looped = directory.join("loop.running");
        symlink(&looped, &looped).unwrap();
        assert!(marker_stands(&looped));
        let sealed = directory.join("sealed");
        fs::create_dir_all(&sealed).unwrap();
        fs::write(sealed.join("marker"), "x").unwrap();
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o600)).unwrap();
        if fs::symlink_metadata(sealed.join("marker")).is_err() {
            assert!(marker_stands(&sealed.join("marker")));
        }
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o700)).unwrap();

        // Through a boot change: the dangling marker's target is
        // gone, its bound file is gone too, and it still closes
        // unknown with planned custody rather than refusing stale.
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        let path = queued_revive(&directory, &mut record, "marked", false);
        fs::remove_file(&path).unwrap();
        let marker = action_running_marker_path(&directory, &record.incident, "marked");
        symlink(directory.join("never-existed"), &marker).unwrap();
        save_record(&directory, &mut record, 100.0).unwrap();
        assert_eq!(
            load_record(&directory, &registry).unwrap().unwrap().actions[0].status,
            "running"
        );
        let mut fake = Fake::default();
        fake.planned_custody.push_back(vec!["old-1".to_owned()]);
        let record = run(&root, &FakeHost::new(100.0), &mut fake).unwrap();
        assert!(fake.acted.is_empty());
        assert_eq!(record.actions[0].status, "unknown", "{record:?}");
        assert_eq!(record.actions[0].detail, "epoch changed while running");
        assert_eq!(record.actions[0].orphan_custody_unrestored, ["old-1"]);
        assert!(marker_stands(&marker), "an unbound finish removed it");
        fs::remove_dir_all(&root).unwrap();

        // Damaged identities: the queue refuses queued work before
        // planning, recovery closes running work unknown on stored
        // custody, and neither builds a path from the id.
        let root = temp_root("invalid-identity");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        record.abstract_state.driver = State::Verify;
        save_record(&directory, &mut record, 100.0).unwrap();
        queued_revive(&directory, &mut record, "seed", false);
        let mut queued = record.actions[0].clone();
        queued.request_id = "../escape".to_owned();
        let mut running = queued.clone();
        running.request_id = "bad/id".to_owned();
        running.status = "running".to_owned();
        running.action_sha256 = "1".repeat(64);
        merge_custody_into_action(&mut running, &["stored-1".to_owned()], &[], &[]);
        record.actions = vec![queued, running];
        let mut fake = Fake::default();
        fake.planned_custody
            .push_back(vec!["never-planned".to_owned()]);
        recover_running_actions(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(record.actions[1].status, "unknown", "{record:?}");
        assert_eq!(record.actions[1].detail, "invalid request identity");
        assert_eq!(record.actions[1].orphan_custody_unrestored, ["stored-1"]);
        run_queued_action(&directory, &mut record, &mut fake, 100.0).unwrap();
        assert_eq!(record.actions[0].status, "refused", "{record:?}");
        assert_eq!(record.actions[0].detail, "invalid request identity");
        assert_eq!(fake.planned_custody.len(), 1, "damaged identity planned");
        assert!(fake.acted.is_empty());
        assert!(!directory.join("escape.json").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_kick_report_shows_running_canonical_work_and_a_prune_clears_its_marker() {
        // #3437 review, round 2. Load merged bound files only for
        // bogus and unknown statuses, so the started-unit and
        // already-running kicks printed queued work whose marker
        // stood beside request fields hand damage had chosen. Load
        // still folds nothing unseen and clears no marker.
        let root = temp_root("kick-display");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-a", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        enqueue_revive(&directory, &record, "shown", true, "proved");
        enqueue_revive(&directory, &record, "finished", true, "claimed");
        reconcile_action_requests(&directory, &mut record);
        let marker = action_running_marker_path(&directory, &record.incident, "shown");
        fs::write(&marker, "shown\n").unwrap();
        for action in &mut record.actions {
            action.epoch = epoch("boot-a", Some("invocation:m2")).as_json();
            action.action = json!({"action": "declare-done"});
            action.dry_run = false;
            action.requested_at = 9999.0;
        }
        {
            let finished = record
                .actions
                .iter_mut()
                .find(|action| action.request_id == "finished")
                .unwrap();
            finished.status = "done".to_owned();
            finished.verify_ok = Some(false);
        }
        save_record(&directory, &mut record, 100.0).unwrap();
        enqueue_revive(&directory, &record, "unseen", false, "claimed");

        let loaded = load_record(&directory, &registry).unwrap().unwrap();
        assert_eq!(
            loaded.actions.len(),
            2,
            "load folded an unseen file: {loaded:?}"
        );
        assert!(marker.exists(), "load cleared a marker");
        let report = kick_report("started-unit", &loaded, &directory);
        let rows = report["state"]["actions"].as_array().unwrap().clone();
        let shown = rows
            .iter()
            .find(|row| row["request_id"] == "shown")
            .unwrap();
        assert_eq!(shown["status"], "running", "{shown}");
        assert_eq!(shown["dry_run"], true, "{shown}");
        assert_eq!(
            shown["action"],
            json!({"action": "revive", "agent": "lane"}),
            "{shown}"
        );
        assert_eq!(shown["epoch"], json!(record.epoch), "{shown}");
        assert_eq!(shown["requested_at"], 100.0, "{shown}");
        assert_eq!(shown["requester"]["proof"], "claimed", "{shown}");
        let finished = rows
            .iter()
            .find(|row| row["request_id"] == "finished")
            .unwrap();
        assert_eq!(finished["status"], "done", "{finished}");
        assert_eq!(
            finished["exit_code"], 0,
            "damaged declare-done exit stood: {finished}"
        );
        fs::remove_dir_all(&root).unwrap();

        // A prune licensed by an already-exact receipt clears the
        // marker unless live work shares the id, so the next fold
        // doesn't resurrect the terminal file just to clear it.
        let root = temp_root("prune-marker");
        let registry = root.join("registry");
        let directory = prepare_driver_dir(&registry, Some(&root.join("state"))).unwrap();
        let mut record = DriverRecord::new(&registry, &epoch("boot-old", None), 100.0);
        save_record(&directory, &mut record, 100.0).unwrap();
        queued_revive(&directory, &mut record, "exact", false);
        let mut action = record.actions[0].clone();
        action.status = "done".to_owned();
        action.detail = "revive completed".to_owned();
        action.verify_ok = Some(true);
        action.finished_at = Some(101.0);
        assert!(write_action_receipt(&directory, &action).unwrap());
        let marker = action_running_marker_path(&directory, &record.incident, "exact");
        fs::write(&marker, "exact\n").unwrap();
        assert!(terminal_receipt_in_ledger(&directory, &mut action, true));
        assert!(marker.exists(), "a shared marker went with the prune");
        assert!(terminal_receipt_in_ledger(&directory, &mut action, false));
        assert!(!marker.exists(), "an exact receipt left its marker");
        fs::remove_dir_all(&root).unwrap();
    }
}
