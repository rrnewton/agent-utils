//! The Claude Code headless wrapper (`#565 headless-coordinator`, milestone M2).
//!
//! `agentctl run-headless NAME` runs this loop in the foreground, normally under a systemd user
//! unit. It owns one persistent `claude -p` stream-json process and is the **only drainer** of
//! the agent's queue: senders only enqueue and wake it through the control socket.
//!
//! Delivery of one queue item, in order:
//!
//! 1. Under the queue's delivery lock, move the item to `inflight/` and stamp the at-most-once
//!    barrier (`possibly_submitted`, `inflight_at`, `paste_tracking`, `inflight_from`) plus
//!    `harness_input_id`, then `paste_started_at`, then write the input line. An item without
//!    `paste_started_at` was provably never written.
//! 2. `command_lifecycle queued` for that ID stamps `harness_queued_at`: the harness has it.
//! 3. `started` means the model has it in context: the item moves to `processed/` with
//!    `started_at`, and only then is `input.started` logged. The queue stamp is authoritative.
//! 4. `cancelled` before `started` returns the item to its lane, unseen. No `queued` within the
//!    acknowledgement deadline moves it to `failed/` as `possibly_submitted`.
//!
//! The next item is written only after the previous one started. Items marked `deliver: now`
//! (owner chat, `send --urgent`) are written mid-turn and start between tool calls;
//! `turn-boundary` items (the default) wait until the running turn ends. An exact
//! watch-agents child-done notice counts in memory as normal and turn-boundary, whatever
//! it stored (#2834). Dead items are filed before scheduling. A busy urgent head, ranked
//! owner, peer, then watcher, carries bounded live backlog in one combined input, a
//! special item always goes alone, and the #2590 fairness backstop keeps its precedence
//! ([`selection`]); an idle batch keeps owner items first, then that urgent rank, normal,
//! and low. A harness that takes no mid-turn input (a per-turn subprocess) gets nothing
//! while a turn runs at all, however urgent: an input its relay held couldn't be
//! cancelled, expired, superseded or held by a bare interrupt, so the durable queue
//! keeps it until the boundary, where that machinery still applies.
//!
//! On start, before draining, an `inflight/` item with `paste_started_at` is looked up in the
//! harness transcript; one the model received moves to `processed/` (`recovered: transcript`),
//! one written to a harness that exited before queueing it — no `harness_queued_at`, and the
//! transcript proving no turn began — returns to its lane (#2668), and only the rest, whose
//! proof is ambiguous, are quarantined. The same settle runs before a harness restart without
//! quarantining, so a crash loop never eats one queued input per attempt. A combined
//! (batched) input is returned only when the transcript proof names the input id itself and
//! no member of its group was queued or already settled. When the harness
//! exits unexpectedly it is restarted with `--resume SESSION`, with backoff, up to a limit;
//! then the wrapper exits nonzero and its supervisor decides.
//!
//! Permission prompts are held for the owner's answer and denied when none comes in time
//! ([`super::approval`], `#671 headless-approval-surface`); a call the harness or a hook refused
//! is logged with its full refusal text.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use agent_queue::fsio::{atomic_json, transition, Blocking};
use agent_queue::queue::{
    self, directory_identity, lock_delivery, pending_in_queue_order, prepare, recover_inflight,
    set_aside, set_aside_reason, unix_seconds, DirectoryIdentity, QueueDirectories,
};
use fs2::FileExt;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::adapter::{HarnessAdapter, TranscriptVerdict};
use super::approval::{self, Decision};
use super::claude::{self, InputState, Signal};
use super::control;
use super::events::{self, EventWriter};
use super::reply::{self, ReplyCall};
use super::stderr_tail;

mod selection;

use selection::{select_busy, select_idle, Selection, SelectionState};

/// File name of the lock a running wrapper holds in the agent directory.
pub const LOCK_FILE: &str = "headless.lock";
/// Exit status when another wrapper already serves the agent.
pub const EXIT_LOCKED: i32 = 75;
/// File in the agent directory naming the running harness process.
pub const HARNESS_FILE: &str = "harness.json";
/// File in the agent directory holding the last start guard's refusal (#3194
/// headless-session-writers): a unit's wrapper prints its reason to a
/// journal the unit's own user may not be able to read, so stderr alone is
/// no log at all. A start that passes every guard clears it.
pub const REFUSAL_FILE: &str = "headless-refusal.json";
/// File holding a session the harness minted whose record write hasn't
/// landed yet (#1233 headless-codex), with the placeholder it replaces.
/// The wrapper holds the real session in memory either way; this copy is
/// what keeps a wrapper restart inside that window from minting a second
/// conversation and silently dropping the first.
pub const DISCOVERED_SESSION_FILE: &str = "headless-discovered-session.json";
/// How long [`terminate_group`] gives a harness group after SIGTERM
/// before SIGKILL. A relay inside that group ends a child of its own
/// inside a strictly shorter grace (the Codex relay asserts the
/// relation at compile time), because a relay killed at the same
/// instant it meant to kill a per-turn subprocess leaves that
/// subprocess's own children behind.
pub(super) const HARNESS_TERM_GRACE: Duration = Duration::from_secs(5);

/// How the wrapper runs one agent.
#[derive(Clone, Debug)]
pub struct WrapperConfig {
    /// Agent name.
    pub agent: String,
    /// The agent's registry directory, holding `queue/`, `events/` and the control socket.
    pub agent_directory: PathBuf,
    /// Working directory of the harness.
    pub cwd: PathBuf,
    /// Harness session identifier (a UUID).
    pub session: String,
    /// Harness command: the executable and any arguments before the protocol arguments.
    pub command: Vec<String>,
    /// Operator arguments after the protocol and session arguments (model, settings,
    /// permission mode, tool rules).
    pub arguments: Vec<String>,
    /// Longest wait for `queued` after writing an input, and for `started` after the harness
    /// went idle with the input still queued.
    pub ack_deadline: Duration,
    /// Time a newly started harness gets before the acknowledgement clock of its first inputs
    /// runs: startup (hooks, MCP servers, loading a long transcript) reads no input.
    pub startup_grace: Duration,
    /// Harness restarts allowed within `restart_window` before the wrapper gives up.
    pub max_restarts: u32,
    /// Window over which restarts are counted.
    pub restart_window: Duration,
    /// Longest wait for the harness to exit after its input is closed at stop.
    pub stop_timeout: Duration,
    /// Claude Code configuration directory, for transcript lookups; `None` disables them.
    pub config_directory: Option<PathBuf>,
    /// Lines of each tool result kept, masked, in its `tool.completed` event (0 keeps none).
    pub tool_preview_lines: usize,
    /// Hold the harness's permission prompts for the owner's answer ([`super::approval`]);
    /// false runs it with `--permission-prompts none`, which denies them at once.
    pub approvals: bool,
    /// How long a permission prompt waits for the owner before it is denied;
    /// zero denies it at once by policy, after [`approval::POLICY_GRACE`]
    /// (#2421 agentctl-asks-never-block).
    pub approval_timeout: Duration,
    /// Refuse an answer from a process in the harness's control group, not only from its
    /// process tree ([`approval::peer_refusal`]). Off only where everything shares one group,
    /// as in tests.
    pub approval_cgroup_check: bool,
    /// Launch environment entries (`KEY=VALUE`) the harness is spawned with, beyond
    /// `AGENTCTL_AGENT` (#1412 revive-profile-env); empty for most agents.
    pub environment: Vec<String>,
    /// Environment variables removed from the harness at spawn (#2163
    /// session environment); empty for most agents.
    pub unset_env: Vec<String>,
    /// The harness adapter translating this harness's protocol
    /// (`#1232 headless-harness-adapters`); Claude unless set otherwise.
    pub adapter: std::sync::Arc<dyn HarnessAdapter>,
}

impl WrapperConfig {
    /// Defaults for `agent` in `agent_directory`, running `claude` in `cwd`.
    #[must_use]
    pub fn new(agent: &str, agent_directory: &Path, cwd: &Path, session: &str) -> Self {
        let adapter: std::sync::Arc<dyn HarnessAdapter> =
            std::sync::Arc::new(claude::ClaudeHarness);
        Self {
            agent: agent.to_owned(),
            agent_directory: agent_directory.to_path_buf(),
            cwd: cwd.to_path_buf(),
            session: session.to_owned(),
            command: vec!["claude".to_owned()],
            arguments: Vec::new(),
            ack_deadline: Duration::from_secs(30),
            startup_grace: Duration::from_secs(120),
            max_restarts: 5,
            restart_window: Duration::from_secs(600),
            stop_timeout: Duration::from_secs(60),
            config_directory: adapter.config_directory(),
            tool_preview_lines: adapter.preview_lines(),
            approvals: true,
            approval_timeout: approval::DEFAULT_TIMEOUT,
            approval_cgroup_check: true,
            environment: Vec::new(),
            unset_env: Vec::new(),
            adapter,
        }
    }

    fn transcript(&self) -> Option<PathBuf> {
        self.config_directory.as_deref().map(|config| {
            self.adapter
                .transcript_path(&self.cwd, &self.session, config)
        })
    }
}

/// What the wrapper tells its owner about the harness processes it starts.
pub trait Hooks {
    /// A harness process started with this PID; an error is logged and does not stop the
    /// wrapper.
    fn harness_spawned(&self, pid: u32) -> std::result::Result<(), String>;
    /// The harness emitted its first stream-json init event, so any launcher
    /// `exec` is done: re-pin the now post-exec identity (#1221). The default
    /// re-runs the spawn pin.
    fn harness_initialized(&self, pid: u32) -> std::result::Result<(), String> {
        self.harness_spawned(pid)
    }
    /// Called inside harness exit handling, after the process is reaped and before the
    /// restart/stop decision. The default does nothing; tests block here to act while
    /// exit handling is provably in progress (#2695).
    fn harness_exit_gate(&self) {}
    /// The harness named the session it minted itself, for an adapter
    /// that adopts one (#1233 headless-codex): persist it to the record
    /// before the turn settles. The wrapper already holds the session
    /// in memory and on disk beside the record, so a transient error
    /// only owes a retry; a record naming another real session is a
    /// mismatch, and the turn doesn't run on either.
    fn session_discovered(&self, _session: &str) -> std::result::Result<(), SessionPersistError> {
        Ok(())
    }
}

/// Why a discovered session didn't reach the record.
#[derive(Debug)]
pub enum SessionPersistError {
    /// The record couldn't be locked, loaded or saved: retry on the
    /// next init and the next launch.
    Transient(String),
    /// The record already names a different real session. Two
    /// conversations can't both be this lane, so nothing retries.
    Mismatch(String),
}

impl From<String> for SessionPersistError {
    fn from(message: String) -> Self {
        Self::Transient(message)
    }
}

/// Hooks that record nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHooks;

impl Hooks for NoHooks {
    fn harness_spawned(&self, _pid: u32) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// Delivery order and policy of one queue item.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Priority {
    Urgent,
    Normal,
    Low,
}

fn priority_of(document: &Map<String, Value>) -> Priority {
    match document.get("priority").and_then(Value::as_str) {
        Some("urgent") => Priority::Urgent,
        Some("low") => Priority::Low,
        _ => Priority::Normal,
    }
}

fn priority_name(priority: Priority) -> &'static str {
    match priority {
        Priority::Urgent => "urgent",
        Priority::Normal => "normal",
        Priority::Low => "low",
    }
}

/// Whether a queue item came from the owner (#1479, keeping #698's intent):
/// owner items go first in a turn-boundary batch and keep their own heading.
fn is_owner_item(path: &Path, document: &Map<String, Value>) -> bool {
    let from = document.get("from").and_then(Value::as_str).unwrap_or("");
    // A console item counts only with the origin the wrapper itself
    // stamps: a sender-supplied `from: console:...` alone proves nothing.
    let console = from.starts_with("console:")
        && document
            .get("origin")
            .and_then(|origin| origin.get("kind"))
            .and_then(Value::as_str)
            == Some("console");
    queue::message_id_from_path(path)
        .is_ok_and(|identifier| crate::agent::owner_prompt(&identifier, document))
        // `owner` is also a valid agent name (#2590): an item enqueued
        // under that agent identity is stamped `sender_agent: owner` and
        // gets no owner standing; only an unstamped legacy `from: owner`
        // item does.
        || (from == "owner"
            && document.get("sender_agent").and_then(Value::as_str) != Some("owner"))
        || console
}

/// Whose work a queue item is for headless ordering (#2834 Slice C),
/// derived in memory from existing queue fields only. The stored document
/// never changes, so an older build reads the same file. `from` is no
/// proof of a watcher: its process can carry an agent name, and an
/// unregistered sender can read as `agentctl`. A watcher family therefore
/// needs its producer's id shape and its text, and the file name and the
/// stored `id` must agree. Owner shape wins first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ItemClass {
    Owner,
    Peer,
    Watcher,
    ChildDone,
}

fn lower_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A number as a producer's `u64` or counter formatting writes it.
fn canonical_digits(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

fn notice_agent(text: &str) -> bool {
    !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '/' | '\\'))
}

fn notice_prompt(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// `id` without one watch-agents requeue suffix (`-r1` to `-r3`, the
/// attempts `queue_notice` can make after a failed copy), when it has one.
fn requeue_base(id: &str) -> &str {
    ["-r1", "-r2", "-r3"]
        .iter()
        .find_map(|suffix| id.strip_suffix(suffix))
        .unwrap_or(id)
}

/// The id and its requeue base, for a family whose last field may itself
/// end in a requeue-shaped suffix.
fn requeue_candidates(id: &str) -> [&str; 2] {
    [id, requeue_base(id)]
}

/// An exact watch-agents child-done notice (#2834): the hashed id, the
/// supersede key naming the agent, its episode clock and any idle level,
/// the watcher opening, and the same agent in the verdict line must all
/// agree. The threshold, 4-hour, 12-hour, and red notices all count; a
/// mismatch is no child-done, and stays a watcher item when its shape
/// still matches one below.
fn is_child_done(id: &str, document: &Map<String, Value>, text: &str) -> bool {
    let Some(hash) = requeue_base(id).strip_prefix("agent-watch-done-") else {
        return false;
    };
    if !lower_hex(hash, 16) || agent_queue::text::strip_daemon_prefix(text).is_none() {
        return false;
    }
    let Some(key) = document
        .get(queue::SUPERSEDE_KEY)
        .and_then(Value::as_str)
        .and_then(|key| key.strip_prefix("child-done:"))
    else {
        return false;
    };
    let parts: Vec<&str> = key.split(':').collect();
    let (agent, since) = match parts.as_slice() {
        [agent, "child-done", since] => (*agent, *since),
        [agent, "child-done", since, level] if matches!(*level, "idle1" | "idle2" | "idle3") => {
            (*agent, *since)
        }
        _ => return false,
    };
    notice_agent(agent)
        && canonical_digits(since)
        && text
            .lines()
            .any(|line| line.starts_with(&format!("- {agent}: finished its turn with a verdict (")))
}

/// A status-file request page: its hashed id, the supersede key naming
/// the agent and the heading hash, and the page opening for that agent.
fn is_status_request(id: &str, document: &Map<String, Value>, text: &str) -> bool {
    let Some(hash) = requeue_base(id).strip_prefix("status-request-") else {
        return false;
    };
    let Some((agent, heading)) = document
        .get(queue::SUPERSEDE_KEY)
        .and_then(Value::as_str)
        .and_then(|key| key.strip_prefix("status-request:"))
        .and_then(|key| key.split_once(' '))
    else {
        return false;
    };
    lower_hex(hash, 16)
        && notice_agent(agent)
        && lower_hex(heading, 12)
        && ["new", "still open", "agent went idle with it open"]
            .iter()
            .any(|reason| {
                text.starts_with(&format!(
                    "Status request waiting for you ({reason}): {agent} asks in "
                ))
            })
}

/// A watch-agents transient-recovery attempt notice: the supersede key is
/// the id without its attempt, and the text names the same agent and
/// attempt.
fn is_recovery_notice(id: &str, document: &Map<String, Value>, text: &str) -> bool {
    let Some(key) = document.get(queue::SUPERSEDE_KEY).and_then(Value::as_str) else {
        return false;
    };
    let Some((agent, hash)) = key
        .strip_prefix("recovery-")
        .and_then(|key| key.rsplit_once('-'))
    else {
        return false;
    };
    let Some(attempts) = requeue_base(id)
        .strip_prefix(key)
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    notice_agent(agent)
        && (1..=16).contains(&hash.len())
        && lower_hex(hash, hash.len())
        && (hash == "0" || !hash.starts_with('0'))
        && matches!(attempts, "1" | "2" | "3")
        && agent_queue::text::strip_daemon_prefix(text).is_some_and(|rest| {
            rest.starts_with(&format!("{agent}: recovery attempt {attempts}: "))
        })
}

/// One recovery-ladder colon id and its exact notice text.
fn is_ladder_notice(id: &str, text: &str) -> bool {
    let Some(rest) = id.strip_prefix("ladder:") else {
        return false;
    };
    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        [agent, "restart", "dry-run"] => {
            notice_agent(agent)
                && text.starts_with(&format!(
                    "agentctl watch recovery ladder dry-run: agent {agent} pane "
                ))
        }
        [agent, step, cycles]
            if matches!(*step, "sweep" | "redraw" | "restart" | "operatorrequired") =>
        {
            notice_agent(agent)
                && canonical_digits(cycles)
                && text
                    == format!(
                        "agentctl watch recovery ladder: {agent}: step {step} (cycle {cycles})"
                    )
        }
        _ => false,
    }
}

/// One stale-draft colon id and its notice opening.
fn is_draft_notice(id: &str, text: &str) -> bool {
    if let Some((agent, prompt)) = id
        .strip_prefix("draft-unreadable:")
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(agent, rest)| rest.strip_prefix("unreadable:").map(|p| (agent, p)))
    {
        return notice_agent(agent)
            && notice_prompt(prompt)
            && text.starts_with(&format!(
                "BLOCKED: {agent}'s pane shows no recognisable editor, and a prompt \
                 agentctl typed sits stranded in its queue ({prompt});"
            ));
    }
    if let Some((agent, fingerprint)) = id
        .strip_prefix("draft-unattributed:")
        .and_then(|rest| rest.split_once(':'))
    {
        return notice_agent(agent)
            && lower_hex(fingerprint, 16)
            && text.starts_with(&format!(
                "BLOCKED: {agent}'s composer holds unsubmitted text agentctl cannot \
                 attribute ("
            ));
    }
    if let Some((agent, prompt)) = id
        .strip_prefix("draft-swept:")
        .and_then(|rest| rest.split_once(':'))
    {
        return notice_agent(agent)
            && notice_prompt(prompt)
            && text.starts_with(&format!(
                "agentctl watch flushed an unsent draft agentctl had typed into \
                 {agent}'s editor (idle sweep): "
            ));
    }
    let Some((agent, prompt)) = id
        .strip_prefix("draft-sweep-blocked:")
        .and_then(|rest| rest.split_once(':'))
    else {
        return false;
    };
    notice_agent(agent)
        && notice_prompt(prompt)
        && text.starts_with(&format!(
            "BLOCKED: agentctl watch could not flush an unsent draft it typed into \
             {agent}'s editor after "
        ))
}

/// One stuck-paste backstop colon id and its notice opening.
fn is_backstop_notice(id: &str, text: &str) -> bool {
    if let Some((agent, prompt)) = id
        .strip_prefix("gen-backstop-held:")
        .and_then(|rest| rest.split_once(':'))
    {
        return notice_agent(agent)
            && notice_prompt(prompt)
            && text.starts_with(&format!(
                "agentctl watch backstop held: a prompt agentctl delivered to {agent} \
                 looks stuck in its pane, but an approval or permission prompt is \
                 showing ("
            ));
    }
    if let Some((agent, prompt)) = id
        .strip_prefix("gen-backstop-blocked:")
        .and_then(|rest| rest.split_once(':'))
    {
        return notice_agent(agent)
            && notice_prompt(prompt)
            && text.starts_with(&format!(
                "BLOCKED: a prompt agentctl delivered to {agent} (message {prompt}) \
                 is still unsubmitted in pane "
            ));
    }
    let Some((rest, presses)) = id
        .strip_prefix("gen-backstop:")
        .and_then(|rest| rest.rsplit_once(':'))
    else {
        return false;
    };
    let Some((agent, prompt)) = rest.split_once(':') else {
        return false;
    };
    notice_agent(agent)
        && notice_prompt(prompt)
        && canonical_digits(presses)
        && presses != "0"
        && text.starts_with(&format!(
            "agentctl watch backstop pressed Enter on a stuck prompt agentctl had \
             delivered to {agent} (message {prompt}, press {presses} of "
        ))
}

/// A restore watch alert. That watcher sends directly, with no requeue
/// chain, so no `-r1` to `-r3` suffix is allowed here.
fn is_restore_watch(id: &str, text: &str) -> bool {
    if let Some((millis, index)) = id
        .strip_prefix("watch-duplicate-")
        .and_then(|rest| rest.split_once('-'))
    {
        return canonical_digits(millis)
            && canonical_digits(index)
            && text.starts_with("[agentctl watch] duplicate of ")
            && text.contains(" outside the registry's workspace: ");
    }
    let Some(seconds) = id.strip_prefix("watch-") else {
        return false;
    };
    canonical_digits(seconds)
        && text
            .strip_prefix("[agentctl watch] ")
            .and_then(|rest| rest.split_once(" problem(s) it could not repair:\n"))
            .is_some_and(|(count, _)| canonical_digits(count) && count != "0")
}

/// Classify one item from its existing fields (#2834). The watcher list
/// is the producers that exist: every `agent-watch-` notice with the
/// watch-agents opening, status-request pages, recovery attempts, the
/// ladder, draft, and backstop colon families, and restore watch alerts.
/// The current queue refuses a colon in a new message id, so a colon item
/// can only be an older or copied file; it still ranks as its producer
/// meant. Restore notices, chat reminders, revive and restart work,
/// turnover, and unknown internal items stay peer items, so a future
/// watcher family ranks as peer until it is added here.
fn classify(path: &Path, document: &Map<String, Value>) -> ItemClass {
    if is_owner_item(path, document) {
        return ItemClass::Owner;
    }
    let Ok(id) = queue::message_id_from_path(path) else {
        return ItemClass::Peer;
    };
    if document.get("id").and_then(Value::as_str) != Some(id.as_str()) {
        return ItemClass::Peer;
    }
    let text = document
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if is_child_done(&id, document, text) {
        return ItemClass::ChildDone;
    }
    let watcher = (id
        .strip_prefix("agent-watch-")
        .is_some_and(|rest| !rest.is_empty())
        && agent_queue::text::strip_daemon_prefix(text).is_some())
        || is_status_request(&id, document, text)
        || is_recovery_notice(&id, document, text)
        || requeue_candidates(&id).iter().any(|candidate| {
            is_ladder_notice(candidate, text)
                || is_draft_notice(candidate, text)
                || is_backstop_notice(candidate, text)
        })
        || is_restore_watch(&id, text);
    if watcher {
        ItemClass::Watcher
    } else {
        ItemClass::Peer
    }
}

/// Whether an item may join a combined turn-boundary prompt (#1479). A
/// turnover handoff must reach the new session as its own first input, and a
/// slash command opens a harness menu: both always go alone. So does an
/// item carrying a `delivery_order` (owner 358): it never starts or joins
/// a batch, because a combined input would put other work in the same
/// turn as the teaching a barrier was meant to put first, or ahead of
/// the slash an `after` waits for.
fn is_batchable(path: &Path, document: &Map<String, Value>) -> bool {
    let text = document
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let sender = crate::sender_header::parse(text.lines().next().unwrap_or_default())
        .map(|header| header.sender)
        .unwrap_or_default();
    // Only a real turnover handoff is special: its queue id is
    // `turnover-<nonce>` or its sender is exactly `agentctl-turnover`.
    // A routine notice from a sender merely containing "turnover"
    // (a turnover-timer) is an ordinary batchable item.
    let handoff = queue::message_id_from_path(path)
        .is_ok_and(|identifier| identifier.starts_with("turnover-"))
        || sender == "agentctl-turnover";
    !handoff && !text.trim_start().starts_with('/') && !document.contains_key(queue::DELIVERY_ORDER)
}

/// A malformed barrier head: the standing items back, its path, and
/// why its order can't be read.
type MalformedHead = (Vec<selection::PendingItem>, PathBuf, String);

/// The pending items a scan may offer selection, under the queue's
/// delivery orders, plus a malformed head to file first when one
/// stands. `items` is live and in queue order, dead items already
/// filed, so a dependency that's processed, failed, cancelled,
/// expired, superseded or missing simply isn't here and releases its
/// dependent, exactly as a pane drain reads it. `failed` is the one
/// exception the pane gate also makes: barriers filed failed, archives
/// included, because a filing isn't a settled teaching.
///
/// A barrier in flight holds everything pending. Pending and failed
/// barriers then rank together, by sequence and ties in queue order,
/// so a pending sequence 0 still goes in front of a failed sequence 1
/// while a failed head offers selection nothing at all. Offering the
/// work behind it wouldn't type anything — the claim-time gate refuses
/// it — but the rescan loop would select and refuse the same item
/// forever, so the hold has to be visible here. Owner and urgent work
/// waits like anything else. An `after` item is held only while its
/// dependency is pending or in flight, so ordinary work may still
/// pass a held slash and only its teaching can't. That bound is worth
/// stating plainly: an owner item that arrives before the wrapper's
/// first pickup can still run before the brief, as it always could,
/// but the orientation can never run before the slash it follows, and
/// a non-slash brief carries no barrier at all. A malformed order
/// counts as a barrier head for the others; the caller files it
/// invalid at its own turn and asks again with the failed barriers
/// read afresh, so the filing keeps holding the queue until an
/// operator cancels it — a headless lane has no same-id recheck. An
/// ambiguous in-flight barrier,
/// held for wrapper-start recovery, therefore holds the queue until
/// that restart quarantines it, and the quarantine holds it after.
fn ordered_pending(
    items: Vec<selection::PendingItem>,
    inflight: &[(String, Map<String, Value>)],
    failed: &[queue::FailedBarrier],
    held_duplicates: &HashSet<String>,
) -> std::result::Result<Vec<selection::PendingItem>, MalformedHead> {
    // The file name is the identity a dependency names, as the pane
    // gate reads it; a name no identifier can be read from falls back
    // to the document's own id, which is all such an item has.
    let identifier = |path: &Path, document: &Map<String, Value>| {
        queue::message_id_from_path(path).unwrap_or_else(|_| {
            document
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
    };
    if inflight
        .iter()
        .any(|(id, document)| queue::delivery_barrier_rank(document, id).is_some())
    {
        return Ok(Vec::new());
    }
    // One head across pending and failed, ranked exactly as
    // `barriers_in_order` ranks them. A pending copy wins an exact
    // tie, because the gate's standing list puts pending first and
    // its sort is stable.
    let ranked = |rank: Option<(u8, u32)>, path: &Path, document: &Map<String, Value>| {
        rank.map(|rank| (rank, crate::agent::queue_order_key(path, Some(document))))
    };
    let pending_head = items
        .iter()
        .enumerate()
        .filter_map(|(index, (path, document))| {
            ranked(
                queue::delivery_barrier_rank(document, &identifier(path, document)),
                path,
                document,
            )
            .map(|key| (key, index))
        })
        .min_by(|(left, _), (right, _)| {
            left.0
                .cmp(&right.0)
                .then_with(|| crate::agent::queue_order_cmp(&left.1, &right.1))
        });
    let failed_head = failed
        .iter()
        .filter_map(|barrier| {
            ranked(
                queue::delivery_barrier_rank(&barrier.document, &barrier.id),
                &barrier.path,
                &barrier.document,
            )
        })
        .min_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| crate::agent::queue_order_cmp(&left.1, &right.1))
        });
    if let Some(failed_key) = &failed_head {
        let pending_first = pending_head.as_ref().is_some_and(|(key, _)| {
            key.0
                .cmp(&failed_key.0)
                .then_with(|| crate::agent::queue_order_cmp(&key.1, &failed_key.1))
                != std::cmp::Ordering::Greater
        });
        if !pending_first {
            return Ok(Vec::new());
        }
    }
    if let Some((_, head)) = pending_head {
        let (path, document) = &items[head];
        if let Some(Err(why)) = queue::delivery_order_for(document, &identifier(path, document)) {
            let path = path.clone();
            return Err((items, path, why));
        }
        return Ok(items.into_iter().nth(head).into_iter().collect());
    }
    // A prompt another copy holds isn't offered, but it's still
    // pending, so a teaching that follows it waits exactly as the
    // pane gate has it wait.
    let standing: HashSet<String> = items
        .iter()
        .filter_map(|(path, _)| queue::message_id_from_path(path).ok())
        .chain(inflight.iter().map(|(id, _)| id.clone()))
        .chain(held_duplicates.iter().cloned())
        .collect();
    Ok(items
        .into_iter()
        .filter(|(path, document)| {
            !matches!(
                queue::delivery_order_for(document, &identifier(path, document)),
                Some(Ok(queue::DeliveryOrder::After { id })) if standing.contains(&id)
            )
        })
        .collect())
}
/// The text handed to the harness for one item: its stored text under the queue's text rule,
/// control and direction characters shown as `\u{hex}` with a closing note (#2804), as a pane
/// drain types it.
fn input_text(document: &Map<String, Value>) -> String {
    let text = document
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let identifier = document.get("id").and_then(Value::as_str);
    crate::agent::with_shown_note(text, identifier).into_owned()
}

/// One item's section of a combined turn-boundary prompt: its stored text,
/// headed by its sender header when the text does not already open with one,
/// so every item stays individually marked (#1479, #698).
fn batch_section(document: &Map<String, Value>) -> String {
    let text = input_text(document);
    if text.starts_with("[from ") {
        return text;
    }
    let from = document
        .get("from")
        .and_then(Value::as_str)
        .unwrap_or("agentctl");
    format!("[from {from} via agentctl]\n{text}")
}

/// Split `items` into as few combined prompts as fit the harness input limit
/// (#1479): a group never truncates an item, and a single item larger than
/// the limit forms its own group, as it would have been typed alone.
fn batch_groups(
    items: Vec<(PathBuf, Map<String, Value>)>,
) -> Vec<Vec<(PathBuf, Map<String, Value>)>> {
    let limit = crate::agent::MAX_TYPED_PROMPT_BYTES;
    let mut groups: Vec<Vec<(PathBuf, Map<String, Value>)>> = Vec::new();
    let mut group: Vec<(PathBuf, Map<String, Value>)> = Vec::new();
    let mut group_bytes = 0usize;
    for item in items {
        let section_bytes = batch_section(&item.1).len() + 2;
        if !group.is_empty() && group_bytes + section_bytes > limit {
            groups.push(std::mem::take(&mut group));
            group_bytes = 0;
        }
        group_bytes += section_bytes;
        group.push(item);
    }
    if !group.is_empty() {
        groups.push(group);
    }
    groups
}

/// The combined text of one batch group: every item's section intact.
fn batch_text(group: &[(PathBuf, Map<String, Value>)]) -> String {
    let sections: Vec<String> = group
        .iter()
        .map(|(_, document)| batch_section(document))
        .collect();
    if sections.len() == 1 {
        return sections.into_iter().next().unwrap_or_default();
    }
    format!(
        "{} queued messages:\n\n{}",
        sections.len(),
        sections.join("\n\n")
    )
}

/// `now` when the item asks for it, or is urgent and does not ask otherwise.
fn delivers_now(document: &Map<String, Value>) -> bool {
    match document.get("deliver").and_then(Value::as_str) {
        Some("now") => true,
        Some(_) => false,
        None => priority_of(document) == Priority::Urgent,
    }
}

/// The priority ordering and fairness use (#2834): a child-done notice is
/// normal in memory only. Events keep the stored fields.
fn effective_priority(path: &Path, document: &Map<String, Value>) -> Priority {
    effective_priority_of(classify(path, document), document)
}

fn effective_priority_of(class: ItemClass, document: &Map<String, Value>) -> Priority {
    if class == ItemClass::ChildDone {
        Priority::Normal
    } else {
        priority_of(document)
    }
}

/// Whether ordering may write the item mid-turn: a child-done notice is
/// turn-boundary in memory only, apart from the fairness release an aged
/// normal item can win.
fn effective_delivers_now(class: ItemClass, document: &Map<String, Value>) -> bool {
    class != ItemClass::ChildDone && delivers_now(document)
}

fn priority_rank(priority: Priority) -> u8 {
    match priority {
        Priority::Urgent => 0,
        Priority::Normal => 1,
        Priority::Low => 2,
    }
}

/// An urgent item's rank: owner, peer, then watcher. A child-done notice
/// is never effectively urgent, so it never reaches this rank.
fn urgent_rank(class: ItemClass) -> u8 {
    match class {
        ItemClass::Owner => 0,
        ItemClass::Peer => 1,
        ItemClass::Watcher | ItemClass::ChildDone => 2,
    }
}

/// An input written to the harness that has not started yet.
#[derive(Debug)]
struct Written {
    queue_id: String,
    uuid: String,
    inflight: PathBuf,
    lane: PathBuf,
    document: Map<String, Value>,
    written_at: Instant,
    queued_at: Option<Instant>,
    /// The items' claim locks, held while they are inflight (#1480).
    _claims: Vec<agent_queue::fsio::HeldLock>,
    /// Extra items delivered in the same combined input (#1479); empty for a
    /// single-item delivery. Settled with the primary item on Started and
    /// returned with it on Cancelled.
    batch: Vec<BatchMember>,
}

/// One extra item of a combined turn-boundary input (#1479).
#[derive(Debug)]
struct BatchMember {
    queue_id: String,
    inflight: PathBuf,
    lane: PathBuf,
    document: Map<String, Value>,
}

struct Harness {
    child: Child,
    /// Lines for the writer thread, which owns the harness's stdin, so a harness that stops
    /// reading never blocks the main loop. Dropping it closes the harness's input.
    input: Option<Sender<Vec<u8>>>,
    instance: u64,
    initialized: bool,
    spawned_at: Instant,
    /// When the process was seen to exit; its output may still be draining.
    exited_at: Option<Instant>,
    /// The last lines of its stderr, for the exit event (#2248).
    stderr: Option<Arc<stderr_tail::Shared>>,
}

/// How long an exit waits for the harness's stderr to reach its end once the harness's process
/// group is gone; only a process outside the group can hold it open longer.
const STDERR_TAIL_WAIT: Duration = Duration::from_secs(2);

impl Drop for Harness {
    /// A wrapper that leaves on an error must not orphan its harness, which runs in its own
    /// process group: end it the way a stop deadline does.
    fn drop(&mut self) {
        drop(self.input.take());
        if matches!(self.child.try_wait(), Ok(None)) {
            terminate_group(&mut self.child);
        }
    }
}

/// A permission prompt the harness waits on.
#[derive(Debug)]
struct PendingApproval {
    id: String,
    request_id: String,
    tool: String,
    summary: String,
    detail: String,
    complete: bool,
    reason: String,
    reason_type: String,
    blocked_path: Option<String>,
    input: Value,
    tool_use_id: String,
    /// The prompt's decision stage, for adapters whose answer names it.
    requirement: Option<Value>,
    /// The prompt's offered choices, for adapters whose answer picks one.
    choices: Vec<claude::ApprovalChoice>,
    /// An answer couldn't be built or delivered (#3473): the prompt stays
    /// held, an update may make it answerable, and the error is logged once
    /// per offered shape rather than every tick.
    answer_failed: bool,
    /// The failed answer was the deadline's own denial, so an update that
    /// makes the prompt answerable retries it at once.
    retry_on_update: bool,
    asked_at: Instant,
    deadline: Instant,
    causation: Option<String>,
}

/// How long the queued chat message that carried an accepted answer is looked for, to be taken
/// as consumed instead of typed.
/// Longest console input the wrapper queues (#670). Its worst JSON escape,
/// six bytes for one control character, is one of the legal frames
/// [`control::MAX_REQUEST_BYTES`] is derived from (#3045).
pub const CONSOLE_INPUT_MAX_BYTES: usize = 48 * 1024;

/// An excerpt of refused console text that records its shape without
/// quoting it: the first four characters and the byte count.
fn masked_excerpt(text: &str) -> String {
    let visible: String = text.chars().take(4).collect();
    if text.chars().count() > 4 {
        format!("{visible}…({} bytes)", text.len())
    } else {
        visible
    }
}

/// The `approvals` answer: the oldest rows that fit one control response
/// whole, with `pending` and `omitted` naming the rest, so a backlog no
/// answer could carry is a usable list and a count rather than a truncated
/// line or a refusal with nothing to answer (#3045). Rows are bounded field
/// by field at ingestion, so the first always fits.
fn approvals_answer(approvals: &[PendingApproval]) -> Value {
    let skeleton = json!({"ok": true, "approvals": [], "pending": approvals.len(),
                          "omitted": approvals.len()});
    let mut used = serde_json::to_vec(&skeleton).map_or(0, |bytes| bytes.len());
    let mut rows = Vec::new();
    for pending in approvals {
        let row = json!({
            "id": pending.id,
            "tool": pending.tool,
            "summary": pending.summary,
            "detail": pending.detail,
            "complete": pending.complete,
            "reason": pending.reason,
            "reason_type": pending.reason_type,
            "blocked_path": pending.blocked_path,
            "tool_use_id": pending.tool_use_id,
            "waiting_s": pending.asked_at.elapsed().as_secs(),
            "remaining_s": pending.deadline.saturating_duration_since(Instant::now()).as_secs(),
        });
        let cost = serde_json::to_vec(&row).map_or(usize::MAX, |bytes| bytes.len())
            + usize::from(!rows.is_empty());
        if used.saturating_add(cost) > control::MAX_RESPONSE_BYTES {
            break;
        }
        used += cost;
        rows.push(row);
    }
    json!({"ok": true, "pending": approvals.len(),
           "omitted": approvals.len() - rows.len(), "approvals": rows})
}

const CONSUME_WINDOW: Duration = Duration::from_secs(600);
/// Longest reason an approver may give with a denial, in bytes.
const ANSWER_REASON_BYTES: usize = 500;

/// One tool call in flight: its tool, summary, start, and the reply it sends, if any.
type ToolCall = (String, String, Instant, Option<ReplyCall>);

enum Message {
    Line(u64, String),
    Eof(u64),
    Control(control::Request),
}

fn control_message(request: control::Request) -> Message {
    Message::Control(request)
}

fn fail(message: impl Into<String>) -> crate::agent::AgentError {
    crate::agent::AgentError::Delivery(message.into())
}

type Result<T> = std::result::Result<T, crate::agent::AgentError>;

fn io_fail(action: &str, error: impl std::fmt::Display) -> crate::agent::AgentError {
    fail(format!("{action}: {error}"))
}

/// One interrupt the harness has not answered yet (#3091). The
/// `/interrupt MSG` follow-up is already queued durably, because a
/// claimed interrupt on a silent harness is outcome-unknown and its
/// message must not be lost with the caller's wait (#3045) — and the
/// caller is proved while it is still alive, which a late answer
/// cannot do. What waits for the answer is delivery: the queue
/// delivers nothing while an interrupt stands here, a refusal
/// cancels the follow-up untyped and holds nothing, and an answer
/// that never comes releases the queue as unknown.
struct PendingControl {
    reply: SyncSender<Value>,
    /// The console answer for the queued follow-up, when one was named.
    follow: Option<Value>,
    /// The exact turn named on the wire, when the harness takes one.
    turn: Option<String>,
    /// When the control server stops waiting for this answer.
    deadline: Instant,
    /// The post-interrupt hold standing before this interrupt's
    /// follow-up was queued (#3091): queuing a console line clears
    /// it, and a refusal must give it back.
    prior_hold: Option<Instant>,
    /// A recovery interrupt (#3473): the work queued behind the hung turn
    /// is the whole point, so it runs at once instead of waiting out the
    /// bare interrupt's hold.
    release_queue: bool,
}

/// The running wrapper.
struct Wrapper {
    config: WrapperConfig,
    writer: EventWriter,
    queue_root: PathBuf,
    directories: QueueDirectories,
    queue_identity: DirectoryIdentity,
    sender: Sender<Message>,
    harness: Option<Harness>,
    next_instance: u64,
    busy: bool,
    turn_causation: Option<String>,
    turn_started: Option<Instant>,
    /// The exact turn the harness reported started and has not
    /// finished (#3091): the first input that started the open turn,
    /// cleared when it ends. `current` is a different thing — a
    /// written-but-unstarted input — and an interrupt naming it
    /// targeted a turn that was not running.
    running_turn: Option<String>,
    current: Option<Written>,
    /// Harness input id of a turn the acknowledgement deadline filed
    /// failed while a relay that takes no mid-turn input still held
    /// it (#1233 review). Filing it empties `current` while `busy`
    /// is still false, so without this the delivery gate reopened
    /// and the next input went into a relay that already had a turn
    /// running, beyond cancel, TTL, supersede and the interrupt
    /// hold again. The turn's own result clears it, and so does the
    /// harness exiting; both relays name the id in every result.
    unsettled_turn: Option<String>,
    started_inputs: HashMap<String, String>,
    tools: HashMap<String, ToolCall>,
    /// Permission prompts waiting for the owner, oldest first.
    approvals: Vec<PendingApproval>,
    /// Queued chat messages that carried an accepted answer: queue ID to approval ID.
    consume: HashMap<String, (String, Instant)>,
    /// Refusals of this turn's tool calls, by call ID, for its `permission.denied` events.
    denials: HashMap<String, Value>,
    pending_controls: HashMap<String, PendingControl>,
    /// Approval decides the host hasn't answered (#3473), by the wrapper's
    /// own control ID: approval, tool use, tool, summary, decision and
    /// causation, so a refusal lands in the log as itself instead of as an
    /// unknown input's cancellation.
    pending_approval_controls: HashMap<String, Value>,
    next_request: u64,
    interrupt_requested: bool,
    /// The last progress event this wrapper wrote (#3473), so a recovery
    /// step can name the exact turn and progress it judged and be refused
    /// here, atomically with the wrapper's own state, if either moved.
    last_progress_seq: u64,
    /// Set by the control threads when a stop is answered there (#2695); folded into
    /// `stopping` at the loop top and inside exit handling, so an answered stop can
    /// never lose to a restart-limit give-up in the same handling.
    stop_requested: Arc<AtomicBool>,
    stopping: Option<String>,
    stop_deadline: Option<Instant>,
    /// Deliver nothing until released (a takeover holds deliveries while it waits for the turn
    /// to end, so no new turn starts between its check and its stop).
    held: bool,
    /// After a bare console interrupt, hold queued deliveries until the next
    /// console line or this deadline (#1879 agentctl-headless-console-paved-flow).
    interrupt_hold_until: Option<Instant>,
    status: &'static str,
    rescan: bool,
    last_scan: Instant,
    pause_until: Option<Instant>,
    restarts: Vec<Instant>,
    restart_at: Option<Instant>,
    /// The harness died inside a turn: tell the agent once the next harness runs.
    restart_notice: bool,
    /// The harness minted `config.session` and the record hasn't taken
    /// it yet (#1233): every init and every launch retries the write,
    /// and a sidecar beside the record carries it across a wrapper
    /// restart meanwhile.
    unpersisted_session: bool,
    /// Declared arguments waiting for a turn-boundary relaunch (#1396).
    pending_relaunch: Option<Vec<String>>,
    /// A relaunch termination is in flight: the exit restarts at once.
    relaunching: bool,
    /// When the harness last finished a turn or started; the clock for an input that was
    /// queued but never started.
    idle_since: Instant,
    /// Harness PID whose post-exec identity still needs pinning (#1221).
    pin_pid: Option<u32>,
    /// Last identity pinned for `pin_pid`, when one was observed.
    pin_identity: Option<agent_queue::identity::ProcessIdentity>,
    /// Whether pinning is unfinished (failed, or only a provisional
    /// interpreter identity): the main loop keeps retrying it.
    pin_pending: bool,
    /// Whether the last hooks pin attempt failed and must be retried even
    /// when the observed identity has not changed.
    pin_hook_failed: bool,
    /// The failure the event log already carries for this pin, so a
    /// retry meeting the same reason doesn't emit it again. A
    /// malformed departure marker otherwise put every respawning
    /// wrapper into an error event per retry until an operator
    /// cleared it, and retention could evict real history for spam.
    pin_error: Option<String>,
    /// When pinning was last attempted, to pace retries.
    pin_last_attempt: Instant,
    /// Completed turn boundaries so far (#2590: fairness is counted in turns, never seconds).
    boundary: u64,
    /// Whether the running turn has started a normal-priority input.
    turn_had_normal: bool,
    /// Consecutive boundaries that started no normal input while one waited.
    urgent_only_boundaries: u32,
    /// Boundary at which each pending normal input was first seen waiting.
    normal_seen_at: HashMap<String, u64>,
    /// Urgent inputs started mid-turn in the running turn (in-turn backstop).
    turn_mid_urgent_starts: u32,
    /// Bridge states a chat event wakes, and when discovery last proved them
    /// (`#3178 headless-push-events`). A bridge that starts meanwhile waits
    /// for the next refresh or its own polls, whichever comes first.
    push_states: Vec<PathBuf>,
    push_refreshed: Option<Instant>,
}

/// How often the wrapper re-proves which bridges serve its registry. The
/// scan reads the registry's bridges and the per-user index, which no event
/// should pay for on its own.
const PUSH_REFRESH: Duration = Duration::from_secs(30);

impl Wrapper {
    fn emit(&mut self, kind: &str, causation: Option<&str>, data: Value) -> Result<u64> {
        let notify = super::push::should_notify(kind, causation, &data);
        let seq = self
            .writer
            .append(kind, causation, data)
            .map_err(|error| io_fail("write event log", error))?;
        if super::watch::is_progress(kind) {
            self.last_progress_seq = seq;
        }
        if notify {
            self.wake_bridges();
        }
        Ok(seq)
    }

    /// Wake each discovered bridge for the event just appended (`#3178`).
    /// The append comes first and the datagram second, so a bridge that runs
    /// at once reads the event that woke it. Nothing here may fail the
    /// wrapper: discovery that finds no bridge, and a socket that takes no
    /// datagram, both leave the bridge's replay and polls to find the log.
    fn wake_bridges(&mut self) {
        if !super::push::enabled() {
            return;
        }
        if self
            .push_refreshed
            .is_none_or(|at| at.elapsed() >= PUSH_REFRESH)
        {
            self.push_refreshed = Some(Instant::now());
            self.push_states = super::push::bridge_states(&self.config.agent_directory);
        }
        let _ = super::push::notify_states(&self.push_states, &self.config.agent);
    }

    fn set_status(&mut self, status: &'static str) -> Result<()> {
        if self.status != status {
            self.status = status;
            self.emit("status", None, json!({"status": status}))?;
        }
        Ok(())
    }

    /// Retry the record write for a discovered session the record
    /// hasn't taken yet. Answers a mismatch by name; a transient
    /// failure is logged and stays owed, because the wrapper and its
    /// sidecar already hold the real session.
    fn retry_discovered_session(&mut self, hooks: &dyn Hooks) -> Result<Option<String>> {
        if !self.unpersisted_session {
            return Ok(None);
        }
        match hooks.session_discovered(&self.config.session) {
            Ok(()) => {
                self.unpersisted_session = false;
                let _ =
                    std::fs::remove_file(self.config.agent_directory.join(DISCOVERED_SESSION_FILE));
                Ok(None)
            }
            Err(SessionPersistError::Transient(message)) => {
                self.emit(
                    "error",
                    None,
                    json!({"class": "record_session_identity",
                           "session": self.config.session, "message": message}),
                )?;
                Ok(None)
            }
            Err(SessionPersistError::Mismatch(message)) => Ok(Some(message)),
        }
    }

    fn spawn_harness(&mut self, hooks: &dyn Hooks) -> Result<()> {
        if let Some(message) = self.retry_discovered_session(hooks)? {
            return Err(fail(message));
        }
        let transcript_exists = self.config.transcript().is_some_and(|path| path.is_file());
        let (session, resume) = self
            .config
            .adapter
            .launch_session(&self.config.session, transcript_exists)
            .map_err(|error| io_fail("read harness conversation binding", error))?;
        let mut argv: Vec<String> = self.config.command[1..].to_vec();
        argv.extend(self.config.adapter.launch_arguments(
            resume,
            &session,
            &self.config.arguments,
            self.config.approvals,
        ));
        let mut command = Command::new(&self.config.command[0]);
        command
            .args(&argv)
            .current_dir(&self.config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Piped, not inherited (#2248): the reader copies it on to the wrapper's own stderr
            // and keeps its last lines for the exit event.
            .stderr(Stdio::piped())
            .process_group(0);
        for entry in &self.config.environment {
            if let Some((name, value)) = entry.split_once('=') {
                command.env(name, value);
            }
        }
        for name in &self.config.unset_env {
            command.env_remove(name);
        }
        // Last, and so not the profile's to set or unset (#3328
        // review): this name is how the lane's own agentctl calls say
        // who they are, and a profile entry or an `unset_env` naming it
        // would leave the harness speaking for another lane, or for
        // nobody.
        command.env("AGENTCTL_AGENT", &self.config.agent);
        let mut child = command
            .spawn()
            .map_err(|error| io_fail(&format!("start {}", self.config.command[0]), error))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let mut stdin = child.stdin.take().expect("piped stdin");
        self.next_instance += 1;
        let instance = self.next_instance;
        let sender = self.sender.clone();
        let pid = child.id();
        // Own the child before anything else can fail, so an error ends it (see `Drop`).
        let (input, lines) = mpsc::channel::<Vec<u8>>();
        self.harness = Some(Harness {
            child,
            input: Some(input),
            instance,
            initialized: false,
            spawned_at: Instant::now(),
            exited_at: None,
            stderr: None,
        });
        let tail = stderr_tail::spawn(stderr, std::io::stderr())
            .map_err(|error| io_fail("start harness stderr reader", error))?;
        if let Some(harness) = self.harness.as_mut() {
            harness.stderr = Some(tail);
        }
        thread::Builder::new()
            .name("headless-harness-stdout".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut buffer = Vec::new();
                loop {
                    buffer.clear();
                    match reader.read_until(b'\n', &mut buffer) {
                        Ok(0) => break,
                        Ok(_) => {
                            // A line that is not UTF-8 is still a line, not the end of output.
                            let line = String::from_utf8_lossy(&buffer)
                                .trim_end_matches(['\n', '\r'])
                                .to_owned();
                            if sender.send(Message::Line(instance, line)).is_err() {
                                return;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = sender.send(Message::Eof(instance));
            })
            .map_err(|error| io_fail("start harness reader", error))?;
        thread::Builder::new()
            .name("headless-harness-stdin".to_owned())
            .spawn(move || {
                for line in lines {
                    if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| io_fail("start harness writer", error))?;
        // The adapter's opening lines (a handshake, a session open) go
        // before any queued input; delivery waits for `Init` when the
        // adapter says the handshake has to land first.
        for hello in self.config.adapter.hello_lines(
            resume,
            &self.config.session,
            &self.config.cwd,
            super::adapter::declared_effort(&self.config.arguments),
            &self.config.arguments,
            self.config.approvals,
        ) {
            self.write_harness(hello);
        }
        // A new spawn must never keep a previous run's identity: both files
        // are cleared inside the pin attempt, then re-observed post-exec.
        self.pin_pid = Some(pid);
        self.pin_identity = self.record_harness(pid);
        self.pin_last_attempt = Instant::now();
        let digest = format!(
            "{:x}",
            Sha256::digest(self.config.command.join("\0") + "\0" + &argv.join("\0"))
        );
        self.emit(
            "lifecycle.harness_spawned",
            None,
            json!({"pid": pid, "resume": resume, "argv_sha256": digest}),
        )?;
        // Operator arguments this launch left off (#2247): said once per
        // spawn, where `tail` and the watcher see it.
        for warning in self.config.adapter.launch_warnings(&self.config.arguments) {
            self.emit(
                "error",
                None,
                json!({"class": "harness_arguments", "message": warning}),
            )?;
        }
        match hooks.harness_spawned(pid) {
            Ok(()) => {
                self.pin_succeeded();
                // A provisional interpreter pin stays pending: the loop re-pins post-exec.
                self.pin_pending =
                    agent_queue::identity::observe(u64::from(pid)).is_ok_and(|live| {
                        agent_queue::identity::executable_is_interpreter(&live.executable_path)
                    });
            }
            Err(message) => self.pin_failed(&message)?,
        }
        self.rescan = true;
        Ok(())
    }

    /// A hooks pin landed: nothing is owed, and a later failure is
    /// news again even when it reads the same.
    fn pin_succeeded(&mut self) {
        self.pin_hook_failed = false;
        self.pin_error = None;
    }

    /// A hooks pin failed and stays owed, and the event log hears
    /// each reason once. The reason is remembered only after the
    /// emit answers, because recording it first let one transient
    /// event-log failure silence that reason for good while the
    /// retry went on meeting it; at worst a failure that lands
    /// after the line itself repeats that one line, which is the
    /// cheaper side of the trade. The pin stays owed and paced
    /// either way, since both flags land before the emit.
    fn pin_failed(&mut self, message: &str) -> Result<()> {
        self.pin_pending = true;
        self.pin_hook_failed = true;
        if self.pin_error.as_deref() == Some(message) {
            return Ok(());
        }
        self.emit(
            "error",
            None,
            json!({"class": "record_harness_identity", "message": message}),
        )?;
        self.pin_error = Some(message.to_owned());
        Ok(())
    }

    /// Whether the pin retry is due at `now`. A hook that failed
    /// retries on seconds rather than the exec watch's quarter
    /// second, since nothing it waits for — a journal finishing,
    /// a marker an operator clears, a lock freeing — moves that
    /// fast, and each attempt scans the registry's journals; a
    /// pin that's only provisional keeps the quarter second, and
    /// a settled pin still watches for a later exec once a second.
    fn pin_retry_due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.pin_last_attempt)
            >= if self.pin_hook_failed {
                Duration::from_secs(5)
            } else if self.pin_pending {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(1)
            }
    }

    /// Retry an unfinished post-exec pin (#1221): re-observe the harness and,
    /// when its identity changed or was never pinned, rewrite `harness.json`
    /// and ask the hooks to re-pin the record. Paced by the caller.
    fn retry_pin(&mut self, hooks: &dyn Hooks) {
        let Some(pid) = self.pin_pid else { return };
        if self.harness.as_ref().is_none_or(|h| h.child.id() != pid) {
            return;
        }
        self.pin_last_attempt = Instant::now();
        let Ok(live) = agent_queue::identity::observe(u64::from(pid)) else {
            return;
        };
        let changed = self
            .pin_identity
            .as_ref()
            .is_none_or(|pinned| *pinned != live.identity);
        let interpreter = agent_queue::identity::executable_is_interpreter(&live.executable_path);
        if !changed && !self.pin_hook_failed {
            // Already pinned at this identity; keep watching while it is
            // only a provisional interpreter image.
            self.pin_pending = interpreter;
            return;
        }
        if changed {
            self.pin_identity = self.record_harness(pid);
        }
        match hooks.harness_spawned(pid) {
            Ok(()) => {
                self.pin_succeeded();
                self.pin_pending = interpreter;
                if changed {
                    let _ = self.emit(
                        "lifecycle.harness_identity",
                        None,
                        json!({"pid": pid, "provisional": interpreter}),
                    );
                }
            }
            Err(message) => {
                // An event log that can't take the line doesn't stop
                // the loop, and the reason stays unremembered, so
                // the next paced retry says it again.
                let _ = self.pin_failed(&message);
            }
        }
    }

    /// Settle `inflight/` items before a harness gets anything: proven by the transcript to
    /// `processed/`, provably unread back to their lane (#2668), the rest quarantined only
    /// when `quarantine` is set. Only wrapper start quarantines; before a harness restart an
    /// ambiguous item stays inflight (and says so) instead of being consumed on a guess once
    /// per attempt.
    ///
    /// Decision (#2668 review): the restart settle still returns provably-unread items on
    /// every attempt — only quarantining is once per wrapper start — so one transient crash
    /// does not strand an input until the wrapper itself restarts. There is deliberately no
    /// delivery-attempts cap on returning: a harness that exited before queueing never saw
    /// the input, so the input cannot be what crashes it; an input that crashes a harness
    /// after queueing fails closed below and is quarantined at the next wrapper start.
    fn recover(&mut self, quarantine: bool) -> Result<()> {
        let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
        // Transcript proof below can settle an inflight barrier, so
        // the work it held takes its exemption while it still stands.
        queue::record_delivery_order_holds(&self.directories)?;
        let transcript = self.config.transcript();
        let mut items = Vec::new();
        for path in queue::json_paths(&self.directories.inflight)? {
            let Ok(document) = queue::load_message(&path) else {
                continue;
            };
            items.push((path, document));
        }
        // One delivery group: a combined batch shares its batch id (and harness input id);
        // a lone input is its own group.
        let group_of = |document: &Map<String, Value>| -> Option<String> {
            document
                .get("batch_id")
                .or_else(|| document.get("harness_input_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        // Groups no member may be returned for: a queued stamp anywhere inflight (only a
        // batch head is stamped when the harness queues the combined input), or a member
        // already settled to processed/ or quarantined to failed/ — Started and the ack
        // deadline both settle the head first, so an interrupted settlement must not
        // strand the rest into a second delivery when the transcript proof cannot see
        // members one by one (#2668 review).
        let mut settled_groups: HashSet<String> = items
            .iter()
            .filter(|(_, document)| document.contains_key("harness_queued_at"))
            .filter_map(|(_, document)| group_of(document))
            .collect();
        let inflight_batches: HashSet<String> = items
            .iter()
            .filter_map(|(_, document)| {
                document
                    .get("batch_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        if !inflight_batches.is_empty() {
            // Bound the settled scan (#2668 review): a settled or quarantined head was
            // written no earlier than its members were claimed, so older files cannot
            // name an inflight batch. Ten minutes of margin covers clock steps and
            // coarse file timestamps. Without a usable claim stamp on every batch
            // item, scan everything. Metadata doubt includes the file.
            let batch_items: Vec<&Map<String, Value>> = items
                .iter()
                .map(|(_, document)| document)
                .filter(|document| document.contains_key("batch_id"))
                .collect();
            let settled_since = if batch_items.iter().all(|document| {
                document
                    .get("inflight_at")
                    .and_then(Value::as_f64)
                    .is_some()
            }) {
                batch_items
                    .iter()
                    .filter_map(|document| document.get("inflight_at").and_then(Value::as_f64))
                    .reduce(f64::min)
                    .map(|seconds| {
                        std::time::UNIX_EPOCH + Duration::from_secs_f64((seconds - 600.0).max(0.0))
                    })
            } else {
                None
            };
            // Processed (Started settled the head first) and failed (the ack deadline
            // quarantined the head) both settle a group.
            for directory in [&self.directories.processed, &self.directories.failed] {
                for path in queue::json_paths(directory)? {
                    if let Some(since) = settled_since {
                        if let Ok(modified) =
                            std::fs::metadata(&path).and_then(|metadata| metadata.modified())
                        {
                            if modified < since {
                                continue;
                            }
                        }
                    }
                    let Ok(document) = queue::load_message(&path) else {
                        continue;
                    };
                    if let Some(group) = group_of(&document) {
                        if inflight_batches.contains(&group) {
                            settled_groups.insert(group);
                        }
                    }
                }
            }
        }
        // One transcript verdict per (input id, text, write second): id-exact proofs
        // share it across a batch group, prompt-based proofs still judge each
        // member's own text, and enqueue ordering is judged at second granularity.
        let mut verdicts: HashMap<(String, String, Option<i64>), TranscriptVerdict> =
            HashMap::new();
        for (path, mut document) in items {
            let uuid = document
                .get("harness_input_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let written = document.contains_key("paste_started_at");
            let written_at = document.get("paste_started_at").and_then(Value::as_f64);
            let text = document
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let verdict = match (&uuid, &transcript) {
                (Some(uuid), Some(transcript)) if written => *verdicts
                    .entry((uuid.clone(), text.to_owned(), written_at.map(|s| s as i64)))
                    .or_insert_with(|| {
                        self.config
                            .adapter
                            .transcript_verdict(transcript, uuid, text, written_at)
                    }),
                _ => TranscriptVerdict::Unknown,
            };
            if verdict != TranscriptVerdict::Received {
                // #2668: written to a harness that exited before queueing it (no queued stamp
                // anywhere in its group, no member already settled) with the transcript
                // proving no turn began: the model provably never read it, so it returns to
                // its lane. Anything less than that proof — no transcript to consult, a
                // queued stamp, any transcript record of the input, a batch member on a
                // prompt-only proof — stays for the sweep or a later settle, never replayed
                // on a guess.
                let group = group_of(&document);
                // Another copy can bar the return as it bars a pane
                // repend — a decisive filing, a processed record, a
                // retirement — and a set that can't be judged stays
                // for recovery, which refuses it by name.
                let copies_block = queue::message_id_from_path(&path).is_ok_and(|identifier| {
                    !matches!(
                        queue::inflight_copies_block_repend(&self.directories, &identifier),
                        Ok(false)
                    )
                });
                let unread = verdict == TranscriptVerdict::Absent
                    && !copies_block
                    && !document.contains_key("harness_queued_at")
                    && !(document.contains_key("batch_id")
                        && !self.config.adapter.transcript_proof_names_input_id())
                    && match &group {
                        Some(group) => !settled_groups.contains(group),
                        None => true,
                    };
                if unread {
                    let lane = match document.get("inflight_from").and_then(Value::as_str) {
                        Some("inbox") => self.directories.inbox.clone(),
                        Some("inbox.v2") => self.directories.inbox_v2.clone(),
                        _ => continue,
                    };
                    if !lane.is_dir() {
                        continue;
                    }
                    let queue_id = queue::message_id_from_path(&path)?;
                    strip_stamps(&mut document);
                    document.remove("possibly_submitted");
                    document.remove("inflight_at");
                    document.remove("harness_queued_at");
                    document.insert("delivery_state".to_owned(), json!("pending"));
                    let filename = path
                        .file_name()
                        .expect("listed path has a file name")
                        .to_owned();
                    // Move first, then rewrite (#2668 review): a crash between the two
                    // leaves the item pending with claim stamps the next claim overwrites,
                    // never stamp-less in inflight/ where only quarantine could take it.
                    let destination = lane.join(&filename);
                    if destination.is_file() {
                        // A pending copy an older queue holds merges
                        // with the claim instead of refusing it.
                        let merged = queue::merge_queue_copies(
                            &queue_id,
                            &[
                                queue::QueueCopy {
                                    state: queue::MessageState::Pending,
                                    document: queue::load_message(&destination)?,
                                    path: destination.clone(),
                                },
                                queue::QueueCopy {
                                    state: queue::MessageState::Pending,
                                    document,
                                    path: path.clone(),
                                },
                            ],
                        )?;
                        atomic_json(&destination, &Value::Object(merged))?;
                        queue::remove_queue_copy(&path)?;
                    } else {
                        transition(&path, &destination)?;
                        atomic_json(&destination, &Value::Object(document))?;
                    }
                    queue::remove_claim_lock(&self.directories, &filename);
                    self.emit(
                        "input.repended",
                        Some(&queue_id),
                        json!({"queue_id": queue_id, "harness_input_id": uuid.clone(),
                               "reason": "the harness exited before queueing it and no transcript turn exists; returned to its lane"}),
                    )?;
                } else if !quarantine && written {
                    // Held ambiguous: visible at once, not only whenever the wrapper next
                    // starts and quarantines it.
                    let queue_id = queue::message_id_from_path(&path)?;
                    self.emit(
                        "input.held",
                        Some(&queue_id),
                        json!({"queue_id": queue_id, "harness_input_id": uuid.clone(),
                               "reason": "delivery unproven; left inflight for wrapper-start recovery"}),
                    )?;
                }
                continue;
            }
            let queue_id = queue::message_id_from_path(&path)?;
            // The set as it stands, before the rewrite below strips
            // the claim's stamps: a torn or disagreeing duplicate
            // refuses with the claim identical, as recovery has it.
            queue::judged_inflight_copies(&self.directories, &path)?;
            strip_stamps(&mut document);
            document.insert("delivery_state".to_owned(), json!("processed"));
            document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
            document.insert("recovered".to_owned(), json!("transcript"));
            atomic_json(&path, &Value::Object(document))?;
            queue::transition_into_processed(&self.directories, &path)?;
            self.emit(
                "input.started",
                Some(&queue_id),
                json!({"queue_id": queue_id, "harness_input_id": uuid, "recovered": "transcript"}),
            )?;
        }
        if quarantine {
            for queue_id in recover_inflight(&self.directories)? {
                self.emit(
                    "error",
                    Some(&queue_id),
                    json!({"class": "possibly_submitted", "queue_id": queue_id,
                           "message": "an input written before a restart is not in the transcript; quarantined, never replayed"}),
                )?;
            }
        }
        Ok(())
    }

    /// The live pending items in queue order, each with its document.
    /// Ordering derives busy and idle delivery order from that order
    /// (#2834). Unreadable items are quarantined as `invalid_message`.
    /// Scheduling scans only:
    /// this runs when `maybe_deliver` passes its gates, so dead filing
    /// below is filing before scheduling, not a reaper, and an item that
    /// expires while an input is in flight is filed at the next scan.
    fn pending(&mut self) -> Result<Vec<(PathBuf, Map<String, Value>)>> {
        // The wrapper doesn't enforce the pending bound, but the queue
        // can change hands, and this scan can settle the barrier by
        // filing dead work or a tombstone. Record the hold first, as a
        // pane drain does; the lock is taken only when there's a stamp
        // to write, since this scan runs often.
        if queue::unrecorded_delivery_order_holds(&self.directories) {
            let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            queue::record_delivery_order_holds(&self.directories)?;
        }
        // Copies before selection, under the lock only when a
        // duplicate or a processed barrier stands. A headless queue
        // runs no proof scan, so a processed record beside a failed
        // barrier settles here or waits for a cancel forever; a
        // pending copy another copy holds or settles never reaches
        // selection, because a claim-time hold alone would spin the
        // rescan loop on the same item.
        let mut held_duplicates: HashSet<String> = HashSet::new();
        let duplicate_standing = queue::processed_failed_barrier_standing(&self.directories)
            || pending_in_queue_order(&self.directories).is_ok_and(|paths| {
                paths.iter().any(|path| {
                    queue::message_id_from_path(path).is_ok_and(|identifier| {
                        queue::queue_copy_paths(&self.directories, &identifier).len() > 1
                    })
                })
            });
        if duplicate_standing {
            let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            queue::record_delivery_order_holds(&self.directories)?;
            queue::settle_processed_failed_barriers(&self.directories)?;
            for path in pending_in_queue_order(&self.directories)? {
                if let queue::PendingClaim::Held(_) =
                    queue::judge_pending_claim(&self.directories, &path)?
                {
                    if let Ok(identifier) = queue::message_id_from_path(&path) {
                        held_duplicates.insert(identifier);
                    }
                }
            }
        }
        let scan_now = queue::now_millis();
        let mut items = Vec::new();
        let mut dead: Vec<(PathBuf, Map<String, Value>, &'static str, String)> = Vec::new();
        for path in pending_in_queue_order(&self.directories)? {
            if queue::message_id_from_path(&path)
                .is_ok_and(|identifier| held_duplicates.contains(&identifier))
            {
                continue;
            }
            let loaded = queue::load_message(&path);
            // #2838: a proved bare slash command needs an interactive
            // pane. One found here (a record that changed mode, a copied
            // queue) is filed, never handed to the harness to interpret
            // with no idle gate or answer proof, and never held in front
            // of the items behind it. Re-read under the delivery lock, as
            // the quarantine below is written under it.
            if loaded
                .as_ref()
                .is_ok_and(|document| document.contains_key("raw_slash"))
            {
                let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
                match queue::load_message(&path) {
                    Ok(document) if document.contains_key("raw_slash") => {
                        let identifier = queue::message_id_from_path(&path)?;
                        if let Some((outcome, detail)) = crate::agent::file_headless_raw_slash(
                            &self.queue_root,
                            &self.directories,
                            &path,
                            &document,
                        )? {
                            self.emit(
                                "error",
                                Some(&identifier),
                                json!({"class": outcome, "queue_id": identifier, "message": detail}),
                            )?;
                        }
                        continue;
                    }
                    Err(_) if !path.exists() => continue,
                    _ => {}
                }
            }
            // A text that can never be handed over (blank once the text rule is applied) is
            // filed as undeliverable, never held in front of the items behind it (#2804).
            let undeliverable = loaded.as_ref().ok().and_then(|document| {
                let text = document.get("text").and_then(Value::as_str)?;
                let identifier = document.get("id").and_then(Value::as_str);
                crate::agent::stored_undeliverable(text, identifier, None)
            });
            match loaded {
                Ok(document)
                    if undeliverable.is_none()
                        && document
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.is_empty()) =>
                {
                    // #2834 Slice D: a valid, deliverable item that is
                    // dead at the scan instant (a tombstone, a copy
                    // already in `cancelled/`, a passed or invalid
                    // `not_after`, by the queue's one test) is no head,
                    // backlog, or barrier and takes no size capacity.
                    // Raw-slash and invalid filing above keep their
                    // precedence, so a tombstoned invalid item still
                    // files as invalid. Consumed approvals were settled
                    // before scheduling, in `maybe_deliver`.
                    let reason = queue::message_id_from_path(&path)
                        .ok()
                        .and_then(|identifier| {
                            set_aside_reason(&self.directories, &identifier, &document, scan_now)
                        });
                    match reason {
                        Some((reason, detail)) => dead.push((path, document, reason, detail)),
                        None => items.push((path, document)),
                    }
                }
                Ok(_) | Err(_) => {
                    let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
                    if path.exists() {
                        let error = undeliverable.map_or_else(
                            || "queued item is not an object with a nonempty text".to_owned(),
                            |reason| agent_queue::text::undeliverable(&reason.to_string()),
                        );
                        let error = error.as_str();
                        let identifier = queue::quarantine_raw(
                            &path,
                            &self.directories.failed,
                            "invalid_message",
                            error,
                        )?;
                        self.emit(
                            "error",
                            Some(&identifier),
                            json!({"class": "invalid_message", "queue_id": identifier, "message": error}),
                        )?;
                    }
                }
            }
        }
        if !dead.is_empty() {
            // One delivery lock for the scan's dead, from the scan
            // snapshot: the reason is not rechecked under the lock,
            // because dead at the scan instant is the rule. A vanished
            // path was filed by the canceller, and `set_aside` must
            // never be called on it, because it writes the document
            // before it moves it and would recreate the item. No new
            // event: the cancelled file, with `cancel_reason` and
            // `cancel_detail`, is the report, and it lands in this scan.
            let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            for (path, document, reason, detail) in dead {
                if path.exists() {
                    set_aside(
                        &self.queue_root,
                        &self.directories,
                        &path,
                        document,
                        reason,
                        &detail,
                    )?;
                }
            }
        }
        // #2590: remember when each pending normal item was first seen, in
        // turn boundaries, so an aged one can win against urgent items.
        // The live list only, so a dead normal holds no age and a dead
        // slash command holds no fairness hold (#2834).
        // A child-done notice counts as normal here too (#2834).
        let present: std::collections::HashSet<String> = items
            .iter()
            .filter(|(path, document)| effective_priority(path, document) == Priority::Normal)
            .filter_map(|(path, _)| queue::message_id_from_path(path).ok())
            .chain(held_duplicates.iter().cloned())
            .collect();
        self.normal_seen_at
            .retain(|identifier, _| present.contains(identifier));
        for identifier in present {
            self.normal_seen_at
                .entry(identifier)
                .or_insert(self.boundary);
        }
        // Delivery orders last, over the live list: a held normal
        // keeps the age remembered above, and a dependency this scan
        // filed dead releases its dependent in this same scan. A
        // malformed head files invalid here and the gate asks again,
        // with the failed barriers read afresh each time, so the
        // filing keeps holding the queue it just joined.
        if !queue::json_paths(&self.directories.cancel)
            .unwrap_or_default()
            .is_empty()
        {
            // A cancel that couldn't take the lock left its tombstone
            // on a failed barrier; the gate honours it either way, and
            // this scan records the release on the filing itself, as
            // a pane drain does.
            let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            queue::settle_cancelled_failed_barriers(&self.directories)?;
            // The dead this scan set aside, and an orphan an older
            // revive left, can both leave a tombstone with no work
            // in the queue. Only a spent one goes.
            queue::sweep_spent_tombstones(&self.directories)?;
        }
        let inflight: Vec<(String, Map<String, Value>)> =
            queue::json_paths(&self.directories.inflight)?
                .into_iter()
                .filter_map(|path| {
                    Some((
                        queue::message_id_from_path(&path).ok()?,
                        queue::load_message(&path).ok()?,
                    ))
                })
                .collect();
        loop {
            let failed = queue::holding_failed_barriers(&self.directories);
            match ordered_pending(items, &inflight, &failed, &held_duplicates) {
                Ok(eligible) => return Ok(eligible),
                Err((standing, path, why)) => {
                    items = standing
                        .into_iter()
                        .filter(|(candidate, _)| candidate != &path)
                        .collect();
                    let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
                    if path.exists() {
                        let error = format!(
                            "invalid delivery_order: {why}; the prompt was never typed, \
                             and nothing behind it typed first"
                        );
                        let identifier = queue::quarantine_raw(
                            &path,
                            &self.directories.failed,
                            "invalid_message",
                            &error,
                        )?;
                        self.emit(
                            "error",
                            Some(&identifier),
                            json!({"class": "invalid_message", "queue_id": identifier, "message": error}),
                        )?;
                    }
                }
            }
        }
    }

    fn maybe_deliver(&mut self) -> Result<()> {
        self.consume_answers()?;
        if self
            .interrupt_hold_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.interrupt_hold_until = None;
        }
        if self.current.is_some()
            || (self.busy && self.config.adapter.serial_turns())
            || self.stopping.is_some()
            || self.held
            // A per-turn subprocess takes no steering, and an input
            // handed to its relay mid-turn can't be recalled (#1233
            // review): cancel, TTL, supersede and a bare interrupt's
            // 30 s hold all live in the durable queue, so the input
            // stays there until the turn ends.
            || (self.busy && !self.config.adapter.takes_mid_turn_input())
            // The same gate after the acknowledgement deadline filed
            // a still-starting exec's input failed: the relay holds
            // that turn until its result, whatever the queue says.
            || self.unsettled_turn.is_some()
            // An unanswered interrupt decides what may run next
            // (#3091): its follow-up is queued but must not reach
            // the harness before a refusal can cancel it.
            || !self.pending_controls.is_empty()
            || self.interrupt_hold_until.is_some()
            || self.pause_until.is_some_and(|until| Instant::now() < until)
            || self
                .harness
                .as_ref()
                .is_none_or(|harness| harness.input.is_none())
            || (self.config.adapter.needs_init_before_input()
                && self
                    .harness
                    .as_ref()
                    .is_some_and(|harness| !harness.initialized))
        {
            return Ok(());
        }
        self.pause_until = None;
        // Selection is pure and live-only ([`selection`]); delivery can
        // still lose a race with a tombstone or an expiry, so a delivery
        // that settles nothing for the harness rescans instead of
        // continuing down a stale snapshot. The loop needs no cap: a
        // false delivery always settles something, because the item
        // vanished, was set aside, or left the consume map, in which
        // case the next `pending()` files the raw-slash or invalid file
        // that `consume_item` refused, and a non-mandatory batch answers
        // false only when every member settled that way. A claim-time
        // delivery-order hold is the one false that settles nothing
        // itself: the barrier or dependency that arrived during
        // selection is exactly what the rescan then offers, files,
        // or holds the whole queue for, so the loop still moves. Busy cannot
        // change inside the loop, because harness lines are read by the
        // same thread between ticks.
        loop {
            let pending = self.pending()?;
            let state = SelectionState {
                boundary: self.boundary,
                urgent_only_boundaries: self.urgent_only_boundaries,
                turn_mid_urgent_starts: self.turn_mid_urgent_starts,
            };
            let selection = if self.busy {
                select_busy(pending, state, &self.normal_seen_at)
            } else {
                select_idle(pending, state, &self.normal_seen_at)
            };
            let Some(selection) = selection else {
                return Ok(());
            };
            let delivered = match selection {
                Selection::Single((path, document)) => self.deliver(&path, document)?,
                Selection::Combined { items, .. } if self.config.adapter.serial_turns() => {
                    let (path, document) = items
                        .into_iter()
                        .next()
                        .expect("selected group is nonempty");
                    self.deliver(&path, document)?
                }
                Selection::Combined {
                    items,
                    mandatory_head,
                } => self.deliver_batch(items, mandatory_head)?,
            };
            if delivered {
                return Ok(());
            }
        }
    }

    /// Hand one pending item to the harness. Returns false when it was set aside or vanished.
    fn deliver(&mut self, path: &Path, mut document: Map<String, Value>) -> Result<bool> {
        let mut path = path.to_path_buf();
        let lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
        if !path.exists() {
            return Ok(false);
        }
        let queue_id = queue::message_id_from_path(&path)?;
        if self.consume.contains_key(&queue_id) {
            self.consume_item(&path, &queue_id)?;
            return Ok(false);
        }
        // The copies again, under the lock: a filing or a second lane
        // may have arrived since selection. A clear set replaces the
        // snapshot with its canonical copy; anything else answers
        // false, and the rescan is what excludes, settles or files it,
        // so the loop still moves.
        match queue::judge_pending_claim(&self.directories, &path)? {
            queue::PendingClaim::Alone => {}
            queue::PendingClaim::Clear {
                path: canonical,
                document: merged,
            } => {
                path = canonical;
                document = merged;
            }
            _ => return Ok(false),
        }
        // The decisive delivery-order check (owner 358): selection
        // read a snapshot, and a barrier or a dependency can arrive
        // between that scan and this claim. The pane drain's own
        // gate judges it, so the two drainers can't read the field
        // differently at the moment that counts.
        if crate::agent::delivery_order_hold(&self.queue_root, &queue_id, &document).is_some() {
            return Ok(false);
        }
        let filename = path.file_name().expect("queued path has a file name");
        let inflight = self.directories.inflight.join(filename);
        transition(&path, &inflight)?;
        if let Some((reason, detail)) =
            set_aside_reason(&self.directories, &queue_id, &document, queue::now_millis())
        {
            set_aside(
                &self.queue_root,
                &self.directories,
                &inflight,
                document,
                reason,
                &detail,
            )?;
            return Ok(false);
        }
        let lane = if path.starts_with(&self.directories.inbox_v2) {
            "inbox.v2"
        } else {
            "inbox"
        };
        // A fresh ID per attempt: a returned or reused queue ID never matches an older input in
        // the transcript, which recovery reads as proof.
        let uuid = self
            .config
            .adapter
            .new_input_id()
            .map_err(|error| io_fail("make an input ID", error))?;
        let attempts = queue::delivery_attempts(&document, &path).unwrap_or(0);
        document.insert("possibly_submitted".to_owned(), json!(true));
        document.insert("delivery_state".to_owned(), json!("inflight"));
        document.insert("inflight_at".to_owned(), json!(unix_seconds()));
        document.insert("paste_tracking".to_owned(), json!(true));
        document.insert("inflight_from".to_owned(), json!(lane));
        document.insert("harness_input_id".to_owned(), json!(uuid));
        document.insert("delivery_attempts".to_owned(), json!(attempts + 1));
        document.remove("paste_started_at");
        atomic_json(&inflight, &Value::Object(document.clone()))?;
        document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
        atomic_json(&inflight, &Value::Object(document.clone()))?;
        // Hold the claim lock for as long as the item is inflight (#1480).
        let claim = queue::take_claim_lock(&self.directories, filename)?;
        drop(lock);
        let text = input_text(&document);
        let line = self.config.adapter.input_line(
            &uuid,
            &text,
            &self.config.session,
            super::adapter::declared_effort(&self.config.arguments),
        );
        let wrote = self
            .harness
            .as_ref()
            .and_then(|harness| harness.input.as_ref())
            .map(|input| input.send(line.into_bytes()));
        if let Some(Err(error)) = wrote {
            // The harness is going away; recovery settles the item from its transcript.
            self.emit(
                "error",
                Some(&queue_id),
                json!({"class": "harness_write", "queue_id": queue_id, "message": error.to_string()}),
            )?;
        }
        self.current = Some(Written {
            queue_id,
            uuid,
            inflight,
            lane: path.clone(),
            document,
            written_at: Instant::now(),
            queued_at: None,
            _claims: claim.into_iter().collect(),
            batch: Vec::new(),
        });
        Ok(true)
    }

    /// Hand one combined group to the harness as one input (#1479, and a
    /// busy urgent head with its backlog in #2834). Every member moves
    /// behind the inflight barrier under its own claim lock and shares the
    /// group's harness input ID; Started settles them all, Cancelled
    /// returns them all, and a crash recovers each by the usual per-item
    /// rules, never retyping the combined text.
    ///
    /// The dead check follows the move to `inflight/`, so a tombstone
    /// written while the item was pending is always seen. A mandatory
    /// head that is missing, consumed, or dead answers false before any
    /// other member is touched, so the caller rescans and the backlog
    /// needs a live head of its own. (Approvals are answered on this
    /// thread, so a consumed head is defence for a reused id; a tombstone
    /// written without a lock and an expiry are the real race.) A backlog
    /// member that dies in the race is skipped with no backfill from the
    /// tail, because the group is fixed; if every backlog member dies,
    /// the head goes alone with the `batch_id` already stamped, as an idle
    /// race does. An idle group is not mandatory: a dead first member does
    /// not stop a batchable prefix that is still valid.
    fn deliver_batch(
        &mut self,
        mut group: Vec<(PathBuf, Map<String, Value>)>,
        mandatory_head: bool,
    ) -> Result<bool> {
        let lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
        // Every member's copies, before any of them moves and before
        // the gate reads their documents: a clear set replaces its
        // snapshot, and a held, settled or retired member sends the
        // caller back to a scan that no longer offers it.
        for (path, document) in &mut group {
            if !path.exists()
                || queue::message_id_from_path(path)
                    .is_ok_and(|identifier| self.consume.contains_key(&identifier))
            {
                continue;
            }
            match queue::judge_pending_claim(&self.directories, path)? {
                queue::PendingClaim::Alone => {}
                queue::PendingClaim::Clear {
                    path: canonical,
                    document: merged,
                } => {
                    *path = canonical;
                    *document = merged;
                }
                _ => return Ok(false),
            }
        }
        // As in `deliver`, before any member moves: a barrier that
        // arrived during selection holds the whole group, and the
        // rescan offers the barrier instead.
        if group.iter().any(|(path, document)| {
            path.exists()
                && queue::message_id_from_path(path).is_ok_and(|identifier| {
                    crate::agent::delivery_order_hold(&self.queue_root, &identifier, document)
                        .is_some()
                })
        }) {
            return Ok(false);
        }
        let uuid = self
            .config
            .adapter
            .new_input_id()
            .map_err(|error| io_fail("make an input ID", error))?;
        let mut members: Vec<BatchMember> = Vec::new();
        let mut claims: Vec<agent_queue::fsio::HeldLock> = Vec::new();
        for (index, (path, mut document)) in group.into_iter().enumerate() {
            let mandatory = mandatory_head && index == 0;
            if !path.exists() {
                if mandatory {
                    return Ok(false);
                }
                continue;
            }
            let queue_id = queue::message_id_from_path(&path)?;
            if self.consume.contains_key(&queue_id) {
                self.consume_item(&path, &queue_id)?;
                if mandatory {
                    return Ok(false);
                }
                continue;
            }
            let filename = path
                .file_name()
                .expect("queued path has a file name")
                .to_owned();
            let inflight = self.directories.inflight.join(&filename);
            transition(&path, &inflight)?;
            if let Some((reason, detail)) =
                set_aside_reason(&self.directories, &queue_id, &document, queue::now_millis())
            {
                set_aside(
                    &self.queue_root,
                    &self.directories,
                    &inflight,
                    document,
                    reason,
                    &detail,
                )?;
                if mandatory {
                    return Ok(false);
                }
                continue;
            }
            let lane = if path.starts_with(&self.directories.inbox_v2) {
                "inbox.v2"
            } else {
                "inbox"
            };
            let attempts = queue::delivery_attempts(&document, &path).unwrap_or(0);
            document.insert("possibly_submitted".to_owned(), json!(true));
            document.insert("delivery_state".to_owned(), json!("inflight"));
            document.insert("inflight_at".to_owned(), json!(unix_seconds()));
            document.insert("paste_tracking".to_owned(), json!(true));
            document.insert("inflight_from".to_owned(), json!(lane));
            document.insert("harness_input_id".to_owned(), json!(uuid));
            document.insert("delivery_attempts".to_owned(), json!(attempts + 1));
            document.insert("batch_id".to_owned(), json!(uuid));
            document.remove("paste_started_at");
            atomic_json(&inflight, &Value::Object(document.clone()))?;
            document.insert("paste_started_at".to_owned(), json!(unix_seconds()));
            atomic_json(&inflight, &Value::Object(document.clone()))?;
            if let Some(claim) = queue::take_claim_lock(&self.directories, &filename)? {
                claims.push(claim);
            }
            members.push(BatchMember {
                queue_id,
                inflight,
                lane: path.clone(),
                document,
            });
        }
        if members.is_empty() {
            return Ok(false);
        }
        if members.len() == 1 {
            // Everything else was set aside or consumed: write this one alone.
            let member = members.into_iter().next().expect("one member");
            let text = input_text(&member.document);
            drop(lock);
            let line = self.config.adapter.input_line(
                &uuid,
                &text,
                &self.config.session,
                super::adapter::declared_effort(&self.config.arguments),
            );
            let _ = self
                .harness
                .as_ref()
                .and_then(|harness| harness.input.as_ref())
                .map(|input| input.send(line.into_bytes()));
            self.current = Some(Written {
                queue_id: member.queue_id,
                uuid,
                inflight: member.inflight,
                lane: member.lane,
                document: member.document,
                written_at: Instant::now(),
                queued_at: None,
                _claims: claims,
                batch: Vec::new(),
            });
            return Ok(true);
        }
        let combined = batch_text(
            &members
                .iter()
                .map(|member| (member.lane.clone(), member.document.clone()))
                .collect::<Vec<_>>(),
        );
        drop(lock);
        let line = self.config.adapter.input_line(
            &uuid,
            &combined,
            &self.config.session,
            super::adapter::declared_effort(&self.config.arguments),
        );
        let wrote = self
            .harness
            .as_ref()
            .and_then(|harness| harness.input.as_ref())
            .map(|input| input.send(line.into_bytes()));
        if let Some(Err(error)) = wrote {
            let queue_id = members[0].queue_id.clone();
            self.emit(
                "error",
                Some(&queue_id),
                json!({"class": "harness_write", "queue_id": queue_id, "message": error.to_string()}),
            )?;
        }
        let mut members = members.into_iter();
        let first = members.next().expect("batch has a first member");
        let rest: Vec<BatchMember> = members.collect();
        self.current = Some(Written {
            queue_id: first.queue_id,
            uuid,
            inflight: first.inflight,
            lane: first.lane,
            document: first.document,
            written_at: Instant::now(),
            queued_at: None,
            _claims: claims,
            batch: rest,
        });
        Ok(true)
    }

    fn input_signal(&mut self, uuid: &str, state: InputState) -> Result<()> {
        if uuid.is_empty() {
            // An unnamed input names no turn and no queue item (#3091).
            return Ok(());
        }
        let is_current = self
            .current
            .as_ref()
            .is_some_and(|current| current.uuid == uuid);
        match state {
            InputState::Queued if is_current => {
                let current = self.current.as_mut().expect("current input");
                current.queued_at = Some(Instant::now());
                current
                    .document
                    .insert("harness_queued_at".to_owned(), json!(unix_seconds()));
                atomic_json(&current.inflight, &Value::Object(current.document.clone()))?;
                let document = &current.document;
                // #2834: queued events do not change; priority and deliver
                // below are the stored fields, not the effective ordering.
                let data = json!({
                    "queue_id": current.queue_id,
                    "harness_input_id": uuid,
                    "from": document.get("from").and_then(Value::as_str).unwrap_or("agentctl"),
                    "priority": priority_name(priority_of(document)),
                    "deliver": if delivers_now(document) { "now" } else { "turn-boundary" },
                    "excerpt": events::excerpt(
                        document.get("text").and_then(Value::as_str).unwrap_or_default(),
                        events::EXCERPT_BYTES,
                    ),
                    "origin": document.get("origin").cloned().unwrap_or(Value::Null),
                });
                let queue_id = current.queue_id.clone();
                self.emit("input.queued", Some(&queue_id), data)?;
            }
            InputState::Started | InputState::Admitted if is_current => {
                // A command admission (compaction) settles its item
                // exactly as a start does, but begins and names no
                // turn and counts toward no turn's fairness (#3091).
                let admitted = state == InputState::Admitted;
                let mut current = self.current.take().expect("current input");
                let mid_turn = self.busy;
                // Fairness counts effective priority (#2834): a child-done
                // notice is the turn's normal input, never a mid-turn
                // urgent start, and its start can discharge the debt.
                let primary = effective_priority(&current.lane, &current.document);
                if !admitted
                    && (primary == Priority::Normal
                        || current.batch.iter().any(|member| {
                            effective_priority(&member.lane, &member.document) == Priority::Normal
                        }))
                {
                    self.turn_had_normal = true;
                }
                if !admitted && mid_turn && primary == Priority::Urgent {
                    self.turn_mid_urgent_starts = self.turn_mid_urgent_starts.saturating_add(1);
                }
                // An aged normal that starts discharges the fairness debt:
                // urgents and normals alternate instead of every queued
                // normal counting as aged for the rest of the turn.
                if !admitted
                    && primary == Priority::Normal
                    && (self.urgent_only_boundaries >= 1 || self.turn_mid_urgent_starts >= 3)
                {
                    self.urgent_only_boundaries = 0;
                    self.turn_mid_urgent_starts = 0;
                }
                strip_stamps(&mut current.document);
                current
                    .document
                    .insert("delivery_state".to_owned(), json!("processed"));
                current
                    .document
                    .insert("started_at".to_owned(), json!(unix_seconds()));
                current
                    .document
                    .insert("confirmed_at".to_owned(), json!(unix_seconds()));
                current
                    .document
                    .insert("mid_turn".to_owned(), json!(mid_turn));
                {
                    let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
                    atomic_json(&current.inflight, &Value::Object(current.document.clone()))?;
                    let filename_ref = current
                        .inflight
                        .file_name()
                        .expect("inflight path has a file name")
                        .to_owned();
                    queue::transition_into_processed(&self.directories, &current.inflight)?;
                    queue::remove_claim_lock(&self.directories, &filename_ref);
                    // Settle every other member of a combined input (#1479).
                    for member in &mut current.batch {
                        strip_stamps(&mut member.document);
                        member
                            .document
                            .insert("delivery_state".to_owned(), json!("processed"));
                        member
                            .document
                            .insert("started_at".to_owned(), json!(unix_seconds()));
                        member
                            .document
                            .insert("confirmed_at".to_owned(), json!(unix_seconds()));
                        member
                            .document
                            .insert("mid_turn".to_owned(), json!(mid_turn));
                        atomic_json(&member.inflight, &Value::Object(member.document.clone()))?;
                        let name = member
                            .inflight
                            .file_name()
                            .expect("inflight path has a file name")
                            .to_owned();
                        queue::transition_into_processed(&self.directories, &member.inflight)?;
                        queue::remove_claim_lock(&self.directories, &name);
                    }
                }
                if !admitted && !self.busy {
                    self.begin_turn("input", Some(current.queue_id.clone()))?;
                }
                // The first input that started the open turn names it
                // (#3091); a mid-turn start joins that turn and must
                // not rename it, and a command admission names none.
                if !admitted && self.running_turn.is_none() {
                    self.running_turn = Some(uuid.to_owned());
                }
                self.emit(
                    "input.started",
                    Some(&current.queue_id),
                    json!({"queue_id": current.queue_id, "harness_input_id": uuid, "mid_turn": mid_turn,
                           "command": admitted}),
                )?;
                for member in &current.batch {
                    self.emit(
                        "input.started",
                        Some(&member.queue_id),
                        json!({"queue_id": member.queue_id, "harness_input_id": uuid, "mid_turn": mid_turn, "batched": true}),
                    )?;
                }
                if !admitted {
                    self.started_inputs
                        .insert(uuid.to_owned(), current.queue_id.clone());
                }
                self.rescan = true;
            }
            InputState::Cancelled if is_current => {
                let mut current = self.current.take().expect("current input");
                strip_stamps(&mut current.document);
                current.document.remove("possibly_submitted");
                current.document.remove("inflight_at");
                current.document.remove("harness_queued_at");
                current
                    .document
                    .insert("delivery_state".to_owned(), json!("pending"));
                {
                    let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
                    atomic_json(&current.inflight, &Value::Object(current.document.clone()))?;
                    let filename_ref = current
                        .inflight
                        .file_name()
                        .expect("inflight path has a file name")
                        .to_owned();
                    transition(&current.inflight, &current.lane)?;
                    queue::remove_claim_lock(&self.directories, &filename_ref);
                    // Return every other member of a combined input (#1479).
                    for member in &mut current.batch {
                        strip_stamps(&mut member.document);
                        member.document.remove("possibly_submitted");
                        member.document.remove("inflight_at");
                        member.document.remove("harness_queued_at");
                        member
                            .document
                            .insert("delivery_state".to_owned(), json!("pending"));
                        atomic_json(&member.inflight, &Value::Object(member.document.clone()))?;
                        let name = member
                            .inflight
                            .file_name()
                            .expect("inflight path has a file name")
                            .to_owned();
                        transition(&member.inflight, &member.lane)?;
                        queue::remove_claim_lock(&self.directories, &name);
                    }
                }
                self.emit(
                    "input.cancelled",
                    Some(&current.queue_id),
                    json!({"queue_id": current.queue_id, "harness_input_id": uuid, "before_start": true}),
                )?;
                // Let the cancelling interrupt finish before the item is offered again.
                self.pause_until = Some(Instant::now() + Duration::from_secs(2));
            }
            InputState::Completed | InputState::Cancelled => {
                let queue_id = self.started_inputs.remove(uuid);
                let kind = if state == InputState::Completed {
                    "input.completed"
                } else {
                    "input.cancelled"
                };
                self.emit(
                    kind,
                    queue_id.as_deref(),
                    json!({"queue_id": queue_id, "harness_input_id": uuid, "before_start": false}),
                )?;
            }
            InputState::Queued | InputState::Started | InputState::Admitted => {
                // An input this generation did not write, such as one recovered from the
                // transcript: log it without a queue item.
                if state == InputState::Started && !self.busy {
                    self.begin_turn("input", None)?;
                }
                if state == InputState::Started && self.running_turn.is_none() {
                    self.running_turn = Some(uuid.to_owned());
                }
                if state == InputState::Started {
                    self.emit(
                        "input.started",
                        None,
                        json!({"queue_id": null, "harness_input_id": uuid, "mid_turn": self.busy}),
                    )?;
                }
            }
        }
        Ok(())
    }

    fn begin_turn(&mut self, cause: &str, causation: Option<String>) -> Result<()> {
        self.busy = true;
        self.turn_started = Some(Instant::now());
        self.turn_causation = causation;
        self.writer.begin_turn();
        let causation = self.turn_causation.clone();
        self.emit(
            "turn.started",
            causation.as_deref(),
            json!({"cause": cause}),
        )?;
        self.set_status("busy")
    }

    /// Whether a completion naming `turn_id` ends nothing here
    /// (#3091): another turn's while one runs, or any completion
    /// while idle — a duplicate or an unnamed one used to emit
    /// `turn.completed`, bump the fairness boundary and raise a
    /// fresh failure for a turn that never ran. Two idle shapes are
    /// real. One names the written input itself: its turn failed
    /// before it started, and the caller files that input at once.
    /// The other names the unsettled turn the acknowledgement
    /// deadline already filed (#1233 review): its exec finally
    /// settled, and that result is what reopens delivery.
    fn completion_is_stale(&self, turn_id: &Option<String>, subtype: &str) -> bool {
        if matches!((&self.running_turn, turn_id),
            (Some(running), Some(ended)) if running != ended)
        {
            return true;
        }
        if turn_id.is_some() && turn_id == &self.unsettled_turn {
            return false;
        }
        !self.busy
            && !(subtype != "success"
                && turn_id.as_deref().is_some_and(|turn| {
                    self.current
                        .as_ref()
                        .is_some_and(|current| current.uuid == turn)
                }))
    }

    fn harness_line(&mut self, line: &str, hooks: &dyn Hooks) -> Result<()> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Ok(());
        };
        let mut signals = self.config.adapter.parse(&value);
        // A cancelled stale completion carries its `Input::Cancelled`
        // first (#3091 review), and that alone removed a started
        // input or returned `current` to pending with a pause. The
        // pair is one wire line, so it is judged as one.
        let stale_turn = signals.iter().find_map(|signal| match signal {
            Signal::Result {
                turn_id, subtype, ..
            } if self.completion_is_stale(turn_id, subtype) => turn_id.clone(),
            _ => None,
        });
        if let Some(turn) = &stale_turn {
            signals.retain(|signal| {
                !matches!(signal, Signal::Input { uuid, state: InputState::Cancelled }
                    if uuid == turn)
            });
        }
        for signal in signals {
            // The unsettled exec's result settles it in every shape
            // (#1233 review): failed before it started, started late
            // and finished as the running turn, or stray beside one.
            // Cleared before the match below, so no branch can leave
            // delivery blocked on a process that has ended.
            let settled_unsettled = matches!(&signal,
                Signal::Result { turn_id: Some(turn), .. }
                    if self.unsettled_turn.as_deref() == Some(turn.as_str()));
            if settled_unsettled {
                self.unsettled_turn = None;
                self.rescan = true;
            }
            let causation = self.turn_causation.clone();
            let causation = causation.as_deref();
            match signal {
                Signal::ProtocolFailure(message) => {
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "harness_protocol", "message": message}),
                    )?;
                    return Err(fail(message));
                }
                Signal::Input { uuid, state } => self.input_signal(&uuid, state)?,
                Signal::Init {
                    version,
                    model,
                    permission_mode,
                    session,
                    tools,
                } => {
                    self.config
                        .adapter
                        .record_init_session(&session)
                        .map_err(|error| io_fail("bind harness conversation", error))?;
                    // A harness that mints its own session names it here
                    // (#1233). The wrapper adopts a pending lane's real
                    // thread in memory before anything else reads the
                    // turn, sidecar first and record second, so a record
                    // that can't be written now still leaves every
                    // relaunch resuming the thread instead of the
                    // placeholder; the write retries on each init. An
                    // established lane naming another thread is a
                    // mismatch, and its turn doesn't run: the relay
                    // ends such an exec itself, and this is the backstop
                    // for a relay that didn't.
                    let mut mismatch = None;
                    if self.config.adapter.adopts_discovered_session()
                        && !session.is_empty()
                        && self.config.adapter.valid_session_id(&session)
                    {
                        if session != self.config.session {
                            if self.config.adapter.session_is_pending() {
                                let placeholder = self.config.session.clone();
                                self.config.session = session.clone();
                                self.config.adapter.note_discovered_session();
                                self.writer.set_session(Some(session.clone()));
                                self.unpersisted_session = true;
                                let sidecar = json!({
                                    "schema": "agentctl-headless-discovered-session/v1",
                                    "pending_session": placeholder,
                                    "session": session,
                                });
                                if let Err(error) = atomic_json(
                                    &self.config.agent_directory.join(DISCOVERED_SESSION_FILE),
                                    &sidecar,
                                ) {
                                    self.emit(
                                        "error",
                                        None,
                                        json!({"class": "record_session_identity",
                                               "session": session,
                                               "message": format!("the discovered session could not be kept beside the record: {error}")}),
                                    )?;
                                }
                            } else {
                                mismatch = Some(format!(
                                    "the harness started session {session}, not this lane's session {}; the turn was ended rather than run on a conversation the record doesn't name",
                                    self.config.session
                                ));
                            }
                        }
                        if mismatch.is_none() {
                            mismatch = self.retry_discovered_session(hooks)?;
                        }
                    }
                    if let Some(message) = mismatch {
                        self.emit(
                            "error",
                            None,
                            json!({"class": "record_session_identity",
                                   "session": session, "message": message}),
                        )?;
                        if let Some(harness) = self.harness.as_mut() {
                            drop(harness.input.take());
                            terminate_group(&mut harness.child);
                        }
                        continue;
                    }
                    let first = self
                        .harness
                        .as_mut()
                        .is_some_and(|harness| !std::mem::replace(&mut harness.initialized, true));
                    if first {
                        // Settings only an open session takes go before any
                        // queued input (#2247: Muse's standing effort, and its
                        // approval mode after a resume).
                        for opened in self.config.adapter.session_opened_lines(
                            &self.config.session,
                            super::adapter::declared_effort(&self.config.arguments),
                            &self.config.arguments,
                            self.config.approvals,
                        ) {
                            self.write_harness(opened);
                        }
                        self.emit(
                            "lifecycle.harness",
                            None,
                            json!({"harness": self.config.adapter.name(), "version": version, "model": model,
                                   "permission_mode": permission_mode, "session": session, "tools": tools}),
                        )?;
                        // By init the launcher exec is done: re-pin post-exec (#1221).
                        if let Some(pid) = self.harness.as_ref().map(|h| h.child.id()) {
                            self.pin_pid = Some(pid);
                            self.pin_identity = self.record_harness(pid);
                            self.pin_last_attempt = Instant::now();
                            match hooks.harness_initialized(pid) {
                                Ok(()) => {
                                    self.pin_succeeded();
                                    self.pin_pending = agent_queue::identity::observe(u64::from(
                                        pid,
                                    ))
                                    .is_ok_and(|live| {
                                        agent_queue::identity::executable_is_interpreter(
                                            &live.executable_path,
                                        )
                                    });
                                }
                                Err(message) => self.pin_failed(&message)?,
                            }
                        }
                    }
                    if first && self.config.adapter.serial_turns() {
                        self.set_status("idle")?;
                    }
                    if !self.busy && self.config.adapter.init_begins_turn() {
                        self.begin_turn("self", None)?;
                    }
                }
                Signal::Text(text) => {
                    self.emit("assistant.text", causation, json!({"text": text}))?;
                }
                Signal::ToolStarted {
                    id,
                    tool,
                    summary,
                    reply,
                } => {
                    self.tools.insert(
                        id.clone(),
                        (tool.clone(), summary.clone(), Instant::now(), reply),
                    );
                    self.emit(
                        "tool.started",
                        causation,
                        json!({"tool": tool, "summary": summary, "tool_use_id": id}),
                    )?;
                }
                Signal::ToolCompleted {
                    id,
                    ok,
                    bytes,
                    mut preview,
                    lines,
                    denial,
                } => {
                    let (tool, summary, began, reply) = self.tools.remove(&id).map_or(
                        (String::new(), String::new(), None, None),
                        |(tool, summary, began, reply)| (tool, summary, Some(began), reply),
                    );
                    let duration_ms = began.map(|began| began.elapsed().as_millis() as u64);
                    // A file's contents are not output worth previewing, and may be anything.
                    if tool == "Read" {
                        preview.clear();
                    }
                    preview.truncate(self.config.tool_preview_lines);
                    let mut data = json!({"tool": tool, "tool_use_id": id, "ok": ok,
                                          "output_bytes": bytes, "output_lines": lines,
                                          "duration_ms": duration_ms});
                    if !preview.is_empty() {
                        data["preview"] = json!(preview);
                    }
                    if let Some(denial) = denial {
                        // The whole refusal, not a preview line: it is why the call never ran.
                        let denied = json!({"source": denial.source, "reason": denial.reason});
                        data["summary"] = json!(summary);
                        data["denied"] = denied.clone();
                        if self.denials.len() < 256 {
                            self.denials.insert(id.clone(), denied);
                        }
                    }
                    self.emit("tool.completed", causation, data)?;
                    if let Some(call) = reply.filter(|_| ok) {
                        let text = call.text.clone().or_else(|| {
                            call.file
                                .as_deref()
                                .and_then(|file| reply::read_file(file, &self.config.cwd))
                                .map(|text| {
                                    text.lines()
                                        .map(|line| self.config.adapter.mask_secrets(line))
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                })
                        });
                        self.emit(
                            "reply.sent",
                            causation,
                            json!({"channel": call.channel, "to": call.to, "text": text,
                                   "file": call.file, "tool_use_id": id}),
                        )?;
                    }
                }
                Signal::Result {
                    turn_id, subtype, ..
                } if self.completion_is_stale(&turn_id, &subtype)
                    // The unsettled turn was cleared above, so the
                    // guard re-judging it here would call its own
                    // result stale; beside a running turn it still is.
                    && (self.busy || !settled_unsettled) =>
                {
                    // Another turn's completion, and any completion
                    // while idle, ends nothing here (#3091 review).
                    // Clearing on one made a turn that was still
                    // running look idle, and a duplicate while idle
                    // emitted a fresh `turn.completed` and bumped the
                    // fairness boundary. The event keeps the
                    // evidence; approvals, tools, the running turn
                    // and the written input stay as they were.
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "stale_turn_completion",
                               "turn_id": turn_id,
                               "running_turn": self.running_turn,
                               "subtype": subtype,
                               "message": "the harness completed a turn the wrapper is not tracking; the running turn stands"}),
                    )?;
                }
                Signal::Result {
                    turn_id,
                    subtype,
                    duration_ms,
                    usage,
                    failure,
                    ..
                } if !self.busy => {
                    // The written input's own turn failed before it
                    // started (#3091 review): an exec process that
                    // could not spawn is the live shape. Its typed
                    // reason used to land at once while `current` sat
                    // in flight until the acknowledgement deadline
                    // filed it as possibly submitted, minutes later
                    // and with the wrong words. File it now, and log
                    // the failed turn doctor and the watcher read,
                    // without a fairness boundary no turn earned. An
                    // unsettled turn was filed by the deadline
                    // already, so its result files nothing again —
                    // and never a `current` that isn't this turn.
                    let reason = failure
                        .as_ref()
                        .map(|failure| failure.message.clone())
                        .filter(|message| !message.is_empty())
                        .unwrap_or_else(|| format!("the turn ended {subtype} before it started"));
                    let queue_id = if settled_unsettled {
                        None
                    } else {
                        self.fail_current(&reason)?
                    };
                    let mut completed = json!({"outcome": "error", "subtype": subtype,
                        "usage": usage, "duration_ms": duration_ms, "turn_id": turn_id,
                        "before_start": true});
                    if let Some(failure) = &failure {
                        completed["error"] = failure.to_json();
                    }
                    self.emit("turn.completed", queue_id.as_deref(), completed)?;
                    self.idle_since = Instant::now();
                    self.rescan = true;
                }
                Signal::Result {
                    turn_id,
                    subtype,
                    duration_ms,
                    usage,
                    cost_usd,
                    denials,
                    failure,
                } => {
                    for (tool, summary, id) in denials {
                        let mut data = json!({"tool": tool, "summary": summary});
                        if !id.is_empty() {
                            data["tool_use_id"] = json!(id);
                        }
                        if let Some(denied) = self.denials.get(&id) {
                            data["source"] = denied["source"].clone();
                            data["reason"] = denied["reason"].clone();
                        }
                        self.emit("permission.denied", causation, data)?;
                    }
                    self.denials.clear();
                    let outcome = match subtype.as_str() {
                        "success" => "completed",
                        "error_during_execution" if self.interrupt_requested => "interrupted",
                        _ => "error",
                    };
                    let wall = self
                        .turn_started
                        .map(|began| began.elapsed().as_millis() as u64);
                    // The harness asks nothing more of a finished turn.
                    while !self.approvals.is_empty() {
                        self.settle_approval(0, "cancelled", "turn-end", None)?;
                    }
                    let mut completed = json!({"outcome": outcome, "subtype": subtype,
                        "usage": usage, "cost_usd": cost_usd,
                        "duration_ms": duration_ms.or(wall),
                        "turn_id": turn_id.clone().or_else(|| self.running_turn.clone())});
                    if let Some(failure) = &failure {
                        // #3091: why, typed, beside the outcome — a
                        // standing lane failing every turn must say
                        // whether it is quota, context or the provider.
                        completed["error"] = failure.to_json();
                    }
                    self.emit("turn.completed", causation, completed)?;
                    // #2590: count this boundary for the fairness rule.
                    self.boundary += 1;
                    if self.turn_had_normal {
                        self.urgent_only_boundaries = 0;
                    } else if !self.normal_seen_at.is_empty() {
                        self.urgent_only_boundaries = self.urgent_only_boundaries.saturating_add(1);
                    } else {
                        self.urgent_only_boundaries = 0;
                    }
                    self.turn_had_normal = false;
                    self.turn_mid_urgent_starts = 0;
                    self.busy = false;
                    self.interrupt_requested = false;
                    self.running_turn = None;
                    self.turn_causation = None;
                    self.turn_started = None;
                    self.idle_since = Instant::now();
                    self.tools.clear();
                    self.set_status("idle")?;
                    self.rescan = true;
                    if self.pending_relaunch.is_some() && !self.relaunching {
                        self.begin_relaunch();
                    }
                }
                Signal::CompactStarted => {
                    self.emit("compact.started", causation, json!({}))?;
                }
                Signal::CompactCompleted {
                    trigger,
                    pre_tokens,
                    post_tokens,
                } => {
                    self.emit(
                        "compact.completed",
                        causation,
                        json!({"trigger": trigger, "pre_tokens": pre_tokens, "post_tokens": post_tokens}),
                    )?;
                }
                Signal::PermissionRequest(request) => self.permission_request(*request)?,
                Signal::PermissionCancelled { request_id } => {
                    if let Some(index) = self
                        .approvals
                        .iter()
                        .position(|pending| pending.request_id == request_id)
                    {
                        self.settle_approval(index, "cancelled", "harness", None)?;
                    }
                }
                Signal::PermissionResolved {
                    request_id,
                    decision,
                } => {
                    if let Some(index) = self
                        .approvals
                        .iter()
                        .position(|pending| pending.request_id == request_id)
                    {
                        let settled = match decision.as_str() {
                            "approved" | "approvedForSession" | "approvedPolicyAmendment" => {
                                "approved"
                            }
                            _ => "denied",
                        };
                        self.settle_approval(index, settled, "harness-resolved", None)?;
                    }
                }
                Signal::PermissionUpdated {
                    request_id,
                    requirement,
                    choices,
                } => {
                    if let Some(pending) = self
                        .approvals
                        .iter_mut()
                        .find(|pending| pending.request_id == request_id)
                    {
                        if requirement.is_some() {
                            pending.requirement = requirement;
                        }
                        if !choices.is_empty() {
                            pending.choices = choices;
                        }
                        // A new stage or new choices may make a prompt
                        // answerable that wasn't (#3473), and its failure,
                        // if it still fails, is a new shape worth logging.
                        if pending.answer_failed {
                            pending.answer_failed = false;
                            if pending.retry_on_update {
                                pending.deadline = Instant::now();
                            }
                        }
                    }
                }
                Signal::UnknownControlRequest {
                    request_id,
                    subtype,
                } => {
                    let error = format!("the headless wrapper does not serve {subtype:?} requests");
                    self.write_harness(self.config.adapter.control_error_line(&request_id, &error));
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "unsupported_control_request", "message": error}),
                    )?;
                }
                Signal::ControlResponse {
                    request_id,
                    body,
                    error,
                } => {
                    if let Some(pending) = self.pending_controls.remove(&request_id) {
                        match error {
                            // #3091: a host refusal is a refusal. The
                            // queue gets no hold, the follow-up it held
                            // back is cancelled untyped, the turn is
                            // not marked interrupted, and the caller
                            // hears the harness's own error.
                            Some(error) => {
                                self.interrupt_requested =
                                    self.busy && !self.pending_controls.is_empty();
                                // The refused follow-up cleared an
                                // earlier bare interrupt's hold when
                                // it was queued; nothing ran, so the
                                // hold stands again (#3091 review).
                                if self.interrupt_hold_until.is_none() {
                                    self.interrupt_hold_until =
                                        pending.prior_hold.filter(|until| *until > Instant::now());
                                }
                                let message = error["message"]
                                    .as_str()
                                    .or_else(|| error["error"].as_str())
                                    .unwrap_or("the harness refused the interrupt")
                                    .to_owned();
                                let cancelled = pending
                                    .follow
                                    .as_ref()
                                    .and_then(|follow| follow["queue_id"].as_str())
                                    .map(|queue_id| {
                                        queue::cancel(
                                            &self.queue_root,
                                            queue_id,
                                            "the harness refused the interrupt",
                                        )
                                        .map(|outcome| (queue_id.to_owned(), outcome))
                                        .map_err(|error| error.to_string())
                                    });
                                self.rescan = true;
                                self.emit(
                                    "error",
                                    causation,
                                    json!({"class": "interrupt_refused",
                                           "request_id": request_id,
                                           "turn_id": pending.turn,
                                           "message": message,
                                           // Only an item actually set
                                           // aside was cancelled; a
                                           // tombstone, an inflight item
                                           // or one already typed keeps
                                           // its own outcome (#3091).
                                           "follow_cancelled": cancelled.as_ref()
                                               .and_then(|done| done.as_ref().ok())
                                               .filter(|(_, outcome)| matches!(outcome,
                                                   queue::CancelOutcome::SetAside
                                                   | queue::CancelOutcome::AlreadyCancelled))
                                               .map(|(queue_id, _)| queue_id),
                                           "follow_cancel_outcome": cancelled.as_ref()
                                               .and_then(|done| done.as_ref().ok())
                                               .map(|(_, outcome)| json!(outcome)),
                                           "follow_cancel_error": cancelled.as_ref()
                                               .and_then(|done| done.as_ref().err()),
                                           "harness_error": error}),
                                )?;
                                let _ = pending.reply.try_send(json!({
                                    "ok": false, "class": "interrupt_refused",
                                    "request_id": request_id, "turn_id": pending.turn,
                                    "error": message, "harness_error": error,
                                }));
                            }
                            None => {
                                self.interrupt_decided(&pending);
                                let _ = pending.reply.try_send(json!({
                                    "ok": true, "request_id": request_id,
                                    "turn_id": pending.turn, "response": body,
                                    "follow": pending.follow.clone().unwrap_or(Value::Null),
                                }));
                            }
                        }
                    } else if let Some(sent) = self.pending_approval_controls.remove(&request_id) {
                        match error {
                            Some(error) => {
                                let message = error["message"]
                                    .as_str()
                                    .or_else(|| error["error"].as_str())
                                    .unwrap_or("the harness refused the approval decision")
                                    .to_owned();
                                self.emit(
                                    "error",
                                    sent["causation"].as_str(),
                                    json!({"class": "approval_decide_refused",
                                           "request_id": request_id,
                                           "id": sent["id"], "tool": sent["tool"],
                                           "summary": sent["summary"],
                                           "tool_use_id": sent["tool_use_id"],
                                           "decision": sent["decision"],
                                           "message": message,
                                           "harness_error": error}),
                                )?;
                            }
                            None => {
                                self.emit(
                                    "approval.confirmed",
                                    sent["causation"].as_str(),
                                    json!({"request_id": request_id,
                                           "id": sent["id"],
                                           "tool_use_id": sent["tool_use_id"],
                                           "decision": sent["decision"]}),
                                )?;
                            }
                        }
                    }
                }
                Signal::SessionOpenFailed { message } => {
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "session_open", "message": message}),
                    )?;
                    // End this harness; the relaunch handshake corrects
                    // course (resume a retained session, start a missing one).
                    if let Some(harness) = self.harness.as_mut() {
                        drop(harness.input.take());
                        terminate_group(&mut harness.child);
                    }
                }
                Signal::SessionConfigFailed { setting, message } => {
                    // Warn, never restart: the session runs on without it.
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "session_config", "setting": setting, "message": message}),
                    )?;
                }
                Signal::VersionMismatch { expected, actual } => {
                    // Warn, never refuse: the adapter's translation is
                    // pinned to one harness build and the wire may have moved.
                    self.emit(
                        "error",
                        causation,
                        json!({"class": "harness_version", "expected": expected, "actual": actual,
                               "message": "the harness build differs from the one this adapter was tested against; carrying on"}),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Start a turn-boundary relaunch (#1396): end the current harness so
    /// its exit restarts it at once on the same session with the pending
    /// declared arguments. Only called while no turn runs.
    fn begin_relaunch(&mut self) {
        if self.harness.is_none() {
            if let Some(arguments) = self.pending_relaunch.take() {
                self.config.arguments = arguments;
                let _ = self.emit(
                    "lifecycle.relaunched",
                    None,
                    json!({"session": self.config.session}),
                );
            }
            return;
        }
        self.relaunching = true;
        if let Some(harness) = self.harness.as_mut() {
            drop(harness.input.take());
            terminate_group(&mut harness.child);
        }
    }

    /// Whether a recovery request's expected turn and progress still
    /// stand (#3473). A request that names neither is an ordinary one and
    /// isn't judged here.
    fn expected_turn_refusal(&self, body: &Value) -> Option<Value> {
        let turn = body["expected_turn"].as_u64()?;
        let seq = body["expected_progress_seq"].as_u64();
        if self.busy && self.writer.turn() == turn && seq == Some(self.last_progress_seq) {
            return None;
        }
        Some(json!({"ok": false, "class": "self-heal-moved",
            "error": format!(
                "the turn moved since the watcher judged it (expected turn {turn} at                  progress {}, now turn {} at progress {}, busy {}); nothing was touched",
                seq.unwrap_or(0), self.writer.turn(), self.last_progress_seq, self.busy)}))
    }

    fn control(&mut self, request: control::Request) -> Result<()> {
        // Taken up here or not at all (#3045): a request whose wait ended
        // behind exit handling or a harness-line backlog was answered not
        // run, so a stale hold, console line, approval or relaunch must
        // not apply now that the loop reached it.
        if !request.claim() {
            return Ok(());
        }
        let op = request.body["op"].as_str().unwrap_or("").to_owned();
        let answer = match op.as_str() {
            "wake" => {
                self.rescan = true;
                json!({"ok": true})
            }
            "status" => json!({
                "ok": true,
                "status": self.status,
                "busy": self.busy,
                "turn": self.writer.turn(),
                "generation": self.writer.generation(),
                "session": self.config.session,
                "session_pending": self.config.adapter.session_is_pending(),
                "session_unpersisted": self.unpersisted_session,
                "wrapper_pid": std::process::id(),
                "harness_pid": self.harness.as_ref().map(|harness| harness.child.id()),
                "current": self.current.as_ref().map(|current| current.queue_id.clone()),
                "running_turn": self.running_turn,
                "unsettled_turn": self.unsettled_turn,
                "last_seq": self.writer.next_seq().saturating_sub(1),
                "last_progress_seq": self.last_progress_seq,
                "stopping": self.stopping,
                "held": self.held,
                "approvals_pending": self.approvals.len(),
                "relaunch_pending": self.pending_relaunch.is_some(),
                "writer_sweep": WRITER_SWEEP,
            }),
            "approvals" => approvals_answer(&self.approvals),
            "approval" => self.approval_answer(&request.body, request.peer)?,
            "console.input" => self.console_input(&request.body, request.peer)?,
            "interrupt" if self.expected_turn_refusal(&request.body).is_some() => self
                .expected_turn_refusal(&request.body)
                .expect("just proved"),
            "interrupt" => {
                let input = self
                    .harness
                    .as_ref()
                    .and_then(|harness| harness.input.clone());
                // #3091: the exact running turn, or a refusal. Muse
                // serve resolves an omitted turnId to whatever runs at
                // admission and `current` is a written-but-unstarted
                // input, so neither may stand in for it. The other
                // adapters name no turn, but the wrapper still knows
                // `busy`, so an idle lane refuses there too instead of
                // the exec relay acknowledging nothing and Claude Code
                // receiving an interrupt for no turn. A written input
                // the harness holds is not idle on those adapters;
                // Muse serve still needs a turn there isn't yet, so
                // takeover asks again once that input starts.
                let turn = self.running_turn.clone();
                // An unsettled turn isn't idle either: its exec is
                // what an interrupt can still end, and refusing left
                // stop and relaunch as the only way out of one that
                // hung before it started. A harness with no interrupt
                // surface refuses before any of that, so it never
                // holds the queue for a turn it can't end.
                let refusal = if !self.config.adapter.supports_interrupt() {
                    Some(json!({"ok": false, "class": "unsupported",
                        "error": "this headless harness does not support interrupt"}))
                } else if !self.busy && self.current.is_none() && self.unsettled_turn.is_none() {
                    Some(json!({"ok": false, "class": "no_running_turn",
                        "error": "no turn is running; nothing was interrupted and the queue was not held"}))
                } else if self.config.adapter.interrupt_needs_turn() && turn.is_none() {
                    Some(json!({"ok": false, "class": "no_running_turn",
                    "error": if self.busy {
                        "a turn is running but the harness has not named it; refusing to interrupt a turn the wrapper cannot name"
                    } else {
                        "no turn is running yet; the harness holds a written input that has not started, and only a started turn can be named"
                    }}))
                } else if input.is_none() {
                    Some(json!({"ok": false, "error": "no harness is running"}))
                } else {
                    None
                };
                if let Some(refusal) = refusal {
                    refusal
                } else {
                    let input = input.expect("a harness input was proved above");
                    let prior_hold = self.interrupt_hold_until;
                    // The follow-up is proved and queued before the
                    // interrupt reaches the harness (#3091 review).
                    // Delivery cannot run inside this control request,
                    // and the pending control below blocks it until
                    // the answer, so queuing first changes no delivery
                    // order; what it changes is that a refused console
                    // line — a bad peer, no identity, oversized text, a
                    // queue error — refuses the whole request instead
                    // of interrupting the turn, losing the message and
                    // answering `ok: true`.
                    let follow = match request.body["text"]
                        .as_str()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                    {
                        Some(text) => Some(self.console_input(
                            &json!({
                                "text": text,
                                "user": request.body["user"].as_str().unwrap_or_default(),
                                "tty": request.body["tty"].as_str().unwrap_or_default(),
                            }),
                            request.peer,
                        )?),
                        None => None,
                    };
                    if let Some(follow) = follow.as_ref().filter(|follow| {
                        follow["ok"] != true || follow["queue_id"].as_str().is_none()
                    }) {
                        let mut refusal = follow.clone();
                        refusal["interrupted"] = json!(false);
                        refusal
                    } else {
                        self.next_request += 1;
                        let request_id = format!("agentctl-interrupt-{}", self.next_request);
                        let line = self.config.adapter.interrupt_line(
                            &request_id,
                            &self.config.session,
                            turn.as_deref(),
                        );
                        match input.send(line.into_bytes()) {
                            Ok(()) => {
                                // Only a running turn can end interrupted;
                                // a refusal clears this again (#3091).
                                self.interrupt_requested = self.busy;
                                let causation = self.turn_causation.clone();
                                self.emit(
                                    "interrupt.requested",
                                    causation.as_deref(),
                                    json!({"request_id": request_id, "busy": self.busy,
                                           "turn_id": turn}),
                                )?;
                                self.pending_controls.insert(
                                    request_id,
                                    PendingControl {
                                        reply: request.reply,
                                        follow,
                                        turn,
                                        deadline: request.answer_deadline,
                                        prior_hold,
                                        release_queue: request.body["release_queue"] == true,
                                    },
                                );
                                return Ok(());
                            }
                            Err(error) => {
                                if self.interrupt_hold_until.is_none() {
                                    self.interrupt_hold_until =
                                        prior_hold.filter(|until| *until > Instant::now());
                                }
                                // The interrupt never reached the harness,
                                // so its follow-up must not run as one.
                                let cancelled = follow
                                    .as_ref()
                                    .and_then(|follow| follow["queue_id"].as_str())
                                    .map(|queue_id| {
                                        queue::cancel(
                                            &self.queue_root,
                                            queue_id,
                                            "the interrupt could not reach the harness",
                                        )
                                        .map(|outcome| json!(outcome))
                                        .map_err(|error| error.to_string())
                                    });
                                json!({"ok": false,
                                       "error": format!("harness input closed: {error}"),
                                       "follow_cancel_outcome": cancelled.as_ref()
                                           .and_then(|done| done.as_ref().ok()),
                                       "follow_cancel_error": cancelled.as_ref()
                                           .and_then(|done| done.as_ref().err())})
                            }
                        }
                    }
                }
            }
            "relaunch" => {
                let arguments = request.body["arguments"].as_array().map(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<Vec<String>>>()
                });
                match arguments {
                    Some(Some(arguments))
                        if arguments.iter().all(|a| !a.is_empty() && !a.contains('\0')) =>
                    {
                        let busy = self.busy;
                        self.pending_relaunch = Some(arguments);
                        if !busy {
                            self.begin_relaunch();
                        }
                        json!({"ok": true, "pending": busy, "busy": busy})
                    }
                    _ => {
                        json!({"ok": false, "error": "relaunch needs an arguments array of nonempty strings"})
                    }
                }
            }
            // A recovery stop (#3473) goes through the run loop rather
            // than the connection thread's stop bypass, because only the
            // loop can prove the judged turn still runs.
            "stop-if-turn" => match self.expected_turn_refusal(&request.body) {
                Some(refusal) => refusal,
                None if request.body["expected_turn"].as_u64().is_none() => {
                    json!({"ok": false, "error": "stop-if-turn needs expected_turn and expected_progress_seq"})
                }
                None => {
                    let mut recorded = true;
                    if self.stopping.is_none() {
                        self.stopping = Some("stop-request".to_owned());
                        recorded = control::write_stop_marker(
                            &self.config.agent_directory,
                            "stop-request",
                        )
                        .is_ok();
                    }
                    json!({"ok": true, "stopping": true, "recorded": recorded})
                }
            },
            "stop" => {
                // Socket stops are answered by the connection thread (serve_stoppable)
                // and arrive here only through a direct channel; same recording either
                // way, so an accepted stop survives this wrapper (#2695).
                let mut recorded = true;
                if self.stopping.is_none() {
                    self.stopping = Some("stop-request".to_owned());
                    recorded =
                        control::write_stop_marker(&self.config.agent_directory, "stop-request")
                            .is_ok();
                }
                json!({"ok": true, "stopping": true, "recorded": recorded})
            }
            "hold" => {
                self.held = true;
                json!({"ok": true, "held": true, "busy": self.busy})
            }
            "release" => {
                self.held = false;
                self.rescan = true;
                json!({"ok": true, "held": false})
            }
            other => {
                json!({"ok": false, "error": format!("unknown op {:?}", events::excerpt(other, 200))})
            }
        };
        let _ = request.reply.try_send(answer);
        Ok(())
    }

    /// Hand one line to the harness's writer thread; false when its input is closed.
    fn write_harness(&self, line: String) -> bool {
        self.harness
            .as_ref()
            .and_then(|harness| harness.input.as_ref())
            .is_some_and(|input| input.send(line.into_bytes()).is_ok())
    }

    /// Hold a permission prompt for the owner's answer and log it.
    fn permission_request(&mut self, mut request: claude::PermissionRequest) -> Result<()> {
        // A re-presented prompt (a session resume re-issues it) updates
        // the held one; it never holds twice for the same prompt.
        if let Some(pending) = self
            .approvals
            .iter_mut()
            .find(|pending| pending.request_id == request.request_id)
        {
            if request.requirement.is_some() {
                pending.requirement = request.requirement;
            }
            if !request.choices.is_empty() {
                pending.choices = request.choices;
            }
            if pending.answer_failed {
                pending.answer_failed = false;
                if pending.retry_on_update {
                    pending.deadline = Instant::now();
                }
            }
            return Ok(());
        }
        // Display fields bounded at ingestion, whichever harness asked
        // (#3045): summary, detail and reason arrive bounded, and a tool,
        // path or identifier past these is not one the owner can judge by.
        // What the answer must echo — the request ID, input, requirement
        // and choices — is never cut.
        request.tool = events::excerpt(&request.tool, 200);
        request.reason_type = events::excerpt(&request.reason_type, 64);
        request.tool_use_id = events::excerpt(&request.tool_use_id, 200);
        request.blocked_path = request
            .blocked_path
            .map(|path| events::excerpt(&path, 1024));
        let causation = self.turn_causation.clone();
        if !self
            .config
            .adapter
            .asks_wrapper(&self.config.arguments, self.config.approvals)
        {
            // Not asked for; answer at once, as `--permission-prompts none` would.
            let message = format!(
                "Denied automatically (source: {}): this headless session takes no \
                 approvals, so nothing ran.{} Do not retry the same call.",
                approval::denial_source(&request.reason_type, "this no-approvals session"),
                if request.reason.trim().is_empty() {
                    String::new()
                } else {
                    format!(
                        " The harness asked because: {}.",
                        request.reason.trim().trim_end_matches('.')
                    )
                }
            );
            self.next_request += 1;
            let control_id = format!("agentctl-approval-{}", self.next_request);
            match self.config.adapter.permission_answer_line(
                &request.request_id,
                false,
                &Value::Null,
                &message,
                request.requirement.as_ref(),
                &request.choices,
                &self.config.session,
                &control_id,
            ) {
                Some((line, carried)) => {
                    if self.write_harness(line) {
                        if !carried {
                            self.enqueue_notice_kind(
                                &format!("denial-g{}-{control_id}", self.writer.generation()),
                                &format!(
                                    "[agentctl daemon] Tool failure: {message} The {} call \
                                     ({}) didn't run.",
                                    request.tool, request.summary
                                ),
                                agent_queue::SendKind::WatcherNotice,
                                "denial_notice",
                            )?;
                        }
                        self.pending_approval_controls.insert(
                            control_id,
                            json!({"id": Value::Null, "tool": request.tool,
                                   "summary": request.summary,
                                   "tool_use_id": request.tool_use_id,
                                   "decision": "denied", "causation": causation}),
                        );
                    } else {
                        self.emit(
                            "error",
                            causation.as_deref(),
                            json!({"class": "approval_answer_unbuildable",
                                   "id": Value::Null, "tool": request.tool,
                                   "summary": request.summary,
                                   "tool_use_id": request.tool_use_id,
                                   "decision": "denied",
                                   "message": "the harness input is closed; the answer was not delivered"}),
                        )?;
                    }
                }
                None => {
                    self.emit(
                        "error",
                        causation.as_deref(),
                        json!({"class": "approval_answer_unbuildable",
                               "id": Value::Null, "tool": request.tool,
                               "summary": request.summary,
                               "tool_use_id": request.tool_use_id,
                               "decision": "denied",
                               "offered": request.choices.iter()
                                   .map(|choice| choice.decision.clone())
                                   .collect::<Vec<_>>(),
                               "message": "the prompt offers no choice that refuses this call, so no answer was sent"}),
                    )?;
                }
            }
            return Ok(());
        }
        if let Some(receipt) = self.config.adapter.permission_receipt_line(&request) {
            self.write_harness(receipt);
        }
        let id = approval::approval_id(self.writer.next_seq());
        let timeout = self.config.approval_timeout;
        self.emit(
            "approval.requested",
            causation.as_deref(),
            json!({
                "id": id,
                "tool": request.tool,
                "summary": request.summary,
                "detail": request.detail,
                "complete": request.complete,
                "reason": request.reason,
                "reason_type": request.reason_type,
                "blocked_path": request.blocked_path,
                "tool_use_id": request.tool_use_id,
                "timeout_s": timeout.as_secs(),
                // #2421: under deny-at-once nobody is asked; the event is
                // informational, and a bridge never posts it as a question.
                "policy": if timeout.is_zero() { Value::from("deny-at-once") } else { Value::Null },
            }),
        )?;
        let now = Instant::now();
        // #2421: a zero timeout denies at once, after only the short grace
        // in which the host's own permission hooks may still settle it.
        let wait = if timeout.is_zero() {
            approval::POLICY_GRACE
        } else {
            timeout
        };
        self.approvals.push(PendingApproval {
            id,
            request_id: request.request_id,
            tool: request.tool,
            summary: request.summary,
            detail: request.detail,
            complete: request.complete,
            reason: request.reason,
            reason_type: request.reason_type,
            blocked_path: request.blocked_path,
            input: request.input,
            tool_use_id: request.tool_use_id,
            requirement: request.requirement,
            choices: request.choices,
            answer_failed: false,
            retry_on_update: false,
            asked_at: now,
            deadline: now + wait,
            causation,
        });
        Ok(())
    }

    /// Answer pending prompt `index` and log the decision: `approved`, `denied` (with the message
    /// the model reads), or `cancelled` (the harness withdrew it or is gone; nothing is sent).
    ///
    /// An answer that can't be built or delivered is never logged as a
    /// decision (#3473 agentctl-stuck-turn-selfheal). The prompt stays held
    /// with its deadline pushed out, the log names the choices that were
    /// offered, and the caller gets `unbuildable` instead of a success —
    /// the old shape wrote an empty line for a prompt with no `denied`
    /// choice and recorded a denial the harness never saw.
    fn settle_approval(
        &mut self,
        index: usize,
        decision: &str,
        by: &str,
        reason: Option<&str>,
    ) -> Result<Value> {
        let timeout = self.config.approval_timeout.as_secs();
        let message = match (decision, by) {
            ("denied", "policy") => {
                approval::policy_denial_message(
                    &self.approvals[index].id,
                    &self.approvals[index].reason,
                    &self.approvals[index].reason_type,
                )
            }
            ("denied", "timeout") => format!(
                "Denied: this call needed the owner's approval (approval {}), and no answer came within {timeout} s. Ask the owner in chat if it is still needed.",
                self.approvals[index].id
            ),
            ("denied", by) => {
                let place = if by.starts_with("console:") {
                    "at the console"
                } else {
                    "in chat"
                };
                match reason {
                    Some(reason) => format!(
                        "The owner denied this call {place} (approval {}): {reason}",
                        self.approvals[index].id
                    ),
                    None => {
                        format!("The owner denied this call {place} (approval {}).", self.approvals[index].id)
                    }
                }
            }
            _ => String::new(),
        };
        let mut message_carried = true;
        if decision != "cancelled" && by != "harness-resolved" {
            self.next_request += 1;
            let control_id = format!("agentctl-approval-{}", self.next_request);
            let pending = &self.approvals[index];
            let line = self.config.adapter.permission_answer_line(
                &pending.request_id,
                decision == "approved",
                &pending.input,
                &message,
                pending.requirement.as_ref(),
                &pending.choices,
                &self.config.session,
                &control_id,
            );
            let sent = json!({
                "id": pending.id, "tool": pending.tool, "summary": pending.summary,
                "tool_use_id": pending.tool_use_id, "decision": decision,
                "causation": pending.causation,
                "offered": pending.choices.iter()
                    .map(|choice| choice.decision.clone()).collect::<Vec<_>>(),
            });
            let failure = match line {
                None => Some((
                    "approval_answer_unbuildable",
                    "the prompt offers no choice that carries this decision, so no answer was sent",
                )),
                Some((line, carried)) => {
                    message_carried = carried;
                    if self.write_harness(line) {
                        self.pending_approval_controls
                            .insert(control_id, sent.clone());
                        None
                    } else {
                        Some((
                            "approval_answer",
                            "the harness input is closed; the answer was not delivered",
                        ))
                    }
                }
            };
            if let Some((class, message)) = failure {
                let first = !self.approvals[index].answer_failed;
                let pending = &mut self.approvals[index];
                pending.answer_failed = true;
                pending.retry_on_update = matches!(by, "policy" | "timeout");
                // Bounded, and never a spin: an update retries at once,
                // otherwise the deadline looks again in a minute.
                pending.deadline = pending
                    .deadline
                    .max(Instant::now() + Duration::from_secs(60));
                if first {
                    self.emit(
                        "error",
                        sent["causation"].as_str(),
                        json!({"class": class, "message": message,
                               "id": sent["id"], "tool": sent["tool"],
                               "summary": sent["summary"],
                               "tool_use_id": sent["tool_use_id"],
                               "decision": decision, "offered": sent["offered"]}),
                    )?;
                }
                return Ok(json!({"id": sent["id"], "decision": decision,
                                 "unbuildable": true, "class": class,
                                 "error": message, "offered": sent["offered"]}));
            }
        }
        let pending = self.approvals.remove(index);
        // OWNER411: a policy denial must reach the agent as a visible
        // failure with its source, never as a bare rejection or a hang.
        // The harness ends the call either way; when its reject choice
        // took no feedback, the reason queues here instead.
        if decision == "denied" && !message.is_empty() && !message_carried {
            self.enqueue_notice_kind(
                &format!("denial-{}", pending.id),
                &format!(
                    "[agentctl daemon] Tool failure: {message} The {} call ({}) didn't run.",
                    pending.tool, pending.summary
                ),
                agent_queue::SendKind::WatcherNotice,
                "denial_notice",
            )?;
        }
        let data = json!({
            "id": pending.id,
            "decision": decision,
            "by": by,
            "reason": reason,
            "tool": pending.tool,
            "summary": pending.summary,
            "tool_use_id": pending.tool_use_id,
            "reason_type": pending.reason_type,
            "message_carried": message_carried,
            "waited_ms": pending.asked_at.elapsed().as_millis() as u64,
            "timeout_s": timeout,
        });
        self.emit(
            "approval.decided",
            pending.causation.as_deref(),
            data.clone(),
        )?;
        Ok(data)
    }

    /// The `approval` control request: an answer from a bridge's verified owner (`by:
    /// chat:SENDER`, naming the prompt's ID) or the owner at a terminal (`console:USER`), never
    /// from the agent itself. An answer not taken is logged as `approval.refused`, which a
    /// bridge posts back to its channel.
    /// Queue one owner-typed console line as a plain user turn (#670
    /// agentctl-console). The peer is proved as for an approval answer —
    /// never the harness or a process running as this agent — and must
    /// also run as the wrapper's own user. The text is queued byte for
    /// byte with its origin; a refused request is logged with a masked
    /// excerpt, since it records a laundering attempt.
    fn console_input(&mut self, body: &Value, peer: Option<approval::Peer>) -> Result<Value> {
        let text = body["text"].as_str().unwrap_or_default().to_owned();
        let user = body["user"].as_str().unwrap_or_default().to_owned();
        let tty = body["tty"].as_str().unwrap_or_default().to_owned();
        if text.is_empty() || text.len() > CONSOLE_INPUT_MAX_BYTES {
            return Ok(json!({"ok": false, "class": "invalid",
                "error": format!("console text must be 1..={CONSOLE_INPUT_MAX_BYTES} bytes")}));
        }
        if !approval::valid_by(&format!("console:{user}"))
            || tty.is_empty()
            || tty.len() > 200
            || tty.chars().any(char::is_control)
        {
            return Ok(json!({"ok": false, "class": "invalid",
                "error": "console input must name its user and terminal".to_owned()}));
        }
        let refuse = |wrapper: &mut Self, error: String| -> Result<Value> {
            wrapper.emit(
                "console.refused",
                None,
                json!({"peer_pid": peer.map(|peer| peer.pid), "message": error, "excerpt": masked_excerpt(&text)}),
            )?;
            Ok(json!({"ok": false, "class": "refused", "error": error}))
        };
        let harness = self.harness.as_ref().map(|harness| harness.child.id());
        // Not peer_refusal's cgroup clause: a console legitimately runs
        // in the owner's session scope beside a terminal-started
        // wrapper. The laundering guards are the descendant and
        // agent-ancestry checks, plus the user ID below.
        if let Some(error) = approval::peer_refusal(peer, harness, &self.config.agent, false) {
            return refuse(self, error);
        }
        // SAFETY: getuid cannot fail.
        let own_uid = unsafe { libc::getuid() };
        if peer.map(|peer| peer.uid) != Some(own_uid) {
            return refuse(
                self,
                format!("console input must come from the wrapper's own user (uid {own_uid})"),
            );
        }
        let origin = json!({
            "kind": "console", "user": user, "uid": own_uid, "tty": tty,
            "peer_pid": peer.map(|peer| peer.pid), "session": self.config.session,
        });
        let from = format!("console:{user}");
        let enqueued = queue::enqueue_into(
            &self.queue_root,
            queue::Lane::InboxV2,
            None,
            true,
            &Blocking,
            |identifier| {
                // The console item is the one shared raw definition (#1223
                // bridge-raw-headless): the owner's line reaches the harness
                // byte for byte, marked `raw` like a bridge raw item for the
                // same text, with the console origin riding along.
                let mut item = crate::agent::enqueued_item(identifier, &text, true);
                item["from"] = json!(from);
                item["origin"] = origin.clone();
                item["priority"] = json!("urgent");
                item["deliver"] = json!("now");
                // The owner's own line is work, however raw its
                // transport: a verdict stamp mustn't stand over it.
                // The wrapper holds no lifecycle lock to clear a stamp
                // itself, so the stamp transaction and the next pass
                // read this kind instead.
                agent_queue::schema::stamp_send_kind(&mut item, agent_queue::SendKind::OwnerPrompt);
                item
            },
        );
        match enqueued {
            Ok(queue_id) => {
                // A fresh console line releases a post-interrupt hold (#1879 C).
                self.interrupt_hold_until = None;
                self.rescan = true;
                // Name the new item's place, so a console can show
                // `position N of M; running turn Xs old` instead of a
                // bare queue id the owner cannot act on.
                let pending = queue::pending_in_queue_order(&self.directories).unwrap_or_default();
                let queue_depth = pending.len();
                let queue_position = pending
                    .iter()
                    .position(|path| {
                        path.file_stem()
                            .is_some_and(|stem| stem.to_string_lossy() == queue_id)
                    })
                    .map_or(queue_depth, |index| index + 1);
                let running_turn_age_seconds =
                    self.turn_started.map(|started| started.elapsed().as_secs());
                Ok(json!({"ok": true, "queue_id": queue_id,
                    "queue_position": queue_position, "queue_depth": queue_depth,
                    "running_turn_age_seconds": running_turn_age_seconds}))
            }
            Err(error) => Ok(json!({"ok": false, "class": "queue", "error": error.to_string()})),
        }
    }

    fn approval_answer(&mut self, body: &Value, peer: Option<approval::Peer>) -> Result<Value> {
        let by = body["by"].as_str().unwrap_or_default().to_owned();
        let id = body["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let decision_text = body["decision"].as_str().unwrap_or_default().to_owned();
        let refuse = |wrapper: &mut Self, class: &str, error: String| -> Result<Value> {
            wrapper.emit(
                "approval.refused",
                None,
                json!({"id": id, "decision": decision_text, "by": by, "peer_pid": peer.map(|peer| peer.pid),
                       "class": class, "message": error}),
            )?;
            Ok(json!({"ok": false, "class": class, "error": error,
                      "pending": wrapper.approvals.iter().map(|p| p.id.clone()).collect::<Vec<_>>()}))
        };
        let Some(decision) = body["decision"].as_str().and_then(Decision::parse) else {
            return refuse(
                self,
                "invalid",
                "decision must be approve or deny".to_owned(),
            );
        };
        if !approval::valid_by(&by) {
            return refuse(
                self,
                "invalid",
                "by must name the approver as chat:SENDER or console:USER".to_owned(),
            );
        }
        let harness = self.harness.as_ref().map(|harness| harness.child.id());
        if let Some(error) = approval::peer_refusal(
            peer,
            harness,
            &self.config.agent,
            self.config.approval_cgroup_check,
        ) {
            return refuse(self, "refused", error);
        }
        let queue_id = body["queue_id"]
            .as_str()
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
            .map(str::to_owned);
        if let Some((approval, _)) = queue_id.as_ref().and_then(|id| self.consume.get(id)) {
            // The same chat message offered again (its bridge restarted before queuing it).
            return Ok(json!({"ok": true, "already": true, "approval": {"id": approval}}));
        }
        let chat = by.starts_with("chat:");
        let pending: Vec<String> = self.approvals.iter().map(|p| p.id.clone()).collect();
        let index = match &id {
            Some(id) => self.approvals.iter().position(|pending| &pending.id == id),
            // In chat a bare answer could meet a prompt the owner has not been shown yet.
            None if chat => {
                return refuse(
                    self,
                    "invalid",
                    "an answer in chat must name the approval ID, as in `approve a12`".to_owned(),
                );
            }
            None if pending.len() == 1 => Some(0),
            None if pending.len() > 1 => {
                return refuse(
                    self,
                    "ambiguous",
                    format!(
                        "{} approvals are pending ({}); name one",
                        pending.len(),
                        pending.join(", ")
                    ),
                );
            }
            None => None,
        };
        let Some(index) = index else {
            let error = match (&id, pending.is_empty()) {
                (Some(id), true) => {
                    format!("approval {id} is not waiting (answered, timed out or withdrawn); no approval is pending")
                }
                (Some(id), false) => format!(
                    "approval {id} is not waiting (answered, timed out or withdrawn); pending: {}",
                    pending.join(", ")
                ),
                (None, _) => "no approval is pending".to_owned(),
            };
            return refuse(self, "not_pending", error);
        };
        // #2421: under deny-at-once nobody is asked, so nobody may approve,
        // even in the short grace before the policy denies the call.
        if decision == Decision::Approve && self.config.approval_timeout.is_zero() {
            let pending_id = self.approvals[index].id.clone();
            return refuse(
                self,
                "policy",
                format!(
                    "approval {pending_id} is denied by policy (approval_timeout_s 0, deny at once); approvals are not taken"
                ),
            );
        }
        if chat && decision == Decision::Approve && !self.approvals[index].complete {
            let pending_id = self.approvals[index].id.clone();
            return refuse(
                self,
                "incomplete",
                format!(
                    "approval {pending_id}'s call could not be shown whole (cut or credential-like words masked), so only the console can approve it: agentctl approve {} {pending_id}",
                    self.config.agent
                ),
            );
        }
        let reason = body["reason"]
            .as_str()
            .map(|reason| {
                events::excerpt(
                    &self.config.adapter.denial_text(reason),
                    ANSWER_REASON_BYTES,
                )
            })
            .filter(|reason| !reason.trim().is_empty());
        let decided = match decision {
            Decision::Approve => "approved",
            Decision::Deny => "denied",
        };
        let data = self.settle_approval(index, decided, &by, reason.as_deref())?;
        if data["unbuildable"] == true {
            return Ok(json!({"ok": false, "class": data["class"],
                             "error": data["error"], "approval": data,
                             "pending": self.approvals.iter()
                                 .map(|p| p.id.clone()).collect::<Vec<_>>() }));
        }
        if let Some(queue_id) = queue_id {
            if let Some(id) = data["id"].as_str() {
                self.consume
                    .insert(queue_id, (id.to_owned(), Instant::now()));
            }
            self.rescan = true;
        }
        Ok(json!({"ok": true, "approval": data}))
    }

    /// Deny every prompt whose owner did not answer in time.
    fn check_approval_deadlines(&mut self) -> Result<()> {
        let now = Instant::now();
        while let Some(index) = self
            .approvals
            .iter()
            .position(|pending| now >= pending.deadline)
        {
            // #2421: under a zero timeout nobody was ever asked; the
            // policy denied it, and the event says so.
            let by = if self.config.approval_timeout.is_zero() {
                "policy"
            } else {
                "timeout"
            };
            self.settle_approval(index, "denied", by, None)?;
        }
        Ok(())
    }

    /// An interrupt the harness accepted, or one whose silence left
    /// the outcome unknown, releases the queue the same way (#1879
    /// B/C): a queued follow-up may run, while a bare interrupt holds
    /// the queue until the next console line or ~30 s.
    fn interrupt_decided(&mut self, pending: &PendingControl) {
        // A message interrupt releases its message (#3091 review):
        // a bare interrupt decided just before it used to hold the
        // queue for 30 s with the follow-up inside. A bare interrupt
        // likewise holds nothing while another interrupt's follow-up
        // still waits for its answer.
        if pending.follow.is_some() || pending.release_queue {
            self.interrupt_hold_until = None;
            self.rescan = true;
        } else if self
            .pending_controls
            .values()
            .any(|other| other.follow.is_some())
        {
            self.rescan = true;
        } else {
            self.interrupt_hold_until = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    /// Release every interrupt the harness never answered by the
    /// caller's deadline (#3045, #3091). The interrupt reached the
    /// harness, so its outcome is unknown rather than refused: the
    /// follow-up that is already queued may be delivered, and a late
    /// harness answer finds nothing pending and changes nothing.
    fn check_pending_controls(&mut self) -> Result<()> {
        let now = Instant::now();
        let expired: Vec<String> = self
            .pending_controls
            .iter()
            .filter(|(_, pending)| now >= pending.deadline)
            .map(|(request_id, _)| request_id.clone())
            .collect();
        for request_id in expired {
            let Some(pending) = self.pending_controls.remove(&request_id) else {
                continue;
            };
            let causation = self.turn_causation.clone();
            self.emit(
                "error",
                causation.as_deref(),
                json!({"class": "interrupt_unknown",
                       "request_id": request_id,
                       "turn_id": pending.turn,
                       "message": "the harness did not answer the interrupt by the caller's deadline; it may have applied"}),
            )?;
            self.interrupt_decided(&pending);
            let _ = pending.reply.try_send(json!({
                "ok": false, "class": "outcome_unknown", "retryable": false,
                "request_id": request_id, "turn_id": pending.turn,
                "error": "the wrapper took up the request but did not answer in time; it may have applied — check status before retrying",
            }));
        }
        Ok(())
    }

    /// Take each queued chat message that carried an accepted answer out of the queue as
    /// processed (`consumed: approval`), without typing it: the harness already has the answer.
    /// [`Self::deliver`] does the same for one that arrives between this look and its own.
    fn consume_answers(&mut self) -> Result<()> {
        self.consume
            .retain(|_, (_, at)| at.elapsed() < CONSUME_WINDOW);
        if self.consume.is_empty() {
            return Ok(());
        }
        for path in pending_in_queue_order(&self.directories)? {
            let Ok(queue_id) = queue::message_id_from_path(&path) else {
                continue;
            };
            if !self.consume.contains_key(&queue_id) {
                continue;
            }
            let lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            if path.exists() {
                self.consume_item(&path, &queue_id)?;
            }
            drop(lock);
        }
        Ok(())
    }

    /// Move the queued item at `path` to `processed/` as consumed by the answer it carried, and
    /// log it. The caller holds the delivery lock.
    fn consume_item(&mut self, path: &Path, queue_id: &str) -> Result<()> {
        let Some((approval_id, _)) = self.consume.remove(queue_id) else {
            return Ok(());
        };
        let Ok(mut document) = queue::load_message(path) else {
            return Ok(());
        };
        if document.contains_key("raw_slash") {
            return Ok(()); // #2838: pending() files it; no approval consumed it
        }
        document.insert("delivery_state".to_owned(), json!("processed"));
        document.insert("started_at".to_owned(), json!(unix_seconds()));
        document.insert("confirmed_at".to_owned(), json!(unix_seconds()));
        document.insert("consumed".to_owned(), json!("approval"));
        document.insert("approval_id".to_owned(), json!(approval_id));
        atomic_json(path, &Value::Object(document))?;
        queue::transition_into_processed(&self.directories, path)?;
        self.emit(
            "input.consumed",
            Some(queue_id),
            json!({"queue_id": queue_id, "as": "approval", "approval_id": approval_id}),
        )?;
        Ok(())
    }

    fn check_ack_deadline(&mut self) -> Result<()> {
        if self.config.adapter.serial_turns()
            && self.stopping.is_none()
            && self.harness.as_ref().is_some_and(|harness| {
                !harness.initialized && harness.spawned_at.elapsed() >= self.config.startup_grace
            })
        {
            let message = "the harness did not bind a conversation before the startup deadline";
            self.emit(
                "error",
                None,
                json!({"class": "harness_init_timeout", "message": message}),
            )?;
            return Err(fail(message));
        }

        let Some(current) = self.current.as_ref() else {
            return Ok(());
        };
        let now = Instant::now();
        let error = match current.queued_at {
            None => {
                // The clock starts once the harness has had its startup grace.
                let grace_end = self.harness.as_ref().map_or(current.written_at, |harness| {
                    harness.spawned_at + self.config.startup_grace
                });
                let start = current.written_at.max(grace_end);
                (now > start + self.config.ack_deadline).then(|| {
                    format!(
                        "the harness did not acknowledge the input within {} s",
                        self.config.ack_deadline.as_secs()
                    )
                })
            }
            Some(queued_at) => {
                // Queued but not started while the harness sits idle: it will not start it.
                let since = queued_at.max(self.idle_since);
                (!self.busy && now > since + self.config.ack_deadline).then(|| {
                    format!(
                        "the harness queued the input but stayed idle for {} s without starting it",
                        self.config.ack_deadline.as_secs()
                    )
                })
            }
        };
        let Some(error) = error else {
            return Ok(());
        };
        // A serial stream's results are positional and name no
        // caller input, so it goes first: a late acknowledgement
        // cannot be matched after we retire the input, and the
        // stream drops before another one is admitted. An adapter
        // that takes no mid-turn input beyond that runs one turn a
        // subprocess, so filing the input mustn't reopen delivery
        // (#1233 review). A relay that acknowledged the input holds
        // a turn that may only be starting slowly, and delivery
        // stays blocked until that turn's result. A relay that
        // never acknowledged anything has proved no such turn, so
        // the harness ends and restarts clean instead of the lane
        // waiting on a result nobody promised. Adapters that take
        // steering keep the old shape: the harness owns its queue,
        // and the next item goes in.
        let acknowledged = current.queued_at.is_some();
        let uuid = current.uuid.clone();
        if self.config.adapter.serial_turns() {
            self.fail_current(&error)?;
            return Err(fail(format!(
                "{error}; restarting the positional harness stream"
            )));
        }
        if self.config.adapter.takes_mid_turn_input() {
            return self.fail_current(&error).map(|_| ());
        }
        self.fail_current(&error)?;
        if acknowledged {
            self.unsettled_turn = Some(uuid);
        } else if let Some(harness) = self.harness.as_mut() {
            drop(harness.input.take());
            terminate_group(&mut harness.child);
        }
        Ok(())
    }

    /// File the written input and its batch in `failed/` with `error`
    /// (#3091): the acknowledgement deadline and a turn that failed
    /// before it started share this, so neither leaves `current`
    /// sitting in flight for the other to misname.
    fn fail_current(&mut self, error: &str) -> Result<Option<String>> {
        if self.current.is_none() {
            return Ok(None);
        }
        let mut current = self.current.take().expect("current input");
        strip_stamps(&mut current.document);
        current
            .document
            .insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
        current
            .document
            .insert("delivery_error".to_owned(), json!(error));
        {
            let _lock = lock_delivery(&self.queue_root, self.queue_identity, &Blocking)?;
            atomic_json(&current.inflight, &Value::Object(current.document.clone()))?;
            let failed = queue::transition_into_failed(&self.directories, &current.inflight)?;
            queue::failed_metadata(&failed, "possibly_submitted", error)?;
            // The whole group shares the head's fate (#2668 review): members left
            // inflight would look provably unread to recovery although the group was
            // written as one combined input.
            for member in &mut current.batch {
                strip_stamps(&mut member.document);
                member
                    .document
                    .insert("delivery_failed_at".to_owned(), json!(unix_seconds()));
                member
                    .document
                    .insert("delivery_error".to_owned(), json!(error));
                atomic_json(&member.inflight, &Value::Object(member.document.clone()))?;
                let failed = queue::transition_into_failed(&self.directories, &member.inflight)?;
                queue::failed_metadata(&failed, "possibly_submitted", error)?;
            }
        }
        self.emit(
            "error",
            Some(&current.queue_id),
            json!({"class": "possibly_submitted", "queue_id": current.queue_id, "message": error}),
        )?;
        for member in &current.batch {
            self.emit(
                "error",
                Some(&member.queue_id),
                json!({"class": "possibly_submitted", "queue_id": member.queue_id, "message": error}),
            )?;
        }
        Ok(Some(current.queue_id))
    }

    /// The harness's output ended: reap it, then restart it or give up.
    fn harness_exited(&mut self, hooks: &dyn Hooks) -> Result<Option<i32>> {
        let Some(mut harness) = self.harness.take() else {
            return Ok(None);
        };
        drop(harness.input.take());
        let status = wait_bounded(&mut harness.child, Duration::from_secs(10));
        hooks.harness_exit_gate();
        let code = status.and_then(|status| status.code());
        // A launcher can exit while its real harness, in the same process group, keeps the
        // session open; nothing of the group may outlive the harness record.
        let group = harness.child.id();
        let stderr = harness.stderr.take();
        drop(harness);
        self.pin_pid = None;
        self.pin_identity = None;
        self.pin_pending = false;
        self.pin_succeeded();
        end_process_group(group, Duration::from_secs(5));
        let (native_session, _) = self
            .config
            .adapter
            .launch_session(&self.config.session, false)
            .map_err(|error| io_fail("read harness conversation binding", error))?;
        let leftovers = own_session_writers(
            &native_session,
            &self.config.agent_directory,
            &self.config.agent,
        );
        if !leftovers.is_empty() {
            end_processes(&leftovers, Duration::from_secs(5));
        }
        // What the harness said on stderr before it went (#2248): with its group ended, the
        // stream reaches its end at once.
        let stderr_tail = stderr.and_then(|tail| tail.finish(STDERR_TAIL_WAIT));
        let exited = |next: String| {
            let mut data = json!({"code": code, "next": next});
            if let Some(tail) = &stderr_tail {
                data["stderr_tail"] = tail.clone();
            }
            data
        };
        self.clear_harness_record();
        if self.busy && self.stopping.is_none() {
            self.restart_notice = true;
        }
        while !self.approvals.is_empty() {
            self.settle_approval(0, "cancelled", "harness-exit", None)?;
        }
        self.denials.clear();
        self.interrupt_requested = false;
        self.busy = false;
        self.running_turn = None;
        self.turn_causation = None;
        self.tools.clear();
        self.started_inputs.clear();
        // An input written but not started stays in inflight/; recovery settles it from the
        // transcript before the next harness gets anything.
        self.current = None;
        // The unsettled turn's relay is gone, so nothing holds
        // delivery for the harness that restarts.
        self.unsettled_turn = None;
        // The interrupt reached the harness before it exited, so it
        // may have applied (#3091 review, #3045): outcome-unknown,
        // never a bare refusal, and the queue releases exactly as a
        // silent harness's deadline releases it — a queued follow-up
        // stays for the restarted harness.
        let exited_controls: Vec<PendingControl> = self
            .pending_controls
            .drain()
            .map(|(_, pending)| pending)
            .collect();
        for pending in &exited_controls {
            self.interrupt_decided(pending);
        }
        for pending in exited_controls {
            let _ = pending.reply.try_send(json!({
                "ok": false, "class": "outcome_unknown", "retryable": false,
                "turn_id": pending.turn,
                "follow": pending.follow.clone().unwrap_or(Value::Null),
                "error": "the harness exited after the interrupt reached it; it may have applied — check status before retrying",
            }));
        }
        // A stop answered while this exit was being handled must win over the
        // restart-limit give-up below (#2695): it was already told "stopping".
        self.observe_recorded_stop()?;
        if let Some(cause) = self.stopping.clone() {
            self.emit(
                "lifecycle.harness_exited",
                None,
                exited("stopping".to_owned()),
            )?;
            self.set_status("stopped")?;
            self.emit(
                "lifecycle.stopped",
                None,
                json!({"cause": cause, "harness_code": code}),
            )?;
            return Ok(Some(0));
        }
        if self.relaunching {
            self.relaunching = false;
            if let Some(arguments) = self.pending_relaunch.take() {
                self.config.arguments = arguments;
            }
            self.emit(
                "lifecycle.relaunched",
                None,
                json!({"session": self.config.session}),
            )?;
            self.restart_at = Some(Instant::now());
            self.set_status("idle")?;
            return Ok(None);
        }
        let now = Instant::now();
        self.restarts
            .retain(|at| now.duration_since(*at) < self.config.restart_window);
        if self.restarts.len() as u32 >= self.config.max_restarts {
            self.emit(
                "lifecycle.harness_exited",
                None,
                exited(format!(
                    "giving up after {} restarts in {} s",
                    self.restarts.len(),
                    self.config.restart_window.as_secs()
                )),
            )?;
            self.set_status("stopped")?;
            self.emit(
                "lifecycle.stopped",
                None,
                json!({"cause": "restart-limit", "harness_code": code}),
            )?;
            return Ok(Some(1));
        }
        let delay = Duration::from_secs(2u64.saturating_mul(1 + self.restarts.len() as u64));
        self.restarts.push(now);
        self.restart_at = Some(now + delay);
        self.emit(
            "lifecycle.harness_exited",
            None,
            exited(format!("restarting with --resume in {} s", delay.as_secs())),
        )?;
        self.set_status("unreachable")?;
        Ok(None)
    }

    fn harness_record_path(&self) -> PathBuf {
        self.config.agent_directory.join(HARNESS_FILE)
    }

    /// Remember the running harness's kernel identity, so a later wrapper refuses to start a
    /// second harness while this one lives (for example after this wrapper was killed).
    /// Clears any previous run's file first and re-observes post-exec (#1221).
    fn record_harness(&mut self, pid: u32) -> Option<agent_queue::identity::ProcessIdentity> {
        record_harness_file_stable(&self.config.agent_directory, pid)
    }

    fn clear_harness_record(&self) {
        let _ = std::fs::remove_file(self.harness_record_path());
    }

    /// Queue one notice for the agent, at a turn boundary, unless one with this ID exists.
    fn enqueue_notice(&mut self, id: &str, text: &str) -> Result<()> {
        self.enqueue_notice_kind(
            id,
            text,
            agent_queue::SendKind::RestartNotice,
            "restart_notice",
        )
    }

    fn enqueue_notice_kind(
        &mut self,
        id: &str,
        text: &str,
        kind: agent_queue::SendKind,
        error_class: &str,
    ) -> Result<()> {
        let enqueued = queue::enqueue_into(
            &self.queue_root,
            queue::Lane::InboxV2,
            Some(id),
            true,
            &Blocking,
            |identifier| {
                let mut item = json!({"id": identifier, "text": text, "queued_at": unix_seconds(),
                       "delivery_attempts": 0, "from": "wrapper", "priority": "normal",
                       "deliver": "turn-boundary"});
                agent_queue::schema::stamp_send_kind(&mut item, kind);
                item
            },
        );
        if let Err(error) = enqueued {
            self.emit(
                "error",
                None,
                json!({"class": error_class, "message": error.to_string()}),
            )?;
        }
        self.rescan = true;
        Ok(())
    }

    fn restart_text(&self, what: &str) -> String {
        let last_seq = self.writer.next_seq().saturating_sub(1);
        format!(
            "[agentctl] {what} at {}; the conversation was resumed, but the turn in progress was cut short. Last event before the restart: events#{last_seq} (agentctl tail {} --at {last_seq}). Re-read your records before continuing.",
            iso_now(),
            self.config.agent,
        )
    }

    /// A harness whose process exited while a descendant still holds its output open sends no
    /// end of output: treat it as exited a few seconds after the process is gone.
    fn harness_gone_without_eof(&mut self) -> bool {
        let Some(harness) = self.harness.as_mut() else {
            return false;
        };
        if harness.exited_at.is_none() && matches!(harness.child.try_wait(), Ok(Some(_))) {
            harness.exited_at = Some(Instant::now());
        }
        harness
            .exited_at
            .is_some_and(|at| at.elapsed() > Duration::from_secs(5))
    }

    /// Fold any stop recorded outside the loop into `stopping`: a control stop answered
    /// by its connection thread (#2695), or a marker a client recorded when it found no
    /// socket (possibly racing this wrapper's own start). The marker write here covers
    /// a failed best-effort write on the answering thread. A flag already
    /// set needs no marker read; without one, a marker that cannot be
    /// proved absent or whole errors rather than reading no stop (#3045).
    fn observe_recorded_stop(&mut self) -> Result<()> {
        if self.stopping.is_some() {
            return Ok(());
        }
        let recorded = if self.stop_requested.load(Ordering::SeqCst) {
            true
        } else {
            control::stop_marker_present(&self.config.agent_directory)
                .map_err(|error| io_fail("read the recorded stop", error))?
        };
        if recorded {
            self.stopping = Some("stop-request".to_owned());
            let _ = control::write_stop_marker(&self.config.agent_directory, "stop-request");
        }
        Ok(())
    }

    fn begin_stop_if_requested(&mut self, terminate: &AtomicBool) -> Result<()> {
        if terminate.load(Ordering::SeqCst) && self.stopping.is_none() {
            self.stopping = Some("signal".to_owned());
        }
        self.observe_recorded_stop()?;
        if self.stopping.is_some() && self.stop_deadline.is_none() {
            self.stop_deadline = Some(Instant::now() + self.config.stop_timeout);
            if let Some(harness) = self.harness.as_mut() {
                // Closing its input lets the harness finish what it holds, then exit.
                drop(harness.input.take());
            }
        }
        Ok(())
    }

    fn enforce_stop_deadline(&mut self) {
        let Some(deadline) = self.stop_deadline else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        if let Some(harness) = self.harness.as_mut() {
            terminate_group(&mut harness.child);
        }
        self.stop_deadline = Some(Instant::now() + Duration::from_secs(3600));
    }
}

/// Remove the recovery stamps that only an `inflight/` item carries.
fn strip_stamps(document: &mut Map<String, Value>) {
    document.remove("paste_tracking");
    document.remove("inflight_from");
    document.remove("paste_started_at");
    document.remove("delivery_claimed_at");
}

fn wait_bounded(child: &mut Child, limit: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                terminate_group(child);
                return child.wait().ok();
            }
            Err(_) => return None,
        }
    }
}

/// SIGTERM the harness's process group, then SIGKILL it after
/// [`HARNESS_TERM_GRACE`].
fn terminate_group(child: &mut Child) {
    end_process_group(child.id(), HARNESS_TERM_GRACE);
    let _ = child.try_wait();
}

/// Whether any process is left in process group `group`.
fn group_alive(group: i32) -> bool {
    // SAFETY: signal 0 only checks that the group exists.
    unsafe { libc::kill(-group, 0) == 0 }
}

/// SIGTERM every process of group `group` (a harness group made with `process_group(0)`), wait
/// up to `grace` for the whole group to be gone, not only its leader, then SIGKILL what is left.
pub fn end_process_group(group: u32, grace: Duration) {
    let Ok(group) = i32::try_from(group) else {
        return;
    };
    if group <= 1 || !group_alive(group) {
        return;
    }
    // SAFETY: signalling the harness's own process group.
    unsafe {
        libc::kill(-group, libc::SIGTERM);
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && group_alive(group) {
        thread::sleep(Duration::from_millis(50));
    }
    if group_alive(group) {
        // SAFETY: as above.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && group_alive(group) {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// SIGTERM `pids`, wait up to `grace` for them to exit, then SIGKILL the rest.
pub fn end_processes(pids: &[u32], grace: Duration) {
    let alive = |pid: u32| {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    };
    for pid in pids {
        // SAFETY: kill only sends a signal.
        unsafe {
            libc::kill(*pid as libc::pid_t, libc::SIGTERM);
        }
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && pids.iter().any(|pid| alive(*pid)) {
        thread::sleep(Duration::from_millis(50));
    }
    for pid in pids.iter().filter(|pid| alive(**pid)) {
        // SAFETY: as above.
        unsafe {
            libc::kill(*pid as libc::pid_t, libc::SIGKILL);
        }
    }
}

/// Whether `argv` runs a harness on `session`: the session ID right after `--resume`, `-r`,
/// `--session-id`, Pi's `--session`, or Antigravity's `--conversation`, joined to them
/// with `=`, or right
/// after Codex's `resume` subcommand (`codex resume <id>` and the relay's
/// `codex exec resume <id>`). The Codex form needs its subcommand shape,
/// so a bare `resume <id>` in some other program's arguments proves
/// nothing.
#[must_use]
pub fn argv_names_session(argv: &[&str], session: &str) -> bool {
    argv.windows(2).any(|pair| {
        matches!(
            pair[0],
            "--resume" | "-r" | "--session-id" | "--session" | "--conversation"
        ) && pair[1] == session
    }) || argv.iter().any(|argument| {
        [
            "--resume=",
            "--session-id=",
            "--session=",
            "--conversation=",
        ]
        .iter()
        .any(|flag| argument.strip_prefix(flag) == Some(session))
    }) || argv
        .windows(3)
        .any(|words| words[0] == "exec" && words[1] == "resume" && words[2] == session)
        || (argv.len() >= 3
            && Path::new(argv[0])
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "codex" || name == "codex.real")
            && argv[1] == "resume"
            && argv[2] == session)
}

/// One process running Claude Code on a session, with the program its
/// command line names. The program is what tells an operator whether the
/// writer is the harness they just stopped or something else that merely
/// names the session (#3194 headless-session-writers).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionWriter {
    /// Process id.
    pub pid: u32,
    /// The command line's first word, bounded and without control
    /// characters, so a writer cannot forge extra lines in a report.
    pub program: String,
}

/// Every process of this user other than this one that runs Claude Code on `session`, read
/// from `/proc/PID/cmdline` ([`argv_names_session`]). A writer of the session is one of these,
/// whatever started it: a wrapper's harness, a launcher's native child left behind, or an
/// interactive takeover.
#[must_use]
pub fn session_processes(session: &str) -> Vec<u32> {
    session_writers(session)
        .into_iter()
        .map(|writer| writer.pid)
        .collect()
}

/// [`session_processes`], keeping each writer's program for the report.
#[must_use]
pub fn session_writers(session: &str) -> Vec<SessionWriter> {
    let own = std::process::id();
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != own {
            if let Some(writer) = process_writer(pid, session) {
                found.push(writer);
            }
        }
    }
    found.sort_by_key(|writer| writer.pid);
    found
}

/// Whether process `pid` runs Claude Code on `session` ([`argv_names_session`]).
#[must_use]
pub fn process_runs_session(pid: u32, session: &str) -> bool {
    process_writer(pid, session).is_some()
}

/// Process `pid` as a writer of `session`, when its command line runs
/// Claude Code on it ([`argv_names_session`]).
fn process_writer(pid: u32, session: &str) -> Option<SessionWriter> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    // A zombie has an empty command line and writes nothing.
    let argv: Vec<&str> = cmdline
        .split(|byte| *byte == 0)
        .filter_map(|part| std::str::from_utf8(part).ok())
        .collect();
    // agentctl's own commands can name a session (`start --resume`) without running it.
    let agentctl = argv.first().is_some_and(|program| {
        Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("agentctl"))
    });
    (!agentctl && argv_names_session(&argv, session)).then(|| SessionWriter {
        pid,
        program: program_name(argv.first().copied().unwrap_or_default()),
    })
}

/// One program word as a report may carry it: bounded, no control
/// characters, and never empty.
fn program_name(program: &str) -> String {
    let name: String = program
        .chars()
        .map(|letter| if letter.is_control() { '?' } else { letter })
        .take(256)
        .collect();
    if name.is_empty() {
        "unknown".to_owned()
    } else {
        name
    }
}

/// The program process `pid` names in its command line, `unknown` when it
/// cannot be read.
#[must_use]
pub fn process_program(pid: u64) -> String {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return "unknown".to_owned();
    };
    let first = cmdline
        .split(|byte| *byte == 0)
        .next()
        .and_then(|part| std::str::from_utf8(part).ok())
        .unwrap_or_default();
    program_name(first)
}

/// Writers as a report names them: `1234 (claude), 5678 (sh)`.
#[must_use]
pub fn describe_writers(writers: &[SessionWriter]) -> String {
    writers
        .iter()
        .map(|writer| format!("{} ({})", writer.pid, writer.program))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Probe until `clear` accepts what stands or `wait` passes, then answer
/// the last probe. This is handback's wait shape without its signals: the
/// first probe runs at once, so a clear session costs one scan, and the
/// wait ends on the event rather than on a sleep budget.
pub(crate) fn poll_until<T>(
    wait: Duration,
    mut probe: impl FnMut() -> T,
    clear: impl Fn(&T) -> bool,
) -> T {
    let started = Instant::now();
    loop {
        let standing = probe();
        if clear(&standing) || started.elapsed() >= wait {
            return standing;
        }
        thread::sleep(Duration::from_millis(200).min(wait.saturating_sub(started.elapsed())));
    }
}

/// The writers of `session` still standing after waiting up to `wait` for
/// them to exit. Nothing is signalled: a legitimate interactive session
/// looks exactly like a lingering one (#3194 headless-session-writers).
#[must_use]
pub fn wait_for_session_clear(session: &str, wait: Duration) -> Vec<SessionWriter> {
    poll_until(
        wait,
        || session_writers(session),
        |writers| writers.is_empty(),
    )
}

/// Record a start guard's refusal in the agent directory, beside printing
/// it, and answer [`EXIT_LOCKED`]. The file is the copy an operator can
/// always read; a write that fails is named on stderr and changes no exit.
fn refuse_locked(config: &WrapperConfig, reason: &str, writers: &[SessionWriter]) -> i32 {
    eprintln!("agentctl run-headless: {reason}");
    let document = json!({
        "schema": "agentctl-headless-refusal/v1",
        "at": unix_seconds(),
        "pid": std::process::id(),
        "agent": config.agent,
        "reason": reason,
        "writers": writers.iter().map(|writer| {
            json!({"pid": writer.pid, "program": writer.program})
        }).collect::<Vec<_>>(),
    });
    if let Err(error) = atomic_json(&config.agent_directory.join(REFUSAL_FILE), &document) {
        eprintln!(
            "agentctl run-headless: the refusal could not be recorded in {}: {error}",
            config.agent_directory.display()
        );
    }
    EXIT_LOCKED
}

/// The last start guard's recorded refusal in `agent_directory`, when one
/// stands there in the shape [`refuse_locked`] wrote.
#[must_use]
pub fn recorded_refusal(agent_directory: &Path) -> Option<String> {
    let document = agent_queue::fsio::read_json(&agent_directory.join(REFUSAL_FILE)).ok()?;
    if document["schema"] != "agentctl-headless-refusal/v1" {
        return None;
    }
    document["reason"]
        .as_str()
        .filter(|reason| !reason.is_empty())
        .map(str::to_owned)
}

/// What `status` reports about the leftover writers this wrapper ends when its harness exits:
/// only those in its own Linux session ([`own_session_writers`]). A wrapper that does not report
/// it ends every writer of the session on the host, wherever it runs.
pub const WRITER_SWEEP: &str = "own-session";

/// The Linux session of `pid`, when it is alive.
#[must_use]
pub fn linux_session(pid: u32) -> Option<u32> {
    // SAFETY: getsid only reads the kernel's process table.
    let session = unsafe { libc::getsid(pid as libc::pid_t) };
    u32::try_from(session).ok().filter(|session| *session > 0)
}

/// `pid` and every ancestor of it, nearest first, from `/proc/PID/stat` parent links.
#[must_use]
pub fn process_chain(pid: u32) -> Vec<u32> {
    let mut chain = vec![pid];
    let mut current = u64::from(pid);
    while chain.len() < 256 {
        let Ok(Some(stat)) = agent_queue::identity::read_process_stat(current) else {
            break;
        };
        let Ok(parent) = u32::try_from(stat.parent_pid) else {
            break;
        };
        if parent == 0 || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = stat.parent_pid;
    }
    chain
}

/// The processes other live records of this agent's registry pin as their harness
/// (`harness_identity`, `custom_process_identity`), with the start time they were pinned at.
fn pinned_by_other_records(agent_directory: &Path, own: &str) -> Vec<(u32, u64)> {
    let Some(parent) = agent_directory.parent() else {
        return Vec::new();
    };
    let registry = if parent.file_name().and_then(|name| name.to_str())
        == Some(agent_queue::registry::AGENTS)
    {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    };
    let mut pinned = Vec::new();
    for name in agent_queue::registry::names(registry).unwrap_or_default() {
        if name == own {
            continue;
        }
        let Ok(directory) = agent_queue::registry::directory(registry, &name) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(directory.join("agent.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if record["lifecycle"] != "running" {
            continue;
        }
        for field in ["harness_identity", "custom_process_identity"] {
            let identity = &record[field];
            if let (Some(pid), Some(ticks)) = (
                identity["pid"]
                    .as_u64()
                    .and_then(|pid| u32::try_from(pid).ok()),
                identity["starttime_ticks"].as_u64(),
            ) {
                pinned.push((pid, ticks));
            }
        }
    }
    pinned
}

/// The writers of `session` ([`session_processes`]) this wrapper may end once its harness has
/// exited: those in its own Linux session, which its harness and anything the harness started
/// share. Never this wrapper or any ancestor of it, and never a process another live record of
/// the registry pins as its harness. A writer elsewhere, such as an interactive Claude Code
/// resumed on the same session in a terminal, belongs to someone else: it is left alone (the
/// next wrapper still refuses to start beside it).
#[must_use]
pub fn own_session_writers(session: &str, agent_directory: &Path, own: &str) -> Vec<u32> {
    let wrapper = std::process::id();
    let Some(own_session) = linux_session(wrapper) else {
        return Vec::new();
    };
    let ancestry = process_chain(wrapper);
    let pinned = pinned_by_other_records(agent_directory, own);
    session_processes(session)
        .into_iter()
        .filter(|pid| linux_session(*pid) == Some(own_session))
        .filter(|pid| !ancestry.contains(pid))
        .filter(|pid| {
            !pinned.iter().any(|(pinned, ticks)| {
                pinned == pid
                    && matches!(
                        agent_queue::identity::read_process_stat(u64::from(*pid)),
                        Ok(Some(stat)) if stat.starttime_ticks == *ticks
                    )
            })
        })
        .collect()
}

/// Record `pid` as the harness of the session in `agent_directory`'s `harness.json`, so no
/// wrapper starts a second harness while it lives. Also used by a takeover for its interactive
/// harness.
pub fn record_harness_file(agent_directory: &Path, pid: u32) {
    let _ = record_harness_file_stable(agent_directory, pid);
}

/// Like [`record_harness_file`], but first clears any previous run's file and
/// re-observes until the identity is stable and post-exec (#1221), returning
/// the pinned identity. No previous identity survives a failed observation.
pub fn record_harness_file_stable(
    agent_directory: &Path,
    pid: u32,
) -> Option<agent_queue::identity::ProcessIdentity> {
    clear_harness_file(agent_directory);
    let live =
        agent_queue::identity::observe_stable(u64::from(pid), Duration::from_secs(2)).ok()?;
    let identity = serde_json::to_value(live.identity.clone()).ok()?;
    let _ = atomic_json(
        &agent_directory.join(HARNESS_FILE),
        &json!({"schema": "agentctl-headless-harness/v1", "identity": identity}),
    );
    Some(live.identity)
}

/// Forget the harness recorded by [`record_harness_file`].
pub fn clear_harness_file(agent_directory: &Path) {
    let _ = std::fs::remove_file(agent_directory.join(HARNESS_FILE));
}

/// The PID of a harness a previous wrapper (or a takeover) started that is still alive, if any.
pub fn live_previous_harness(agent_directory: &Path) -> Option<u64> {
    let document = agent_queue::fsio::read_json(&agent_directory.join(HARNESS_FILE)).ok()?;
    let identity: agent_queue::identity::ProcessIdentity =
        serde_json::from_value(document.get("identity")?.clone()).ok()?;
    (agent_queue::identity::liveness(&identity) == agent_queue::identity::ProcessLiveness::Alive)
        .then_some(identity.pid)
}

/// Whether the previous generation ended without a clean, idle stop.
fn previous_ended_uncleanly(events_dir: &Path, generation: u64) -> bool {
    let Ok(all) = events::segments(events_dir) else {
        return false;
    };
    let Some(previous) = all
        .iter()
        .rev()
        .find(|segment| segment.generation < generation)
        .map(|segment| segment.generation)
    else {
        return false;
    };
    // The last two segments of that generation: a rotation may have just begun a new one, and
    // the last turn boundary is then in the segment before.
    let mut tail: Vec<events::Segment> = all
        .into_iter()
        .filter(|segment| segment.generation == previous)
        .collect();
    tail.drain(..tail.len().saturating_sub(2));
    let Ok(events) = events::read_segments(&tail) else {
        return false;
    };
    let busy_at_end = events
        .iter()
        .rev()
        .find(|event| event.kind == "turn.started" || event.kind == "turn.completed")
        .is_some_and(|event| event.kind == "turn.started");
    // A takeover's generation ends with `lifecycle.released` once its interactive session has
    // ended: that is a clean hand-off, not a crash.
    let clean = events.last().is_some_and(|event| {
        (event.kind == "lifecycle.stopped" && event.data["cause"] != "restart-limit")
            || event.kind == "lifecycle.released"
    });
    !clean || busy_at_end
}

/// Take the agent's headless lock without waiting; `None` when another wrapper holds it.
///
/// A registry layout migration moves an idle agent's directory while it holds every lock file in
/// it (#2636). When the directory moved between this open and the lock, the lock guards a
/// directory the wrapper would not run in: refused, after the lock is given back.
pub fn try_lock(agent_directory: &Path) -> Result<Option<agent_queue::fsio::HeldLock>> {
    let path = agent_directory.join(LOCK_FILE);
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| io_fail(&format!("open {}", path.display()), error))?;
    #[cfg(test)]
    tests::BETWEEN_OPEN_AND_LOCK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    let mut attempts = 0;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => {
                let lock = agent_queue::fsio::HeldLock::new(file);
                if !names_held_file(&path, &lock) {
                    return Err(fail(format!(
                        "the agent directory {} moved while the wrapper was starting (a registry \
                         layout migration); start it again",
                        agent_directory.display()
                    )));
                }
                return Ok(Some(lock));
            }
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                return Ok(None)
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted && attempts < 5 => {
                attempts += 1;
            }
            Err(error) => return Err(io_fail(&format!("lock {}", path.display()), error)),
        }
    }
}

/// Whether `path` still names the file `held` is open on.
fn names_held_file(path: &Path, held: &std::fs::File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (held.metadata(), std::fs::symlink_metadata(path)) {
        (Ok(held), Ok(named)) => (held.dev(), held.ino()) == (named.dev(), named.ino()),
        _ => false,
    }
}

/// The session the sidecar in `directory` holds for exactly
/// `placeholder`, when it holds a different one. A sidecar for
/// another placeholder is another lane generation's and proves
/// nothing here, and neither does a damaged one; the caller still
/// judges whether the session itself is a valid id for its harness.
pub fn discovered_session(directory: &Path, placeholder: &str) -> Option<String> {
    let document = agent_queue::fsio::read_json(&directory.join(DISCOVERED_SESSION_FILE)).ok()?;
    if document["schema"] != "agentctl-headless-discovered-session/v1"
        || document["pending_session"].as_str() != Some(placeholder)
    {
        return None;
    }
    document["session"]
        .as_str()
        .filter(|session| *session != placeholder)
        .map(str::to_owned)
}

/// Adopt the session a previous wrapper discovered but couldn't
/// record, when the sidecar names exactly this launch's placeholder.
fn recover_discovered_session(config: &mut WrapperConfig) -> bool {
    if !config.adapter.adopts_discovered_session() || !config.adapter.session_is_pending() {
        return false;
    }
    let Some(session) = discovered_session(&config.agent_directory, &config.session)
        .filter(|session| config.adapter.valid_session_id(session))
    else {
        return false;
    };
    config.session = session;
    config.adapter.note_discovered_session();
    true
}

/// Run the wrapper until it is stopped (exit 0), gives up (1), or finds another wrapper
/// running (75). `terminate` is set by SIGTERM or SIGINT; `hooks` hears of every harness
/// process started.
pub fn run(
    mut config: WrapperConfig,
    terminate: Arc<AtomicBool>,
    hooks: &dyn Hooks,
) -> Result<i32> {
    if config.command.is_empty() {
        return Err(fail("the harness command is empty"));
    }
    let Some(lock) = try_lock(&config.agent_directory)? else {
        return Ok(refuse_locked(
            &config,
            &format!(
                "another wrapper already serves {}; refusing to start a second harness",
                config.agent
            ),
            &[],
        ));
    };
    if let Some(pid) = live_previous_harness(&config.agent_directory) {
        let writers: Vec<SessionWriter> = u32::try_from(pid)
            .map(|pid| {
                vec![SessionWriter {
                    pid,
                    program: process_program(u64::from(pid)),
                }]
            })
            .unwrap_or_default();
        return Ok(refuse_locked(
            &config,
            &format!(
                "the harness a previous wrapper of {} started (pid {pid}) is still running; stop it before starting another on the same session",
                config.agent
            ),
            &writers,
        ));
    }
    // A thread the harness minted whose record write never landed
    // (#1233 review): adopt it before the writer census and every
    // launch argument, or this restart would mint a second
    // conversation beside the placeholder and drop the first.
    let unpersisted_session = recover_discovered_session(&mut config);
    if let Some(adapter) = config
        .adapter
        .for_run(&config.agent_directory, &config.session)
        .map_err(|error| io_fail("configure harness conversation binding", error))?
    {
        config.adapter = adapter;
    }
    let (native_session, _) = config
        .adapter
        .launch_session(&config.session, false)
        .map_err(|error| io_fail("read harness conversation binding", error))?;
    let writers = session_writers(&native_session);
    if !writers.is_empty() {
        return Ok(refuse_locked(
            &config,
            &format!(
                "process(es) {} already run Claude Code on session {} of {}; refusing a second writer",
                describe_writers(&writers),
                config.session,
                config.agent
            ),
            &writers,
        ));
    }
    // Every guard passed, so no earlier refusal is the latest word on this
    // agent: a later failure must not be explained by a stale one (#3194).
    let _ = std::fs::remove_file(config.agent_directory.join(REFUSAL_FILE));
    let queue_root = config.agent_directory.join("queue");
    let directories = prepare(&queue_root)?;
    queue::prepare_lane(&queue_root, &directories.inbox_v2)?;
    let queue_identity = directory_identity(&queue_root)?;
    let events_dir = events::directory(&config.agent_directory);
    // Judged before the writer prunes old generations at open.
    let unclean = previous_ended_uncleanly(&events_dir, u64::MAX);
    let mut writer = EventWriter::open(&events_dir, &config.agent)
        .map_err(|error| io_fail("open event log", error))?;
    writer.set_session(Some(config.session.clone()));
    // #2695: a stop recorded while no wrapper listened (or accepted by a previous
    // wrapper that died before stopping) is honored here, before any harness launches.
    // Honoring consumes the marker: the stop has been effected, and a further start is
    // a fresh decision that runs normally. Exit 0: this is a clean, requested stop.
    if control::stop_marker_present(&config.agent_directory)
        .map_err(|error| io_fail("read the recorded stop", error))?
    {
        writer
            .append(
                "lifecycle.stopped",
                None,
                json!({"cause": "stop-request", "honored_stop_marker": true}),
            )
            .map_err(|error| io_fail("write event log", error))?;
        // Consumed only when the clear landed (#3045): a read-only
        // directory or damage errors by name, never "now consumed" at
        // every start while the marker stands.
        control::clear_stop_marker(&config.agent_directory)
            .map_err(|error| io_fail("consume the recorded stop", error))?;
        eprintln!(
            "agentctl run-headless: a stop was recorded for {}; not starting the harness (the recorded stop is now consumed; a further start runs normally)",
            config.agent
        );
        return Ok(0);
    }
    let (sender, receiver): (Sender<Message>, Receiver<Message>) = mpsc::channel();
    // Set by the control threads when a stop arrives, so the stop is answered even
    // while this loop is inside harness exit handling (#2695).
    let stop_requested = Arc::new(AtomicBool::new(false));
    control::serve_stoppable(
        &control::socket_path(&config.agent_directory),
        sender.clone(),
        control_message,
        Arc::clone(&stop_requested),
    )
    .map_err(|error| io_fail("serve control socket", error))?;
    let generation = writer.generation();
    let mut wrapper = Wrapper {
        writer,
        queue_root,
        directories,
        queue_identity,
        sender,
        harness: None,
        next_instance: 0,
        busy: false,
        turn_causation: None,
        turn_started: None,
        running_turn: None,
        current: None,
        unsettled_turn: None,
        started_inputs: HashMap::new(),
        tools: HashMap::new(),
        approvals: Vec::new(),
        consume: HashMap::new(),
        denials: HashMap::new(),
        pending_controls: HashMap::new(),
        pending_approval_controls: HashMap::new(),
        next_request: 0,
        interrupt_requested: false,
        last_progress_seq: 0,
        stop_requested: Arc::clone(&stop_requested),
        stopping: None,
        stop_deadline: None,
        held: false,
        interrupt_hold_until: None,
        status: "starting",
        rescan: true,
        last_scan: Instant::now(),
        pause_until: None,
        restarts: Vec::new(),
        restart_at: None,
        restart_notice: false,
        unpersisted_session,
        pending_relaunch: None,
        relaunching: false,
        idle_since: Instant::now(),
        pin_pid: None,
        pin_identity: None,
        pin_pending: false,
        pin_hook_failed: false,
        pin_error: None,
        pin_last_attempt: Instant::now(),
        boundary: 0,
        turn_had_normal: false,
        urgent_only_boundaries: 0,
        normal_seen_at: HashMap::new(),
        turn_mid_urgent_starts: 0,
        push_states: Vec::new(),
        push_refreshed: None,
        config,
    };
    let settings_digest = settings_digest(&wrapper.config.arguments);
    wrapper.emit(
        "lifecycle.started",
        None,
        json!({
            "harness": wrapper.config.adapter.name(),
            "harness_version": null,
            "wrapper": crate::build_info::document(),
            "wrapper_pid": std::process::id(),
            "cwd": wrapper.config.cwd,
            "settings_sha256": settings_digest,
            "pruned_generations": wrapper.writer.pruned(),
            "approvals": wrapper.config.adapter.asks_wrapper(&wrapper.config.arguments, wrapper.config.approvals),
            "approval_timeout_s": wrapper.config.approval_timeout.as_secs(),
        }),
    )?;
    wrapper.recover(true)?;
    if unclean && generation > 1 {
        let text = wrapper.restart_text("Your headless wrapper restarted after an unclean stop");
        wrapper.enqueue_notice(&format!("restart-g{generation}"), &text)?;
    }
    // A stop recorded after the startup check (a client that raced the socket bind)
    // must not be followed by a spawn (#2695): the loop's first tick ends the run.
    wrapper.observe_recorded_stop()?;
    if wrapper.stopping.is_none() {
        wrapper.spawn_harness(hooks)?;
        if !wrapper.config.adapter.serial_turns() {
            wrapper.set_status("idle")?;
        }
    }
    let exit = loop {
        wrapper.begin_stop_if_requested(&terminate)?;
        match receiver.recv_timeout(Duration::from_millis(250)) {
            Ok(Message::Line(instance, line)) => {
                if wrapper
                    .harness
                    .as_ref()
                    .is_some_and(|harness| harness.instance == instance)
                {
                    wrapper.harness_line(&line, hooks)?;
                }
            }
            Ok(Message::Eof(instance)) => {
                if wrapper
                    .harness
                    .as_ref()
                    .is_some_and(|harness| harness.instance == instance)
                {
                    if let Some(code) = wrapper.harness_exited(hooks)? {
                        break code;
                    }
                }
            }
            Ok(Message::Control(request)) => wrapper.control(request)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break 1,
        }
        if wrapper.harness_gone_without_eof() {
            if let Some(code) = wrapper.harness_exited(hooks)? {
                break code;
            }
        }
        // Watch the pinned identity for the harness's whole life, not only
        // while a pin is pending: on a hot machine a multi-exec launcher
        // chain can settle later than the bounded spawn retry, and a later
        // exec must replace the pin, never leave a wrong one (#1221).
        // `pin_retry_due` holds the pacing each state earns.
        if wrapper.harness.is_some() && wrapper.pin_retry_due(Instant::now()) {
            wrapper.retry_pin(hooks);
        }
        wrapper.check_ack_deadline()?;
        wrapper.check_approval_deadlines()?;
        wrapper.check_pending_controls()?;
        wrapper.enforce_stop_deadline();
        // A stop answered during this tick's receive must be seen before the exit and
        // restart decisions below, not one tick later (#2695).
        wrapper.observe_recorded_stop()?;
        if wrapper.harness.is_none() && wrapper.stopping.is_some() {
            wrapper.set_status("stopped")?;
            let cause = wrapper.stopping.clone();
            wrapper.emit("lifecycle.stopped", None, json!({"cause": cause}))?;
            break 0;
        }
        if wrapper.harness.is_none()
            && wrapper.stopping.is_none()
            && wrapper.restart_at.is_some_and(|at| Instant::now() >= at)
        {
            wrapper.restart_at = None;
            wrapper.recover(false)?;
            // And not during recovery either: no spawn follows a recorded stop.
            wrapper.observe_recorded_stop()?;
            if wrapper.stopping.is_some() {
                continue;
            }
            wrapper.spawn_harness(hooks)?;
            wrapper.idle_since = Instant::now();
            if wrapper.config.adapter.serial_turns() {
                wrapper.set_status("starting")?;
            } else {
                wrapper.set_status("idle")?;
            }
            if std::mem::take(&mut wrapper.restart_notice) {
                let text = wrapper.restart_text("Your harness exited and was restarted");
                let id = format!("restart-g{generation}-h{}", wrapper.next_instance);
                wrapper.enqueue_notice(&id, &text)?;
            }
        }
        if wrapper.rescan || wrapper.last_scan.elapsed() >= Duration::from_secs(1) {
            wrapper.rescan = false;
            wrapper.last_scan = Instant::now();
            wrapper.maybe_deliver()?;
        }
    };
    // A completed stop-request stop clears its own marker (#2695): the marker exists to
    // carry a stop across a wrapper that could not carry it out (died, or none ran), so
    // a supervisor starting this wrapper again (a unit start after turnover/handback)
    // must run, not honor a stale record. Cleared before the socket goes, so a stop
    // arriving during shutdown records a fresh marker instead of racing this clear.
    let cleared = if exit == 0 && wrapper.stopping.as_deref() == Some("stop-request") {
        control::clear_stop_marker(&wrapper.config.agent_directory)
    } else {
        Ok(())
    };
    let _ = std::fs::remove_file(control::socket_path(&wrapper.config.agent_directory));
    drop(wrapper);
    drop(lock);
    cleared.map_err(|error| io_fail("clear the completed stop", error))?;
    Ok(exit)
}

fn settings_digest(arguments: &[String]) -> Option<String> {
    let mut iterator = arguments.iter();
    while let Some(argument) = iterator.next() {
        let path = if let Some(path) = argument.strip_prefix("--settings=") {
            Some(path.to_owned())
        } else if argument == "--settings" {
            iterator.next().cloned()
        } else {
            None
        };
        if let Some(path) = path {
            return std::fs::read(&path)
                .ok()
                .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
        }
    }
    None
}

fn iso_now() -> String {
    let seconds = (events::now_millis() / 1000) as libc::time_t;
    // SAFETY: gmtime_r writes only into the zeroed `tm` it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let converted = unsafe { libc::gmtime_r(&seconds, &mut tm) };
    if converted.is_null() {
        return seconds.to_string();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests;
